use std::{collections::HashSet, hint::black_box, num::NonZeroUsize};

use ahnlich_similarity::hnsw::{HNSWConfig, NodeId, get_node_id, index::HNSW};
use ahnlich_similarity::{DistanceFn, EmbeddingKey, LinearAlgorithm};
use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};

#[path = "../support/hnsw_collector_sharing.rs"]
mod support;

fn exact_top_k(
    data: &[(NodeId, &EmbeddingKey)],
    query: &EmbeddingKey,
    algorithm: LinearAlgorithm,
    filter: Option<&HashSet<u64>>,
    k: usize,
) -> HashSet<NodeId> {
    let mut scored: Vec<_> = data
        .iter()
        .filter(|(id, _)| filter.is_none_or(|ids| ids.contains(&id.0)))
        .map(|(id, key)| (algorithm.closeness(query.as_slice(), key.as_slice()), *id))
        .collect();
    scored.select_nth_unstable_by(k - 1, |a, b| b.cmp(a));
    scored[..k].iter().map(|(_, id)| *id).collect()
}

fn bench(c: &mut Criterion) {
    let k = NonZeroUsize::new(100).unwrap();
    let mut group = c.benchmark_group("hnsw_int8_traversal");
    group.throughput(Throughput::Elements(1));
    let scenarios = [
        ("cosine", LinearAlgorithm::CosineSimilarity, 384),
        ("cosine", LinearAlgorithm::CosineSimilarity, 768),
        ("cosine", LinearAlgorithm::CosineSimilarity, 1536),
        ("dot_product", LinearAlgorithm::DotProductSimilarity, 768),
        ("euclidean", LinearAlgorithm::EuclideanDistance, 768),
    ];
    for (metric, algorithm, dimension) in scenarios {
        let Some(index) =
            HNSW::new_with_int8_traversal(HNSWConfig::default(), algorithm, NonZeroUsize::MIN)
        else {
            eprintln!("Skipping INT8 traversal comparison: no INT8 SIMD backend is available");
            return;
        };
        let data = support::vectors(0, 10_000, dimension);
        let queries = support::vectors(1_000_000, 32, dimension);
        index.insert(&data).unwrap();
        // 5,000 matches keeps this on the graph path, above the exact scan threshold.
        let entries: Vec<_> = data
            .iter()
            .map(|key| (get_node_id(key.as_slice()), key))
            .collect();
        let accepted: HashSet<_> = entries.iter().step_by(2).map(|(id, _)| id.0).collect();
        assert_eq!(accepted.len(), 5_000);

        for (filter_label, filter) in [("unfiltered", None), ("50pct_filter", Some(accepted))] {
            let scenario = format!("{metric}_10k_{dimension}d_k100_{filter_label}");
            let exact: Vec<_> = queries
                .iter()
                .map(|query| exact_top_k(&entries, query, algorithm, filter.as_ref(), k.get()))
                .collect();
            for (variant, search) in [
                (
                    "control",
                    HNSW::n_nearest_ids_with_ef as fn(_, _, _, _, _) -> _,
                ),
                ("candidate", HNSW::n_nearest_ids_with_int8),
            ] {
                let correct: usize = queries
                    .iter()
                    .zip(&exact)
                    .map(|(query, expected)| {
                        let matches =
                            search(&index, query.as_slice(), k, filter.clone(), None).unwrap();
                        assert!(matches.iter().all(|(id, _)| {
                            filter.as_ref().is_none_or(|ids| ids.contains(&id.0))
                        }));
                        matches
                            .iter()
                            .filter(|(id, _)| expected.contains(id))
                            .count()
                    })
                    .sum();
                let recall = correct as f64 / (queries.len() * k.get()) as f64;
                eprintln!("{scenario}/{variant}: Recall@100 {:.2}%", recall * 100.0);
                group.bench_function(BenchmarkId::new(variant, &scenario), |b| {
                    let mut next = 0;
                    b.iter_batched(
                        || {
                            let query = queries[next].as_slice();
                            next = (next + 1) % queries.len();
                            (query, filter.clone())
                        },
                        |(query, filter)| {
                            black_box(search(&index, black_box(query), k, filter, None).unwrap());
                        },
                        BatchSize::PerIteration,
                    );
                });
            }
        }
    }
    group.finish();
}

criterion_group!(benches, bench);
criterion_main!(benches);
