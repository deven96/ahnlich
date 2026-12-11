use super::{Distance, Similarity};
use crate::{LinearAlgorithm, Score};

#[derive(Debug)]
pub(crate) struct Int8Vector {
    code: Box<[i8]>,
    inverse_norm: f32,
    scale: f32,
    squared_norm: f64,
}

impl Int8Vector {
    pub(crate) fn encode(vector: &[f32]) -> Option<Self> {
        if vector.is_empty() {
            return None;
        }
        let mut max = 0.0_f32;
        for &value in vector {
            if !value.is_finite() {
                return None;
            }
            max = max.max(value.abs());
        }
        let multiplier = if max == 0.0 { 1.0 } else { 127.0 / max };
        if !multiplier.is_finite() {
            return None;
        }
        let code: Box<[i8]> = vector
            .iter()
            .map(|value| (value * multiplier).round().clamp(-127.0, 127.0) as i8)
            .collect();
        let norm_squared = scalar_dot(&code, [&code])[0];
        let scale = multiplier.recip();
        Some(Self {
            code,
            inverse_norm: if norm_squared == 0 {
                0.0
            } else {
                (norm_squared as f32).sqrt().recip()
            },
            scale,
            squared_norm: norm_squared as f64 * f64::from(scale).powi(2),
        })
    }

    pub(crate) fn dimension(&self) -> usize {
        self.code.len()
    }

    pub(crate) fn can_score(&self, algorithm: LinearAlgorithm) -> bool {
        algorithm != LinearAlgorithm::CosineSimilarity || self.inverse_norm != 0.0
    }
}

fn scalar_dot<const N: usize>(query: &[i8], neighbors: [&[i8]; N]) -> [i64; N] {
    neighbors.map(|neighbor| {
        query
            .iter()
            .zip(neighbor)
            .map(|(&a, &b)| i64::from(a) * i64::from(b))
            .sum()
    })
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
const BLOCK_SIZE: usize = 16;
// Each block contributes at most 16 * 127². Bound each i32 reduction.
#[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
const BLOCKS_PER_CHUNK: usize = (i32::MAX as usize) / (BLOCK_SIZE * 127 * 127);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod x86 {
    use super::{BLOCK_SIZE, BLOCKS_PER_CHUNK};
    use pulp::{cast, x86::V3};
    use std::sync::OnceLock;

    static V3_SUPPORT: OnceLock<Option<V3>> = OnceLock::new();

    pub(super) fn capabilities() -> Option<V3> {
        *V3_SUPPORT.get_or_init(V3::try_new)
    }

    pub(super) fn dot<const N: usize>(simd: V3, query: &[i8], neighbors: [&[i8]; N]) -> [i64; N] {
        simd.vectorize(|| {
            let (query_blocks, query_tail) = query.as_chunks::<BLOCK_SIZE>();
            let neighbor_blocks = neighbors.map(|code| code.as_chunks::<BLOCK_SIZE>().0);
            let zero = simd.avx._mm256_setzero_si256();
            let mut totals = [0_i64; N];
            for (chunk_index, query_chunk) in query_blocks.chunks(BLOCKS_PER_CHUNK).enumerate() {
                let start = chunk_index * BLOCKS_PER_CHUNK;
                let blocks = neighbor_blocks.map(|code| &code[start..start + query_chunk.len()]);
                let mut sums = [zero; N];
                for (index, query_block) in query_chunk.iter().enumerate() {
                    let a = simd.avx2._mm256_cvtepi8_epi16(cast(*query_block));
                    for (sum, code) in sums.iter_mut().zip(blocks) {
                        let b = simd.avx2._mm256_cvtepi8_epi16(cast(code[index]));
                        let products = simd.avx2._mm256_madd_epi16(a, b);
                        *sum = simd.avx2._mm256_add_epi32(*sum, products);
                    }
                }
                for (total, sum) in totals.iter_mut().zip(sums) {
                    *total += i64::from(cast::<_, [i32; 8]>(sum).into_iter().sum::<i32>());
                }
            }
            if !query_tail.is_empty() {
                let tails = neighbors.map(|code| &code[query.len() - query_tail.len()..]);
                for (total, tail) in totals.iter_mut().zip(super::scalar_dot(query_tail, tails)) {
                    *total += tail;
                }
            }
            totals
        })
    }
}

#[cfg(target_arch = "aarch64")]
mod aarch64 {
    use super::{BLOCK_SIZE, BLOCKS_PER_CHUNK};
    use pulp::{aarch64::Neon, cast};
    use std::sync::OnceLock;

    pub(super) fn capabilities() -> Option<Neon> {
        static NEON_SUPPORT: OnceLock<Option<Neon>> = OnceLock::new();
        *NEON_SUPPORT.get_or_init(Neon::try_new)
    }

    pub(super) fn dot<const N: usize>(simd: Neon, query: &[i8], neighbors: [&[i8]; N]) -> [i64; N] {
        simd.vectorize(|| {
            let neon = simd.neon;
            let (query_blocks, query_tail) = query.as_chunks::<BLOCK_SIZE>();
            let neighbor_blocks = neighbors.map(|code| code.as_chunks::<BLOCK_SIZE>().0);
            let mut totals = [0_i64; N];
            for (chunk_index, query_chunk) in query_blocks.chunks(BLOCKS_PER_CHUNK).enumerate() {
                let start = chunk_index * BLOCKS_PER_CHUNK;
                let blocks = neighbor_blocks.map(|code| &code[start..start + query_chunk.len()]);
                let mut sums = [neon.vdupq_n_s32(0); N];
                for (index, query_block) in query_chunk.iter().enumerate() {
                    let query = cast(*query_block);
                    let query_low = neon.vget_low_s8(query);
                    for (sum, code) in sums.iter_mut().zip(blocks) {
                        let neighbor = cast(code[index]);
                        let low = neon.vmull_s8(query_low, neon.vget_low_s8(neighbor));
                        let high = neon.vmull_high_s8(query, neighbor);
                        *sum = neon.vpadalq_s16(*sum, low);
                        *sum = neon.vpadalq_s16(*sum, high);
                    }
                }
                for (total, sum) in totals.iter_mut().zip(sums) {
                    *total += i64::from(neon.vaddvq_s32(sum));
                }
            }
            if !query_tail.is_empty() {
                let tails = neighbors.map(|code| &code[query.len() - query_tail.len()..]);
                for (total, tail) in totals.iter_mut().zip(super::scalar_dot(query_tail, tails)) {
                    *total += tail;
                }
            }
            totals
        })
    }
}

pub(crate) fn has_avx2_kernel() -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        x86::capabilities().is_some()
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        false
    }
}

