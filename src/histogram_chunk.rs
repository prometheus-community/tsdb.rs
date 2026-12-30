//! Integer native histogram chunk decoding, like Go's `chunkenc/histogram.go`,
//! `histogram_st.go` and `histogram_meta.go`.
use std::{borrow::Cow, iter::FusedIterator, sync::Arc};

use crate::{
    CounterResetHint, ErrorKind, Histogram, Result, Sample, Span,
    bits::Bits,
    histogram::{CUSTOM_BUCKETS_SCHEMA, Reduction, SCHEMA_MAX, is_known_schema, try_with_capacity},
    sample::is_stale_nan,
    st::StartTimestamp,
};

pub(crate) const HEADER_LENGTH: usize = 3;
/// The sample count of chunks with start timestamps has 14 bits; the two bits
/// above it are the counter reset header.
pub(crate) const ST_SAMPLE_COUNT_MASK: u16 = 0x3fff;

const COUNTER_RESET_MASK: u8 = 0b1100_0000;
const GAUGE: u8 = 0b1100_0000;

/// Decodes integer native histogram chunk payloads.
///
/// The input includes the three-byte chunk header and excludes the segment's
/// length, encoding tag and checksum. Every sample owns its buckets. The spans
/// and the custom bounds are stored once per chunk, and its samples share them.
///
/// Like Go, a stale sample has only its `sum` set, and the counter reset hint
/// of the first sample is [`CounterResetHint::Unknown`] unless the chunk holds
/// gauges, whatever the header says: the chunk before it may be missing.
///
/// Timestamps never decrease: like in the float decoders, and unlike in Go, a
/// delta that is negative or overflows is an error.
///
/// An error exhausts the iterator.
#[derive(Clone, Debug)]
pub struct HistogramSamples<'a> {
    bits: Bits<'a>,
    /// Present only in chunks with start timestamps.
    st: Option<StartTimestamp>,
    gauge: bool,
    remaining: u16,
    decoded: u16,
    layout: Layout,
    timestamp: i64,
    timestamp_delta: u64,
    count: Counter,
    zero_count: Counter,
    sum: XorValue,
    positive: Buckets,
    negative: Buckets,
}

impl<'a> HistogramSamples<'a> {
    /// Creates an iterator over a histogram payload (tag 2), checking its header.
    ///
    /// Sample bodies are checked lazily during iteration. This does not verify
    /// a segment checksum, which is outside the payload.
    pub fn new(data: &'a [u8]) -> Result<Self> {
        Self::from_storage(Cow::Borrowed(data), 0, false)
    }

    /// Like [`Self::new`], for a payload with start timestamps (tag 5).
    pub fn with_start_timestamps(data: &'a [u8]) -> Result<Self> {
        Self::from_storage(Cow::Borrowed(data), 0, true)
    }

    pub(crate) fn from_storage(
        data: Cow<'a, [u8]>,
        offset: usize,
        start_timestamps: bool,
    ) -> Result<Self> {
        let header: [u8; HEADER_LENGTH] = data
            .get(offset..)
            .and_then(|data| data.get(..HEADER_LENGTH))
            .ok_or_else(|| crate::Error::from(ErrorKind::UnexpectedEof))?
            .try_into()
            .unwrap();
        let count = u16::from_be_bytes([header[0], header[1]]);
        // Start timestamps take the third byte, which moves the counter reset
        // header to the top of the sample count.
        let (remaining, counter_reset, st) = if start_timestamps {
            let st = StartTimestamp::new(header[2]);
            (count & ST_SAMPLE_COUNT_MASK, header[0], Some(st))
        } else {
            (count, header[2], None)
        };
        Ok(Self {
            bits: Bits::from_storage(data, offset + HEADER_LENGTH),
            st,
            gauge: counter_reset & COUNTER_RESET_MASK == GAUGE,
            remaining,
            decoded: 0,
            layout: Layout::default(),
            timestamp: 0,
            timestamp_delta: 0,
            count: Counter::default(),
            zero_count: Counter::default(),
            sum: XorValue::default(),
            positive: Buckets::default(),
            negative: Buckets::default(),
        })
    }

