//! The native histogram model, like Go's `model/histogram`.
use crate::{ErrorKind, Result};

/// Whether a native histogram follows a counter reset.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum CounterResetHint {
    /// Unknown; readers must compare with the preceding histogram.
    #[default]
    Unknown,
    /// A counter reset happened before this histogram.
    ///
    /// Chunk decoding never yields it, see [`HistogramSamples`](crate::HistogramSamples).
    Reset,
    /// No counter reset happened before this histogram.
    NotReset,
    /// A gauge histogram, to which counter resets do not apply.
    Gauge,
}

/// A run of consecutive native histogram buckets.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Span {
    /// Index of the first bucket for the first span, then the gap to the
    /// previous span.
    pub offset: i32,
    /// Number of buckets in the span.
    pub length: u32,
}

/// A native histogram with integer counts, like Go's `histogram.Histogram`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Histogram {
    /// Counter reset information relative to the preceding sample.
    pub counter_reset_hint: CounterResetHint,
    /// Exponential schema, or -53 for custom bucket bounds.
    ///
    /// Decoding reduces the reserved schemas 9 to 52 to schema 8, like Go.
    pub schema: i32,
    /// Width of the zero bucket. Not used with custom bounds.
    pub zero_threshold: f64,
    /// Observations in the zero bucket.
    pub zero_count: u64,
    /// Total number of observations.
    pub count: u64,
    /// Sum of observations, or the Prometheus stale marker.
    pub sum: f64,
    /// Spans of the positive buckets, or of the custom buckets.
    pub positive_spans: Vec<Span>,
    /// Spans of the negative buckets.
    pub negative_spans: Vec<Span>,
    /// Positive bucket counts: the first is absolute, each other one is the
    /// difference from the bucket before it.
    pub positive_buckets: Vec<i64>,
    /// Negative bucket counts, stored like `positive_buckets`.
    pub negative_buckets: Vec<i64>,
    /// Upper bounds of the custom buckets, without the final `+Inf`.
    pub custom_values: Vec<f64>,
}

/// Schema of histograms with custom bucket bounds.
pub(crate) const CUSTOM_BUCKETS_SCHEMA: i32 = -53;
const SCHEMA_MAX: i32 = 8;
const SCHEMA_MAX_RESERVED: i32 = 52;
const SCHEMA_MIN_RESERVED: i32 = -9;

/// Go `histogram.IsKnownSchema`: includes the schemas reserved for newer
/// Prometheus versions.
pub(crate) fn is_known_schema(schema: i32) -> bool {
    schema == CUSTOM_BUCKETS_SCHEMA || (SCHEMA_MIN_RESERVED..=SCHEMA_MAX_RESERVED).contains(&schema)
}

impl Histogram {
    /// Reduces the reserved schemas 9 to 52 to schema 8, in place.
    ///
    /// The spans must describe exactly the buckets present.
    pub(crate) fn reduce_reserved_resolution(&mut self) -> Result<()> {
        if self.schema <= SCHEMA_MAX {
            return Ok(());
        }
        let shift = self.schema - SCHEMA_MAX;
        reduce(&mut self.positive_spans, &mut self.positive_buckets, shift)?;
        reduce(&mut self.negative_spans, &mut self.negative_buckets, shift)?;
        self.schema = SCHEMA_MAX;
        Ok(())
    }
}

