//! Dense embedding math, little-endian BLOB codecs, and weighted hybrid ranking.

use std::cmp::Ordering;
use std::collections::HashMap;

type Score = f32;
type OptionalScore = Option<f32>;
type EntryId = String;

/// Computes clamped `[0.0, 1.0]` cosine similarity across two equal-length `f32` slices.
/// Accumulation runs in `f64` to preserve precision; degenerate or non-finite inputs yield `0.0`.
#[allow(clippy::suboptimal_flops, clippy::cast_possible_truncation)]
pub fn cosine_similarity(lhs: &[f32], rhs: &[f32]) -> Score {
    let width = lhs.len();
    if width == 0 || width != rhs.len() {
        return 0.0_f32;
    }

    let mut inner_product = 0.0_f64;
    let mut lhs_energy = 0.0_f64;
    let mut rhs_energy = 0.0_f64;

    for (&left_component, &right_component) in lhs.iter().zip(rhs.iter()) {
        let left_val = f64::from(left_component);
        let right_val = f64::from(right_component);
        inner_product += left_val * right_val;
        lhs_energy += left_val * left_val;
        rhs_energy += right_val * right_val;
    }

    let norm_product = lhs_energy.sqrt() * rhs_energy.sqrt();
    if !norm_product.is_finite() || norm_product < f64::EPSILON {
        return 0.0_f32;
    }

    let ratio = inner_product / norm_product;
    if !ratio.is_finite() {
        return 0.0_f32;
    }

    ratio.clamp(0.0_f64, 1.0_f64) as f32
}

/// Encodes an `f32` slice into a contiguous little-endian byte buffer (4 bytes per float).
pub fn vec_to_bytes(components: &[f32]) -> Vec<u8> {
    let mut encoded = Vec::with_capacity(components.len().saturating_mul(std::mem::size_of::<f32>()));
    for component in components {
        encoded.extend_from_slice(&component.to_le_bytes());
    }
    encoded
}

/// Decodes little-endian 4-byte words from `raw_bytes` into an `f32` vector.
///
/// Any trailing partial word shorter than 4 bytes is ignored.
pub fn bytes_to_vec(raw_bytes: &[u8]) -> Vec<f32> {
    let (words, _remainder) = raw_bytes.as_chunks::<4>();
    let mut decoded = Vec::with_capacity(words.len());
    for word in words {
        decoded.push(f32::from_le_bytes(*word));
    }
    decoded
}

mod ranking {
    use super::{EntryId, OptionalScore, Score};

    /// Unified ranking record produced by [`super::hybrid_merge`].
    #[derive(Clone, Debug)]
    pub struct HybridRankedItem {
        /// Candidate document or memory identifier.
        pub id: EntryId,
        /// Cosine similarity contribution from vector search, if present.
        pub vector_score: OptionalScore,
        /// Peak-normalized lexical score from full-text search, if present.
        pub keyword_score: OptionalScore,
        /// Linearly combined score used for descending rank order.
        pub final_score: Score,
    }
}

pub use ranking::HybridRankedItem as ScoredResult;

type HitPair = (String, f32);
type RankedList = Vec<ScoredResult>;
const ABSENT_SCORE: OptionalScore = None;

/// Fuses dense vector hits with lexical hits using linear score combination.
/// Lexical scores are normalized against the maximum positive score observed in `lexical_hits`.
pub fn r#hybrid_merge(
    dense_hits: &[HitPair],
    lexical_hits: &[HitPair],
    dense_weight: Score,
    lexical_weight: Score,
    max_results: usize,
) -> RankedList {
    if max_results == 0 || (dense_hits.is_empty() && lexical_hits.is_empty()) {
        return RankedList::default();
    }

    let mut table: HashMap<String, ScoredResult> =
        HashMap::with_capacity(dense_hits.len().saturating_add(lexical_hits.len()));

    for (candidate_id, similarity) in dense_hits {
        if let Some(existing) = table.get_mut(candidate_id) {
            existing.vector_score = Some(*similarity);
        } else {
            table.insert(
                candidate_id.clone(),
                ScoredResult {
                    id: candidate_id.clone(),
                    vector_score: Some(*similarity),
                    keyword_score: ABSENT_SCORE,
                    final_score: 0.0_f32,
                },
            );
        }
    }

    let peak_lexical = lexical_hits
        .iter()
        .map(|(_, raw_score)| *raw_score)
        .fold(0.0_f32, f32::max);
    let normalizer = if peak_lexical < f32::EPSILON {
        1.0_f32
    } else {
        peak_lexical
    };

    for (candidate_id, raw_score) in lexical_hits {
        let scaled_lexical = *raw_score / normalizer;
        if let Some(existing) = table.get_mut(candidate_id) {
            existing.keyword_score = Some(scaled_lexical);
        } else {
            table.insert(
                candidate_id.clone(),
                ScoredResult {
                    id: candidate_id.clone(),
                    vector_score: ABSENT_SCORE,
                    keyword_score: Some(scaled_lexical),
                    final_score: 0.0_f32,
                },
            );
        }
    }

    let mut ranked = RankedList::with_capacity(table.len());
    for (_, mut candidate) in table {
        let dense_part = candidate.vector_score.unwrap_or(0.0_f32);
        let lexical_part = candidate.keyword_score.unwrap_or(0.0_f32);
        candidate.final_score = dense_weight.mul_add(dense_part, lexical_weight * lexical_part);
        ranked.push(candidate);
    }

    ranked.sort_by(|left, right| {
        right
            .final_score
            .partial_cmp(&left.final_score)
            .unwrap_or(Ordering::Equal)
    });
    ranked.truncate(max_results);
    ranked
}

