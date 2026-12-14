//! INT8 HNSW traversal with float32 reranking.
use super::{BRUTE_FORCE_ACCEPT_LIST_THRESHOLD, BatchedCosineScorer, HNSW, SearchScorer};
#[cfg(feature = "bench-experiments")]
use crate::distance::int8::has_int8_benchmark_kernel;
use crate::distance::int8::{Int8Vector, has_avx2_kernel, score_int8};
#[cfg(any(test, feature = "bench-experiments"))]
use crate::hnsw::HNSWConfig;
use crate::hnsw::{EdgeStorage, Node, NodeId, OrderedNode};
use crate::{Closeness, DistanceFn, EmbeddingKey, LinearAlgorithm, Score, error::Error};
use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};

// The DB resolves this once at startup. Each index captures the policy when built or restored.
static STARTUP_INT8_TRAVERSAL: AtomicBool = AtomicBool::new(false);

/// Set the process-wide policy before creating or restoring DB indexes.
/// Returns whether the host will use INT8 for eligible HNSW searches.
pub fn configure_int8_traversal(enabled: bool) -> bool {
    // Keep NEON on the Criterion path until we have end-to-end ARM Linux results.
    let enabled = enabled && has_avx2_kernel();
    STARTUP_INT8_TRAVERSAL.store(enabled, Ordering::Relaxed);
    enabled
}

pub(super) fn cache_requested(algorithm: impl DistanceFn) -> bool {
    algorithm.supports_int8_traversal() && STARTUP_INT8_TRAVERSAL.load(Ordering::Relaxed)
}

impl<E: EdgeStorage> Node<E> {
    pub(super) fn cache_int8(&mut self) {
        self.int8 = Int8Vector::encode(self.value.as_slice());
    }
}

#[derive(Clone, Copy)]
struct Int8Scorer<'a> {
    query: &'a Int8Vector,
    algorithm: LinearAlgorithm,
}

impl Int8Scorer<'_> {
    #[inline]
    fn cached_vector<E: EdgeStorage>(self, node: &Node<E>) -> Option<&Int8Vector> {
        node.int8.as_ref().filter(|candidate| {
            candidate.dimension() == self.query.dimension() && candidate.can_score(self.algorithm)
        })
    }
}

impl<E: EdgeStorage> SearchScorer<E, 4> for Int8Scorer<'_> {
    #[inline]
    fn single(self, node: &Node<E>, query: &Node<E>) -> Closeness {
        match self.cached_vector(node) {
            Some(candidate) => score_int8(self.query, [candidate], self.algorithm)[0].closeness(),
            None => exact_score(self.algorithm, query, node).closeness(),
        }
    }

    #[inline]
    fn batch(self, nodes: [&Node<E>; 4], query: &Node<E>) -> [Closeness; 4] {
        let [Some(a), Some(b), Some(c), Some(d)] = nodes.map(|node| self.cached_vector(node))
        else {
            return nodes.map(|node| self.single(node, query));
        };
        score_int8(self.query, [a, b, c, d], self.algorithm).map(Score::closeness)
    }
}

#[cfg(feature = "bench-experiments")]
impl HNSW<LinearAlgorithm> {
    /// Construct an index with the INT8 cache for the Criterion comparison.
    pub fn new_with_int8_traversal(
        config: HNSWConfig,
        algorithm: LinearAlgorithm,
        shards: NonZeroUsize,
    ) -> Option<Self> {
        if !has_int8_benchmark_kernel() {
            return None;
        }
        let mut index = Self::new_with_config_and_shared_collector_and_counter_shards(
            config, algorithm, shards,
        );
        index.cache_int8 = true;
        Some(index)
    }
}

impl<E: EdgeStorage> HNSW<LinearAlgorithm, E> {
    /// Score the traversal with INT8 and rerank the entire shortlist in the configured float32 metric.
    /// Small predicate result sets retain the exact float32 scan.
    pub fn n_nearest_ids_with_int8(
        &self,
        vector: &[f32],
        k: NonZeroUsize,
        accept_list: Option<HashSet<u64>>,
        ef: Option<NonZeroUsize>,
    ) -> Result<Vec<(NodeId, f32)>, Error> {
        if self.cache_int8
            && accept_list
                .as_ref()
                .is_none_or(|accept| accept.len() > BRUTE_FORCE_ACCEPT_LIST_THRESHOLD)
            && let Some(result) = self.int8_nearest_ids(vector, k, accept_list.as_ref(), ef)
        {
            return result;
        }
        self.n_nearest_ids_with_ef(vector, k, accept_list, ef)
    }