    /// Detach the remaining decoder state from its borrowed payload.
    /// Already owned payloads are moved without copying.
    pub fn into_owned(self) -> HistogramSamples<'static> {
        HistogramSamples {
            bits: self.bits.into_owned(),
            st: self.st,
            gauge: self.gauge,
            remaining: self.remaining,
            decoded: self.decoded,
            layout: self.layout,
            timestamp: self.timestamp,
            timestamp_delta: self.timestamp_delta,
            count: self.count,
            zero_count: self.zero_count,
            sum: self.sum,
            positive: self.positive,
            negative: self.negative,
        }
    }

    fn decode(&mut self) -> Result<Sample<Histogram>> {
        let previous_timestamp = self.timestamp;
        if self.decoded == 0 {
            self.decode_first()?;
        } else {
            self.decode_next()?;
        }
        let start_timestamp = match &mut self.st {
            Some(st) => st.read(
                &mut self.bits,
                self.decoded,
                self.timestamp,
                previous_timestamp,
            )?,
            None => None,
        };
        Ok(Sample {
            start_timestamp,
            timestamp: self.timestamp,
            value: self.histogram()?,
        })
    }

    /// Decodes the layout and the first sample, which has absolute values.
    fn decode_first(&mut self) -> Result<()> {
        let bits = &mut self.bits;
        self.layout = Layout::read(bits)?;
        self.timestamp = bits.varbit_int()?;
        self.count.value = bits.varbit_uint()?;
        self.zero_count.value = bits.varbit_uint()?;
        self.sum.bits = bits.read(64)?;
        self.positive = Buckets::read(bits, &self.layout.positive_spans)?;
        self.negative = Buckets::read(bits, &self.layout.negative_spans)?;
        self.layout.reduce(&mut self.positive, &mut self.negative)
    }

    /// Decodes a later sample. All its integers are deltas of deltas; for the
    /// second sample the previous delta is zero. Like in Go, they wrap, except
    /// for the timestamp.
    fn decode_next(&mut self) -> Result<()> {
        let bits = &mut self.bits;
        self.timestamp_delta = self.timestamp_delta.wrapping_add(bits.varbit_int()? as u64);
        self.timestamp = self
            .timestamp
            .checked_add_unsigned(self.timestamp_delta)
            .ok_or(ErrorKind::InvalidData("histogram timestamp overflow"))?;
        self.count.advance(bits)?;
        self.zero_count.advance(bits)?;
        self.sum.advance(bits)?;
        // Stale samples end after the sum.
        if !is_stale_nan(f64::from_bits(self.sum.bits)) {
            self.positive.advance(bits)?;
            self.negative.advance(bits)?;
        }
        Ok(())
    }

    /// Builds the histogram of the sample just decoded.
    fn histogram(&self) -> Result<Histogram> {
        let sum = f64::from_bits(self.sum.bits);
        if is_stale_nan(sum) {
            return Ok(Histogram {
                sum,
                ..Default::default()
            });
        }
        Ok(Histogram {
            counter_reset_hint: if self.gauge {
                CounterResetHint::Gauge
            } else if self.decoded > 0 {
                CounterResetHint::NotReset
            } else {
                CounterResetHint::Unknown
            },
            schema: self.layout.schema,
            zero_threshold: self.layout.zero_threshold,
            zero_count: self.zero_count.value,
            count: self.count.value,
            sum,
            positive_spans: Arc::clone(&self.layout.positive_spans),
            negative_spans: Arc::clone(&self.layout.negative_spans),
            positive_buckets: self.positive.output()?,
            negative_buckets: self.negative.output()?,
            custom_values: Arc::clone(&self.layout.custom_values),
        })
    }
}

impl Iterator for HistogramSamples<'_> {
    type Item = Result<Sample<Histogram>>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let sample = self.decode();
        if sample.is_ok() {
            self.remaining -= 1;
            self.decoded += 1;
        } else {
            self.remaining = 0;
        }
        Some(sample)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(usize::from(self.remaining)))
    }
}

impl FusedIterator for HistogramSamples<'_> {}

/// What all histograms of a chunk share, stored once before the first sample.
///
/// Empty spans and custom bounds take no space in later samples, so copying
/// them for each sample would not be bounded by the size of the chunk.
#[derive(Clone, Debug, Default)]
struct Layout {
    schema: i32,
    zero_threshold: f64,
    positive_spans: Arc<[Span]>,
    negative_spans: Arc<[Span]>,
    custom_values: Arc<[f64]>,
}