#[cfg(all(test, not(doc)))]
mod tests {
    #![allow(clippy::indexing_slicing, clippy::float_cmp)]
    use super::*;

    #[core::prelude::v1::test]
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    fn cosine_handles_collinear_orthogonal_and_opposite_directions() {
        let unit = [2.0_f32, 4.0, 6.0];
        assert!(
            (cosine_similarity(&unit, &unit) - 1.0).abs() < 1e-4,
            "collinear positive vectors must evaluate to 1.0"
        );

        let neg = [-2.0_f32, -4.0, -6.0];
        assert!(
            (cosine_similarity(&neg, &neg) - 1.0).abs() < 1e-4,
            "identical negative vectors remain collinear with similarity 1.0"
        );
        assert!(
            cosine_similarity(&unit, &neg).abs() < f32::EPSILON,
            "antiparallel vectors clamp to 0.0"
        );

        let x_axis = [1.0_f32, 0.0, 0.0];
        let y_axis = [0.0_f32, 1.0, 0.0];
        assert!(
            cosine_similarity(&x_axis, &y_axis).abs() < 1e-4,
            "orthogonal axes must yield 0.0"
        );

        let close_a: Vec<f32> = (0..1024).map(|idx| (f64::from(idx) * 0.002) as f32).collect();
        let close_b: Vec<f32> = (0..1024)
            .map(|idx| f64::from(idx).mul_add(0.002, 0.0002) as f32)
            .collect();
        assert!(
            cosine_similarity(&close_a, &close_b) > 0.99,
            "high-dimensional nearby vectors should exceed 0.99 similarity"
        );
    }

    #[core::prelude::v1::test]
    fn cosine_degenerates_safely_on_invalid_shapes_or_non_finite_values() {
        let empty: [f32; 0] = [];
        assert_eq!(cosine_similarity(&empty, &empty), 0.0_f32);
        assert_eq!(cosine_similarity(&[1.0, 2.0], &[1.0]), 0.0);
        assert_eq!(cosine_similarity(&[0.0, 0.0], &[3.0, 4.0]), 0.0);
        assert_eq!(cosine_similarity(&[0.0, 0.0], &[0.0, 0.0]), 0.0);
        assert!(cosine_similarity(&[f32::NAN, 1.0], &[1.0, 1.0]).is_finite());
        assert!(cosine_similarity(&[f32::INFINITY, 1.0], &[1.0, 2.0]).is_finite());
    }

    #[core::prelude::v1::test]
    fn blob_codec_roundtrips_extremes_and_drops_trailing_partial_word() {
        assert_eq!(vec_to_bytes(&[]).len(), 0);
        assert_eq!(bytes_to_vec(&[]).len(), 0);
        assert_eq!(bytes_to_vec(&[0xAA, 0xBB, 0xCC]).len(), 0);

        let unaligned = [0_u8, 0, 128, 63, 0xFE];
        let single = bytes_to_vec(&unaligned);
        assert_eq!(single, vec![1.0_f32]);

        let sample = [0.0_f32, -0.0, -7.25, f32::EPSILON, f32::MIN, f32::MAX, f32::NAN];
        let raw = vec_to_bytes(&sample);
        let decoded = bytes_to_vec(&raw);
        assert_eq!(decoded.len(), sample.len());
        for (lhs, rhs) in sample.iter().zip(decoded.iter()) {
            if lhs.is_nan() {
                assert!(rhs.is_nan(), "NaN payload must remain NaN after decode");
            } else {
                assert_eq!(lhs.to_bits(), rhs.to_bits(), "bit pattern mismatch");
            }
        }
    }

    #[core::prelude::v1::test]
    #[allow(clippy::cast_precision_loss)]
    fn hybrid_fusion_combines_normalizes_deduplicates_and_truncates() {
        assert_eq!(hybrid_merge(&[], &[], 0.6, 0.4, 8).len(), 0);
        assert_eq!(hybrid_merge(&[("doc-1".to_owned(), 0.8)], &[], 0.6, 0.4, 0).len(), 0);

        let dense = vec![("doc-a".to_owned(), 0.9_f32), ("doc-b".to_owned(), 0.4_f32)];
        let lexical = vec![("doc-a".to_owned(), 20.0_f32), ("doc-c".to_owned(), 10.0_f32)];
        let fused = hybrid_merge(&dense, &lexical, 0.7, 0.3, 10);
        assert_eq!(fused.len(), 3);
        assert_eq!(fused[0].id, "doc-a");
        assert_eq!(fused[0].vector_score, Some(0.9));
        assert_eq!(fused[0].keyword_score, Some(1.0));
        assert!((fused[0].final_score - 0.93).abs() < 1e-4);

        let doc_c = fused.iter().find(|item| item.id == "doc-c").expect("test: doc-c");
        assert_eq!(doc_c.keyword_score, Some(0.5));

        let dup_dense = vec![("dup".to_owned(), 0.9_f32), ("dup".to_owned(), 0.5_f32)];
        let deduped = hybrid_merge(&dup_dense, &[], 1.0, 0.0, 5);
        assert_eq!(deduped.len(), 1);
        assert_eq!(deduped[0].vector_score, Some(0.5));

        let neg_lexical = vec![("n1".to_owned(), -4.0_f32), ("n2".to_owned(), -1.0_f32)];
        let neg_fused = hybrid_merge(&[], &neg_lexical, 0.5, 0.5, 5);
        assert!(neg_fused.iter().all(|item| item.final_score.is_finite()));

        let many: Vec<(String, f32)> = (0..12)
            .map(|idx| (format!("rec-{idx}"), (idx as f32).mul_add(-0.05, 1.0)))
            .collect();
        assert_eq!(hybrid_merge(&many, &[], 1.0, 0.0, 4).len(), 4);
    }
}
