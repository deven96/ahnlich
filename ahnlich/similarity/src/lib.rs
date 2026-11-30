use std::{collections::HashSet, num::NonZeroUsize};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

pub mod distance;
pub mod embedding_key;
pub mod error;
pub mod heap;
pub mod hnsw;
pub mod kdtree;

#[cfg(test)]
pub mod tests;

pub use distance::{Closeness, Distance, Score, Similarity};
pub use embedding_key::EmbeddingKey;

#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum LinearAlgorithm {
    EuclideanDistance,
    CosineSimilarity,
    DotProductSimilarity,
}

pub trait NonLinearAlgorithmWithIndexImpl: DeserializeOwned {
    // insert a batch of new inputs
    fn insert(&self, new: &[EmbeddingKey]) -> Result<(), error::Error>;
    // delete a batch of new inputs
    fn delete(&self, new: &[EmbeddingKey]) -> Result<usize, error::Error>;
    // find the N-nearest points to the reference point, if accept_list is Some(_), only select
    // points from within the accept_list
    //
    // NOTE: that accept_list is triggered by sending predicate
    // conditions and can significantly slow down non-linear predicates as it might trigger an
    // almost linear search to find points within the accept list
    fn n_nearest(
        &self,
        reference_point: &[f32],
        n: NonZeroUsize,
        accept_list: Option<HashSet<u64>>,
    ) -> Result<Vec<(EmbeddingKey, f32)>, error::Error>;
    // size of index structure
    fn size(&self) -> usize;
}

pub trait DistanceFn: Send + Sync + Copy {
    #[cfg(feature = "bench-experiments")]
    #[doc(hidden)]
    fn supports_int8_traversal(&self) -> bool {
        false
    }

    /// What the metric computes, tagged with which direction means closer.
    ///
    /// Implementors do not state a direction themselves: it comes from the return type
    /// of the underlying function ([`Distance`] or [`Similarity`]), so the two cannot
    /// drift apart.
    fn score(&self, a: &[f32], b: &[f32]) -> Score;

    /// Ordering key for this pair. Greater is closer, for every metric.
    #[inline]
    fn closeness(&self, a: &[f32], b: &[f32]) -> Closeness {
        self.score(a, b).closeness()
    }

    /// The metric's own number, for reporting. Cosine stays a similarity.
    #[inline]
    fn value(&self, a: &[f32], b: &[f32]) -> f32 {
        self.score(a, b).value()
    }
}