impl Layout {
    fn read(bits: &mut Bits<'_>) -> Result<Self> {
        let zero_threshold = match bits.read(8)? {
            0 => 0.0,
            255 => f64::from_bits(bits.read(64)?),
            // Powers of two from 2^-243 to 2^10, by their IEEE 754 exponent.
            code => f64::from_bits((code + 779) << 52),
        };
        let schema = i32::try_from(bits.varbit_int()?)
            .ok()
            .filter(|&schema| is_known_schema(schema))
            .ok_or(ErrorKind::InvalidData("unknown histogram schema"))?;
        Ok(Self {
            schema,
            zero_threshold,
            // `Arc` has no fallible constructor for slices. These copies are
            // made once per chunk, of vectors that `allocate` has bounded.
            positive_spans: read_spans(bits)?.into(),
            negative_spans: read_spans(bits)?.into(),
            custom_values: if schema == CUSTOM_BUCKETS_SCHEMA {
                read_custom_values(bits)?.into()
            } else {
                Arc::default()
            },
        })
    }

    /// Reduces the reserved schemas 9 to 52 to schema 8, like Go.
    fn reduce(&mut self, positive: &mut Buckets, negative: &mut Buckets) -> Result<()> {
        if self.schema <= SCHEMA_MAX {
            return Ok(());
        }
        let shift = self.schema - SCHEMA_MAX;
        for (spans, buckets) in [
            (&mut self.positive_spans, positive),
            (&mut self.negative_spans, negative),
        ] {
            let (reduced, reduction) = Reduction::new(spans, buckets.values.len(), shift)?;
            *spans = reduced.into();
            buckets.reduction = Some(reduction);
        }
        self.schema = SCHEMA_MAX;
        Ok(())
    }
}

/// Allocates for `count` items that take at least `min_bits` each, so that a
/// corrupt count cannot allocate more than a multiple of the input size.
fn allocate<T>(count: u64, min_bits: usize, bits: &Bits<'_>) -> Result<Vec<T>> {
    let count = usize::try_from(count)
        .ok()
        .filter(|&count| count <= bits.remaining_bits() / min_bits)
        .ok_or(ErrorKind::UnexpectedEof)?;
    try_with_capacity(count)
}

fn read_spans(bits: &mut Bits<'_>) -> Result<Vec<Span>> {
    let count = bits.varbit_uint()?;
    let mut spans = allocate(count, 2, bits)?;
    for _ in 0..count {
        let length = u32::try_from(bits.varbit_uint()?)
            .map_err(|_| ErrorKind::InvalidData("histogram span length overflow"))?;
        let offset = i32::try_from(bits.varbit_int()?)
            .map_err(|_| ErrorKind::InvalidData("histogram span offset overflow"))?;
        spans.push(Span { offset, length });
    }
    Ok(spans)
}

fn read_custom_values(bits: &mut Bits<'_>) -> Result<Vec<f64>> {
    let count = bits.varbit_uint()?;
    // The shortest bound is a five-bit number of thousandths.
    let mut values = allocate(count, 5, bits)?;
    for _ in 0..count {
        values.push(match bits.varbit_uint()? {
            0 => f64::from_bits(bits.read(64)?),
            thousandths => (thousandths - 1) as f64 / 1000.0,
        });
    }
    Ok(values)
}

/// An unsigned count stored as deltas of deltas.
#[derive(Clone, Debug, Default)]
struct Counter {
    value: u64,
    delta: i64,
}

impl Counter {
    fn advance(&mut self, bits: &mut Bits<'_>) -> Result<()> {
        self.delta = self.delta.wrapping_add(bits.varbit_int()?);
        self.value = self.value.wrapping_add_signed(self.delta);
        Ok(())
    }
}

/// The buckets of one side, each stored as deltas of deltas over time.
#[derive(Clone, Debug, Default)]
struct Buckets {
    /// Differences between neighboring buckets, like [`Histogram`]'s.
    values: Vec<i64>,
    /// Differences of `values` from the previous sample.
    deltas: Vec<i64>,
    /// Present only in reserved schemas.
    reduction: Option<Reduction>,
}

impl Buckets {
    fn read(bits: &mut Bits<'_>, spans: &[Span]) -> Result<Self> {
        let count = spans.iter().fold(0u64, |count, span| {
            count.saturating_add(u64::from(span.length))
        });
        let mut values = allocate(count, 1, bits)?;
        let mut deltas = allocate(count, 1, bits)?;
        for _ in 0..count {
            values.push(bits.varbit_int()?);
            deltas.push(0);
        }
        Ok(Self {
            values,
            deltas,
            reduction: None,
        })
    }

