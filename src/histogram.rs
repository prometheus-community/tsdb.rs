//! The native histogram model, like Go's `model/histogram`.
use std::sync::Arc;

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
///
/// Spans and custom bounds are reference-counted, because all the histograms of
/// a chunk have the same ones. Build them with `vec.into()`.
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
    pub positive_spans: Arc<[Span]>,
    /// Spans of the negative buckets.
    pub negative_spans: Arc<[Span]>,
    /// Positive bucket counts: the first is absolute, each other one is the
    /// difference from the bucket before it.
    pub positive_buckets: Vec<i64>,
    /// Negative bucket counts, stored like `positive_buckets`.
    pub negative_buckets: Vec<i64>,
    /// Upper bounds of the custom buckets, without the final `+Inf`.
    pub custom_values: Arc<[f64]>,
}

/// Schema of histograms with custom bucket bounds.
pub(crate) const CUSTOM_BUCKETS_SCHEMA: i32 = -53;
/// The finest supported exponential schema.
pub(crate) const SCHEMA_MAX: i32 = 8;
const SCHEMA_MAX_RESERVED: i32 = 52;
const SCHEMA_MIN_RESERVED: i32 = -9;

/// Go `histogram.IsKnownSchema`: includes the schemas reserved for newer
/// Prometheus versions.
pub(crate) fn is_known_schema(schema: i32) -> bool {
    schema == CUSTOM_BUCKETS_SCHEMA || (SCHEMA_MIN_RESERVED..=SCHEMA_MAX_RESERVED).contains(&schema)
}

/// Allocates an empty vector, with an error instead of an abort on failure.
pub(crate) fn try_with_capacity<T>(capacity: usize) -> Result<Vec<T>> {
    let mut items = Vec::new();
    items
        .try_reserve_exact(capacity)
        .map_err(|_| ErrorKind::AllocationFailed)?;
    Ok(items)
}

/// What the reduction does with one bucket.
#[derive(Clone, Copy, Debug)]
enum Step {
    /// Starts the next reduced bucket.
    Start,
    /// Adds to the reduced bucket started last.
    Merge,
    /// Ignores the bucket and its delta.
    Skip,
}

/// Go `reduceResolution` for delta buckets, merging 2^`shift` buckets into one.
///
/// Go does it for every histogram. The outcome of all but the counts depends
/// only on the spans, so it is computed once per chunk here.
#[derive(Clone, Debug)]
pub(crate) struct Reduction {
    /// One step per bucket.
    steps: Vec<Step>,
    /// Number of reduced buckets.
    reduced: usize,
}

impl Reduction {
    /// Returns the reduced spans too. `spans` must describe exactly `buckets`
    /// buckets.
    pub(crate) fn new(spans: &[Span], buckets: usize, shift: i32) -> Result<(Vec<Span>, Self)> {
        // Go sign-extends shifts of 32 and more, Rust does not allow them.
        let shift = shift.min(31);
        let mut steps = try_with_capacity(buckets)?;
        // A span never becomes more than one, and an empty one disappears.
        let mut reduced_spans: Vec<Span> = try_with_capacity(spans.len().min(buckets))?;
        let mut reduced = 0;
        // Bucket indexes wrap on corrupt spans, like Go's int32.
        let (mut index, mut last_target) = (0i32, 0i32);
        for (n, span) in spans.iter().enumerate() {
            if n > 0 && span.offset < 0 {
                return Err(ErrorKind::InvalidData("negative histogram span offset").into());
            }
            index = index.wrapping_add(span.offset);
            for _ in 0..span.length {
                let target = (index.wrapping_sub(1) >> shift).wrapping_add(1);
                index = index.wrapping_add(1);
                match reduced_spans.last_mut() {
                    None => reduced_spans.push(Span {
                        offset: target,
                        length: 1,
                    }),
                    Some(_) if target == last_target => {
                        steps.push(Step::Merge);
                        continue;
                    }
                    Some(last) if target == last_target.wrapping_add(1) => last.length += 1,
                    Some(_) if target > last_target => reduced_spans.push(Span {
                        offset: target.wrapping_sub(last_target).wrapping_sub(1),
                        length: 1,
                    }),
                    // Only a wrapped index goes backwards. Go has no branch for
                    // it either, and ignores the bucket and its delta.
                    Some(_) => {
                        steps.push(Step::Skip);
                        continue;
                    }
                }
                steps.push(Step::Start);
                reduced += 1;
                last_target = target;
            }
        }
        Ok((reduced_spans, Self { steps, reduced }))
    }

    /// Reduces the buckets of one histogram.
    pub(crate) fn apply(&self, buckets: &[i64]) -> Result<Vec<i64>> {
        let mut output = try_with_capacity(self.reduced)?;
        // Absolute counts of the last bucket read and the last reduced bucket.
        let (mut count, mut reduced_count) = (0i64, 0i64);
        for (step, &delta) in self.steps.iter().zip(buckets) {
            match step {
                Step::Start => {
                    count = count.wrapping_add(delta);
                    output.push(count.wrapping_sub(reduced_count));
                    reduced_count = count;
                }
                Step::Merge => {
                    count = count.wrapping_add(delta);
                    reduced_count = reduced_count.wrapping_add(count);
                    if let Some(last) = output.last_mut() {
                        *last = last.wrapping_add(count);
                    }
                }
                Step::Skip => {}
            }
        }
        Ok(output)
    }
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
    fn buckets_merge_into_the_reduced_spans() {
        // Absolute counts 1, 2, 3, 4, 5 at indexes 0 to 4: index 0 stays alone,
        // 1 and 2 merge, 3 and 4 merge, to 1, 5, 9.
        let (spans, reduction) = Reduction::new(&[span(0, 5)], 5, 1).unwrap();
        assert_eq!(spans, [span(0, 3)]);
        assert_eq!(reduction.apply(&[1; 5]).unwrap(), [1, 4, 4]);
        // The same reduction applies to other counts: 5, 4, 3, 2, 1.
        assert_eq!(reduction.apply(&[5, -1, -1, -1, -1]).unwrap(), [5, 2, -4]);

        // Absolute counts 4, 1 at indexes 1 and 8, with an empty span between.
        let spans = [span(1, 1), span(2, 0), span(4, 1)];
        let (spans, reduction) = Reduction::new(&spans, 2, 1).unwrap();
        assert_eq!(spans, [span(1, 1), span(2, 1)]);
        assert_eq!(reduction.apply(&[4, -3]).unwrap(), [4, -3]);
    }

    #[test]
    fn negative_span_gaps_cannot_be_reduced() {
        let error = Reduction::new(&[span(0, 1), span(-1, 1)], 2, 1).unwrap_err();
        assert!(matches!(
            error.kind(),
            ErrorKind::InvalidData("negative histogram span offset")
        ));
    }
}
