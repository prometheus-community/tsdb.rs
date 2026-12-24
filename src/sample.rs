use crate::Histogram;
use std::num::NonZeroI64;

/// One sample and its optional start timestamp, in Unix milliseconds.
///
/// The default value type is a scalar float. Chunk iteration uses
/// `Sample<SampleValue>` so one series can hold floats and native histograms.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample<T = f64> {
    /// Start timestamp, or `None` when absent or unknown.
    ///
    /// Prometheus encodes unknown start timestamps as zero. Codecs translate
    /// that sentinel to `None`; known negative start timestamps are preserved.
    pub start_timestamp: Option<NonZeroI64>,
    /// Observation timestamp in milliseconds.
    pub timestamp: i64,
    /// Decoded value, including exact scalar floating-point bits.
    pub value: T,
}

impl<T> Sample<T> {
    /// Transform the value while retaining both timestamps.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Sample<U> {
        Sample {
            start_timestamp: self.start_timestamp,
            timestamp: self.timestamp,
            value: f(self.value),
        }
    }
}

/// The value of a sample decoded from any chunk encoding.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum SampleValue {
    /// Scalar value, including NaNs and the Prometheus stale marker.
    Float(f64),
    /// Native histogram with integer counts.
    ///
    /// Boxed, so that float samples stay small.
    Histogram(Box<Histogram>),
}

impl SampleValue {
    /// Return the scalar value, if this sample is a scalar.
    pub fn as_float(&self) -> Option<f64> {
        match self {
            Self::Float(value) => Some(*value),
            Self::Histogram(_) => None,
        }
    }

    /// Return the integer native histogram, if this sample is one.
    pub fn as_histogram(&self) -> Option<&Histogram> {
        match self {
            Self::Float(_) => None,
            Self::Histogram(histogram) => Some(histogram),
        }
    }

    /// Test for the Prometheus stale NaN. Stale histograms have it as their sum.
    pub fn is_stale(&self) -> bool {
        match self {
            Self::Float(value) => is_stale_nan(*value),
            Self::Histogram(histogram) => is_stale_nan(histogram.sum),
        }
    }
}

/// Bits of the Prometheus stale marker, Go `value.StaleNaN`.
pub const STALE_NAN: u64 = 0x7ff0_0000_0000_0002;

/// Return `true` when `value` has the exact bit pattern of [`STALE_NAN`]
/// (Go `value.IsStaleNaN`).
pub fn is_stale_nan(value: f64) -> bool {
    value.to_bits() == STALE_NAN
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_stale_matches_only_prometheus_stale_nan() {
        let stale = f64::from_bits(STALE_NAN);
        assert!(is_stale_nan(stale));
        assert!(SampleValue::Float(stale).is_stale());
        let histogram = |sum| {
            SampleValue::Histogram(Box::new(Histogram {
                sum,
                ..Default::default()
            }))
        };
        assert!(histogram(stale).is_stale());

        let non_stale = [
            f64::NAN,
            // Quiet NaN with the same payload (2).
            f64::from_bits(0x7ff8_0000_0000_0002),
            // Negative signaling NaN with payload 2 (negative stale NaN).
            f64::from_bits(0xfff0_0000_0000_0002),
            // Signaling NaN with a different payload.
            f64::from_bits(0x7ff0_0000_0000_0001),
            0.0,
            -0.0,
            1.0,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ];
        for value in non_stale {
            assert!(
                !is_stale_nan(value)
                    && !SampleValue::Float(value).is_stale()
                    && !histogram(value).is_stale(),
                "bits={:#018x} should not be stale",
                value.to_bits()
            );
        }
    }

    #[test]
    fn sample_map_and_as_float_preserve_timestamps_and_bits() {
        assert_eq!(std::mem::size_of::<Sample<f64>>(), 24);
        let sample = Sample {
            timestamp: 42,
            start_timestamp: NonZeroI64::new(-10),
            value: -0.0_f64,
        };
        let mapped = sample.map(SampleValue::Float);
        assert_eq!(mapped.timestamp, 42);
        assert_eq!(mapped.start_timestamp, NonZeroI64::new(-10));
        assert_eq!(
            mapped.value.as_float().unwrap().to_bits(),
            (-0.0_f64).to_bits()
        );
    }
}