    fn int8_nearest_ids(
        &self,
        vector: &[f32],
        k: NonZeroUsize,
        accept_list: Option<&HashSet<u64>>,
        ef: Option<NonZeroUsize>,
    ) -> Option<Result<Vec<(NodeId, f32)>, Error>> {
        let query_int8 = Int8Vector::encode(vector)?;
        if !query_int8.can_score(self.distance_algorithm) {
            return None;
        }
        let query = Node::<E>::new_with_edges(EmbeddingKey::new(vector.to_vec()));
        let shortlist_size = ef
            .map_or_else(|| k.get().max(50), NonZeroUsize::get)
            .max(k.get());
        let shortlist = self.knn_search_scored_by(
            &query,
            shortlist_size,
            Some(shortlist_size),
            accept_list,
            Int8Scorer {
                query: &query_int8,
                algorithm: self.distance_algorithm,
            },
        );
        Some(shortlist.map(|candidates| self.rerank_int8_shortlist(&query, candidates, k)))
    }

    fn rerank_int8_shortlist(
        &self,
        query: &Node<E>,
        candidates: Vec<OrderedNode>,
        k: NonZeroUsize,
    ) -> Vec<(NodeId, f32)> {
        let nodes = self.nodes.pin();
        let mut exact: Vec<_> = candidates
            .into_iter()
            .filter_map(|candidate| {
                let node = nodes.get(&candidate.id)?;
                let score = exact_score(self.distance_algorithm, query, node);
                Some((
                    OrderedNode::new(candidate.id, score.closeness()),
                    score.value(),
                ))
            })
            .collect();
        exact.sort_unstable_by(|(a, _), (b, _)| b.cmp(a));
        exact
            .into_iter()
            .take(k.get())
            .map(|(node, score)| (node.id, score))
            .collect()
    }
}