    /// The buckets for a sample's histogram, in at most the supported resolution.
    fn output(&self) -> Result<Vec<i64>> {
        if let Some(reduction) = &self.reduction {
            return reduction.apply(&self.values);
        }
        let mut values = try_with_capacity(self.values.len())?;
        values.extend_from_slice(&self.values);
        Ok(values)
    }

    fn advance(&mut self, bits: &mut Bits<'_>) -> Result<()> {
        for (value, delta) in self.values.iter_mut().zip(&mut self.deltas) {
            *delta = delta.wrapping_add(bits.varbit_int()?);
            *value = value.wrapping_add(*delta);
        }
        Ok(())
    }
}

/// A float stored as the XOR with its previous value, like Go's `xorRead`.
#[derive(Clone, Debug)]
struct XorValue {
    bits: u64,
    leading: u8,
    width: u8,
}

impl Default for XorValue {
    fn default() -> Self {
        Self {
            bits: 0,
            leading: 0,
            width: 64,
        }
    }
}

impl XorValue {
    fn advance(&mut self, bits: &mut Bits<'_>) -> Result<()> {
        if bits.read(1)? == 0 {
            return Ok(());
        }
        if bits.read(1)? != 0 {
            self.leading = bits.read(5)? as u8;
            self.width = match bits.read(6)? as u8 {
                0 => 64,
                width => width,
            };
            if self.leading + self.width > 64 {
                return Err(ErrorKind::InvalidData("invalid histogram sum window").into());
            }
        }
        let trailing = 64 - self.leading - self.width;
        self.bits ^= bits.read(self.width)? << trailing;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode::BitBytes;

    /// Applies the fields, given with their widths, to a sum of zero bits.
    fn advance(sum: &mut XorValue, fields: &[(u64, u32)]) -> Result<u64> {
        let mut bytes = BitBytes::default();
        for &(value, width) in fields {
            bytes.write(value, width);
        }
        sum.advance(&mut Bits::new(&bytes.bytes))?;
        Ok(sum.bits)
    }

    #[test]
    fn sum_windows_must_fit_in_64_bits() {
        // Leading zeros and raw width, where 0 is 64.
        for (leading, width) in [(1, 0), (31, 0), (31, 34), (2, 63)] {
            let fields = [(0b11, 2), (leading, 5), (width, 6), (u64::MAX, 64)];
            let error = advance(&mut XorValue::default(), &fields).unwrap_err();
            assert!(matches!(
                error.kind(),
                ErrorKind::InvalidData("invalid histogram sum window")
            ));
        }
        for (leading, width, expected) in [
            (31, 33, (1 << 33) - 1),
            (0, 0, u64::MAX),
            (1, 63, u64::MAX >> 1),
        ] {
            let fields = [(0b11, 2), (leading, 5), (width, 6), (u64::MAX, 64)];
            let sum = advance(&mut XorValue::default(), &fields).unwrap();
            assert_eq!(sum, expected);
        }
    }

    #[test]
    fn sum_window_reuse_before_any_window_has_64_bits() {
        let mut sum = XorValue::default();
        let value = 0x8000_0000_0000_0001;
        assert_eq!(advance(&mut sum, &[(0b10, 2), (value, 64)]).unwrap(), value);
        // Then it reuses the last window: four bits after 31 leading zeros.
        let fields = [(0b11, 2), (31, 5), (4, 6), (0, 4)];
        assert_eq!(advance(&mut sum, &fields).unwrap(), value);
        let reused = advance(&mut sum, &[(0b10, 2), (0b1001, 4)]).unwrap();
        assert_eq!(reused, value ^ (0b1001 << 29));
    }

    #[test]
    fn constructors_reject_short_headers() {
        for header in [&[][..], &[0], &[0, 0]] {
            for samples in [
                HistogramSamples::new(header),
                HistogramSamples::with_start_timestamps(header),
            ] {
                assert!(matches!(
                    samples.unwrap_err().kind(),
                    ErrorKind::UnexpectedEof
                ));
            }
        }
        assert!(HistogramSamples::new(&[0; 3]).unwrap().next().is_none());
        let mut samples = HistogramSamples::with_start_timestamps(&[0; 3]).unwrap();
        assert!(samples.next().is_none());
    }
}