/// Go `reduceResolution` for delta buckets, merging 2^`shift` buckets into one.
///
/// There is never more output than input read, so both vectors are rewritten
/// in place.
fn reduce(spans: &mut Vec<Span>, buckets: &mut Vec<i64>, shift: i32) -> Result<()> {
    // Go sign-extends shifts of 32 and more, Rust does not allow them.
    let shift = shift.min(31);
    let (mut read, mut written, mut spans_written) = (0, 0, 0);
    // Bucket indexes wrap on corrupt spans, like Go's int32.
    let (mut index, mut last_target) = (0i32, 0i32);
    // Absolute counts of the last bucket read and the last bucket written.
    let (mut count, mut target_count) = (0i64, 0i64);
    for n in 0..spans.len() {
        let span = spans[n];
        if n > 0 && span.offset < 0 {
            return Err(ErrorKind::InvalidData("negative histogram span offset").into());
        }
        index = index.wrapping_add(span.offset);
        for _ in 0..span.length {
            let target = (index.wrapping_sub(1) >> shift).wrapping_add(1);
            let delta = buckets[read];
            read += 1;
            index = index.wrapping_add(1);
            if spans_written > 0 && target == last_target {
                count = count.wrapping_add(delta);
                target_count = target_count.wrapping_add(count);
                buckets[written - 1] = buckets[written - 1].wrapping_add(count);
                continue;
            }
            if spans_written == 0 {
                spans[0] = Span {
                    offset: target,
                    length: 1,
                };
                spans_written = 1;
            } else if target == last_target.wrapping_add(1) {
                spans[spans_written - 1].length += 1;
            } else if target > last_target {
                spans[spans_written] = Span {
                    offset: target.wrapping_sub(last_target).wrapping_sub(1),
                    length: 1,
                };
                spans_written += 1;
            } else {
                // Only a wrapped index goes backwards. Go has no branch for
                // it either, and ignores the bucket and its delta.
                continue;
            }
            last_target = target;
            count = count.wrapping_add(delta);
            buckets[written] = count.wrapping_sub(target_count);
            written += 1;
            target_count = count;
        }
    }
    spans.truncate(spans_written);
    buckets.truncate(written);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(offset: i32, length: u32) -> Span {
        Span { offset, length }
    }

    #[test]
    fn known_schemas_match_go() {
        for schema in [-53, -9, -4, 0, 8, 9, 52] {
            assert!(is_known_schema(schema), "{schema}");
        }
        for schema in [i32::MIN, -54, -52, -10, 53, i32::MAX] {
            assert!(!is_known_schema(schema), "{schema}");
        }
    }

    #[test]
    fn supported_schemas_are_not_reduced() {
        for schema in [-53, -9, 0, 8] {
            let histogram = Histogram {
                schema,
                positive_spans: vec![span(1, 1), span(-1, 1)],
                positive_buckets: vec![1, 1],
                ..Default::default()
            };
            let mut reduced = histogram.clone();
            reduced.reduce_reserved_resolution().unwrap();
            assert_eq!(reduced, histogram);
        }
    }

    #[test]
    fn reserved_schemas_reduce_both_sides_in_place() {
        let mut histogram = Histogram {
            schema: 9,
            count: 42,
            // Absolute counts 1, 2, 3, 4, 5 at indexes 0 to 4.
            positive_spans: vec![span(0, 5)],
            positive_buckets: vec![1; 5],
            // Absolute counts 4, 1 at indexes 1 and 8.
            negative_spans: vec![span(1, 1), span(6, 1)],
            negative_buckets: vec![4, -3],
            ..Default::default()
        };
        let storage = histogram.positive_buckets.as_ptr();
        histogram.reduce_reserved_resolution().unwrap();
        assert_eq!(histogram.schema, 8);
        assert_eq!(histogram.count, 42);
        // Index 0 stays alone, 1 and 2 merge, 3 and 4 merge: 1, 5, 9.
        assert_eq!(histogram.positive_spans, [span(0, 3)]);
        assert_eq!(histogram.positive_buckets, [1, 4, 4]);
        assert_eq!(histogram.positive_buckets.as_ptr(), storage);
        assert_eq!(histogram.negative_spans, [span(1, 1), span(2, 1)]);
        assert_eq!(histogram.negative_buckets, [4, -3]);
    }

    #[test]
    fn negative_span_gaps_cannot_be_reduced() {
        let mut histogram = Histogram {
            schema: 9,
            negative_spans: vec![span(0, 1), span(-1, 1)],
            negative_buckets: vec![1, 1],
            ..Default::default()
        };
        assert!(matches!(
            histogram
                .reduce_reserved_resolution()
                .as_ref()
                .map_err(|e| e.kind()),
            Err(ErrorKind::InvalidData(_))
        ));
    }
}