#[inline]
fn exact_score<E: EdgeStorage>(
    algorithm: LinearAlgorithm,
    query: &Node<E>,
    node: &Node<E>,
) -> Score {
    match algorithm {
        LinearAlgorithm::CosineSimilarity => BatchedCosineScorer::score(query, node).into(),
        _ => algorithm.score(query.value.as_slice(), node.value.as_slice()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(target_arch = "aarch64", feature = "bench-experiments"))]
    #[test]
    fn int8_neon_is_enabled_only_by_the_benchmark_constructor() {
        let algorithm = LinearAlgorithm::CosineSimilarity;
        let config = HNSWConfig::default();
        let regular = HNSW::new_with_config(config, algorithm);
        let benchmark = HNSW::new_with_int8_traversal(config, algorithm, NonZeroUsize::MIN)
            .expect("the AArch64 test host needs NEON");
        assert!(!regular.cache_int8);
        assert!(benchmark.cache_int8);
    }

    #[test]
    fn int8_cache_supports_unaligned_vectors_and_small_filters_keep_exact_search() {
        let mut index =
            HNSW::new_with_config(HNSWConfig::default(), LinearAlgorithm::CosineSimilarity);
        index.cache_int8 = true;
        let mut vector = vec![0.0; 17];
        vector[0] = 1.0;
        let key = EmbeddingKey::new(vector);
        let query = Node::new(key.clone());
        index.insert(std::slice::from_ref(&key)).unwrap();
        let id = *query.id();
        assert!(index.nodes.pin().get(&id).unwrap().int8.is_some());
        assert_eq!(
            index.size(),
            std::mem::size_of_val(&index)
                + std::mem::size_of::<Node>()
                + std::mem::size_of_val(key.as_slice())
                + key.as_slice().len(),
        );
        let k = NonZeroUsize::MIN;
        let filter = Some(HashSet::from([id.0]));
        assert_eq!(
            index
                .n_nearest_ids_with_int8(key.as_slice(), k, filter.clone(), None)
                .unwrap(),
            index
                .n_nearest_ids_with_ef(key.as_slice(), k, filter, None)
                .unwrap(),
        );
        assert_eq!(
            index
                .n_nearest_ids_with_int8(key.as_slice(), k, None, None)
                .unwrap(),
            vec![(id, 1.0)],
        );
        assert!(
            index
                .n_nearest_ids_with_int8(key.as_slice(), k, Some(HashSet::new()), None)
                .unwrap()
                .is_empty()
        );
    }

    #[rstest::rstest]
    #[case(LinearAlgorithm::CosineSimilarity)]
    #[case(LinearAlgorithm::DotProductSimilarity)]
    #[case(LinearAlgorithm::EuclideanDistance)]
    fn int8_graph_traversal_returns_only_accepted_nodes_with_exact_scores(
        #[case] algorithm: LinearAlgorithm,
    ) {
        use crate::hnsw::get_node_id;

        let config = HNSWConfig {
            ef_construction: 8,
            maximum_connections: 4,
            maximum_connections_zero: 8,
            ..HNSWConfig::default()
        };
        let mut index = HNSW::new_with_config(config, algorithm);
        index.cache_int8 = true;
        let mut vector = vec![0.0; 17];
        vector[0] = 1.0;
        let query = Node::new(EmbeddingKey::new(vector.clone()));
        index.insert(std::slice::from_ref(&query.value)).unwrap();
        let data: Vec<_> = (1..=BRUTE_FORCE_ACCEPT_LIST_THRESHOLD + 1)
            .map(|i| {
                let mut vector = vector.clone();
                vector[16] = i as f32 / 1_000.0;
                EmbeddingKey::new(vector)
            })
            .collect();
        index.insert(&data).unwrap();
        let accepted: HashSet<_> = data
            .iter()
            .map(|key| get_node_id(key.as_slice()).0)
            .collect();
        assert_eq!(accepted.len(), BRUTE_FORCE_ACCEPT_LIST_THRESHOLD + 1);
        let k = NonZeroUsize::new(3).unwrap();
        let inner_results = index
            .int8_nearest_ids(query.value.as_slice(), k, Some(&accepted), None)
            .unwrap()
            .unwrap();
        let results = index
            .n_nearest_ids_with_int8(query.value.as_slice(), k, Some(accepted.clone()), None)
            .unwrap();
        assert_eq!(results, inner_results);
        assert_eq!(results.len(), 3);
        let unfiltered = index
            .n_nearest_ids_with_int8(query.value.as_slice(), k, None, None)
            .unwrap();
        assert_eq!(unfiltered.len(), 3);
        let nodes = index.nodes.pin();
        for (id, _) in &results {
            assert!(accepted.contains(&id.0));
        }
        for result in [&results, &unfiltered] {
            let scores: Vec<_> = result
                .iter()
                .map(|(id, score)| {
                    let exact = exact_score(algorithm, &query, nodes.get(id).unwrap());
                    assert_eq!(*score, exact.value());
                    exact.closeness()
                })
                .collect();
            assert!(scores.windows(2).all(|pair| pair[0] >= pair[1]));
        }
    }

    #[test]
    fn int8_rerank_selects_from_the_whole_shortlist() {
        let index = HNSW::new_with_config(HNSWConfig::default(), LinearAlgorithm::CosineSimilarity);
        let best = EmbeddingKey::new(vec![1.0, 0.0]);
        let worse = EmbeddingKey::new(vec![0.0, 1.0]);
        let query = Node::new(best.clone());
        let best_id = *query.id();
        let worse_id = *Node::new(worse.clone()).id();
        index.insert(&[best, worse]).unwrap();
        let shortlist = vec![
            OrderedNode::new(worse_id, BatchedCosineScorer::score(&query, &query).into()),
            OrderedNode::new(
                best_id,
                BatchedCosineScorer::score(&query, &Node::new(EmbeddingKey::new(vec![0.0, 1.0])))
                    .into(),
            ),
        ];
        let result = index.rerank_int8_shortlist(&query, shortlist, NonZeroUsize::MIN);
        assert_eq!(result, vec![(best_id, 1.0)]);
    }
}