#[cfg(feature = "bench-experiments")]
pub(crate) fn has_int8_benchmark_kernel() -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        aarch64::capabilities().is_some()
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        has_avx2_kernel()
    }
}

pub(crate) fn score_int8<const N: usize>(
    query: &Int8Vector,
    neighbors: [&Int8Vector; N],
    algorithm: LinearAlgorithm,
) -> [Score; N] {
    let codes = neighbors.map(|neighbor| neighbor.code.as_ref());
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    let dots = x86::capabilities().map_or_else(
        || scalar_dot(&query.code, codes),
        |simd| x86::dot(simd, &query.code, codes),
    );
    #[cfg(target_arch = "aarch64")]
    let dots = aarch64::capabilities().map_or_else(
        || scalar_dot(&query.code, codes),
        |simd| aarch64::dot(simd, &query.code, codes),
    );
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")))]
    let dots = scalar_dot(&query.code, codes);
    match algorithm {
        LinearAlgorithm::CosineSimilarity => std::array::from_fn(|i| {
            Similarity(dots[i] as f32 * query.inverse_norm * neighbors[i].inverse_norm).into()
        }),
        LinearAlgorithm::DotProductSimilarity => std::array::from_fn(|i| {
            let scaled = dots[i] as f64 * f64::from(query.scale) * f64::from(neighbors[i].scale);
            Similarity(scaled as f32).into()
        }),
        LinearAlgorithm::EuclideanDistance => std::array::from_fn(|i| {
            let scaled = dots[i] as f64 * f64::from(query.scale) * f64::from(neighbors[i].scale);
            let squared = query.squared_norm + neighbors[i].squared_norm - 2.0 * scaled;
            // Roundoff in the norm identity can make a near-zero result negative.
            Distance(squared.max(0.0).sqrt() as f32).into()
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const WIDTH: usize = 4;

    fn score_int8_x4(query: &Int8Vector, neighbors: [&Int8Vector; WIDTH]) -> [f32; WIDTH] {
        score_int8(query, neighbors, LinearAlgorithm::CosineSimilarity).map(Score::value)
    }

    #[test]
    fn int8_scorer_matches_integer_reference() {
        for dimension in [1, 15, 16, 17, 384, 768, 769, 1536] {
            let vector: Vec<_> = (0..dimension).map(|i| (i % 251) as f32 - 125.0).collect();
            let query = Int8Vector::encode(&vector).unwrap();
            let neighbors: [_; WIDTH] = std::array::from_fn(|j| {
                let vector: Vec<_> = (0..dimension)
                    .map(|i| ((i * (j + 2)) % 233) as f32 - 116.0)
                    .collect();
                Int8Vector::encode(&vector).unwrap()
            });
            let refs = neighbors.each_ref();
            let expected = scalar_dot(&query.code, refs.map(|neighbor| neighbor.code.as_ref()));
            let actual = score_int8_x4(&query, refs);
            for i in 0..WIDTH {
                assert_eq!(
                    actual[i].to_bits(),
                    (expected[i] as f32 * query.inverse_norm * refs[i].inverse_norm).to_bits(),
                    "dimension {dimension}, neighbor {i}",
                );
            }
        }
    }

    #[test]
    fn int8_dot_accumulates_past_i32_with_a_tail() {
        let dimension = 140_001;
        let positive = Int8Vector::encode(&vec![1.0; dimension]).unwrap();
        let negative = Int8Vector::encode(&vec![-1.0; dimension]).unwrap();
        let codes = [positive.code.as_ref(), negative.code.as_ref()];
        let expected = dimension as i64 * 127 * 127;
        assert_eq!(scalar_dot(&positive.code, codes), [expected, -expected]);
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        if let Some(simd) = x86::capabilities() {
            assert_eq!(x86::dot(simd, &positive.code, codes), [expected, -expected]);
        }
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn int8_neon_matches_scalar_with_tails_and_wide_sums() {
        let simd = aarch64::capabilities().expect("the AArch64 test host needs NEON");
        for dimension in [1, 15, 16, 17, 768, 769, 140_001] {
            let query: Vec<_> = (0..dimension)
                .map(|i| if i % 2 == 0 { 127_i8 } else { -127 })
                .collect();
            let opposite: Vec<_> = query.iter().map(|&lane| -lane).collect();
            let varied: Vec<_> = (0..dimension)
                .map(|i| ((i % 255) as i16 - 127) as i8)
                .collect();
            let zero = vec![0; dimension];
            let neighbors = [query.as_slice(), &opposite, &varied, &zero];
            assert_eq!(
                aarch64::dot(simd, &query, neighbors),
                scalar_dot(&query, neighbors),
                "dimension {dimension}",
            );
            assert_eq!(
                aarch64::dot(simd, &query, [varied.as_slice()]),
                scalar_dot(&query, [varied.as_slice()]),
                "single-neighbor score at dimension {dimension}",
            );
        }
    }

    #[test]
    fn int8_scorer_handles_opposite_vectors_and_invalid_input() {
        let mut vector = [0.0; 17];
        vector[0] = 1.0;
        vector[16] = -1.0;
        let positive = Int8Vector::encode(&vector).unwrap();
        let negative = Int8Vector::encode(&vector.map(|v| -v)).unwrap();
        let values = score_int8_x4(&positive, [&positive, &negative, &positive, &negative]);
        for (actual, expected) in values.into_iter().zip([1.0_f32, -1.0, 1.0, -1.0]) {
            assert!((expected - actual).abs() < 1e-6);
        }
        assert!(Int8Vector::encode(&[]).is_none());
        let zero = Int8Vector::encode(&[0.0; 17]).unwrap();
        assert!(!zero.can_score(LinearAlgorithm::CosineSimilarity));
        vector[0] = f32::NAN;
        assert!(Int8Vector::encode(&vector).is_none());
    }

    #[test]
    fn int8_dot_product_preserves_magnitudes_signs_and_zero() {
        let query = Int8Vector::encode(&[2.0, 0.0]).unwrap();
        let large = Int8Vector::encode(&[16.0, 0.0]).unwrap();
        let small = Int8Vector::encode(&[0.5, 0.0]).unwrap();
        let negative = Int8Vector::encode(&[-8.0, 0.0]).unwrap();
        let zero = Int8Vector::encode(&[0.0, 0.0]).unwrap();
        let scores = score_int8(
            &query,
            [&large, &small, &negative, &zero],
            LinearAlgorithm::DotProductSimilarity,
        );
        for (score, expected) in scores.into_iter().zip([32.0, 1.0, -16.0, 0.0]) {
            assert!((score.value() - expected).abs() < 1e-5);
        }
    }

    #[test]
    fn int8_euclidean_matches_distance_between_decoded_codes() {
        let query = Int8Vector::encode(&[3.0, -2.0, 1.0]).unwrap();
        let other = Int8Vector::encode(&[-10.0, 20.0, 2.0]).unwrap();
        let zero = Int8Vector::encode(&[0.0, 0.0, 0.0]).unwrap();
        let matches = [&query, &other, &zero];
        let scores = score_int8(&query, matches, LinearAlgorithm::EuclideanDistance);
        for (score, candidate) in scores.into_iter().zip(matches) {
            let squared: f64 = query
                .code
                .iter()
                .zip(candidate.code.iter())
                .map(|(&a, &b)| {
                    let difference = f64::from(a) * f64::from(query.scale)
                        - f64::from(b) * f64::from(candidate.scale);
                    difference * difference
                })
                .sum();
            assert!(matches!(score, Score::Distance(_)));
            assert!((score.value() - squared.sqrt() as f32).abs() < 1e-5);
        }
    }
}
