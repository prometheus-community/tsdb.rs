//! Integer native histogram chunks decoded like Go's iterator.
#[path = "support/zst.rs"]
mod zst;

use std::{num::NonZeroI64, sync::Arc};

use prometheus_tsdb::{
    ChunkEncoding, ChunkSamples, CounterResetHint, EncodedChunk, ErrorKind, Histogram,
    HistogramSamples, Result, STALE_NAN, Sample, Span,
};
use serde::Deserialize;

/// A sample as Go decoded it, with floats as their hexadecimal bits.
#[derive(Clone, Debug, Deserialize, PartialEq)]
struct Expected {
    timestamp: i64,
    start: i64,
    hint: u8,
    schema: i32,
    zero_threshold: String,
    zero_count: u64,
    count: u64,
    sum: String,
    positive_spans: Vec<GoSpan>,
    negative_spans: Vec<GoSpan>,
    positive_buckets: Vec<i64>,
    negative_buckets: Vec<i64>,
    custom_values: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
struct GoSpan {
    offset: i32,
    length: u32,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    encoding: u8,
    hex: String,
    samples: Vec<Expected>,
}

impl Case {
    fn payload(&self) -> Vec<u8> {
        let digits = self.hex.as_bytes().as_chunks::<2>().0;
        digits
            .iter()
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    fn encoding(&self) -> ChunkEncoding {
        ChunkEncoding::try_from(self.encoding).unwrap()
    }
}

fn cases() -> Vec<Case> {
    let json = zst::text(include_bytes!("../testdata/histogram-decoding.json.zst"));
    let cases: Vec<Case> = serde_json::from_str(&json).unwrap();
    assert_eq!(cases.len(), 85);
    cases
}

fn bits(value: f64) -> String {
    format!("{:016x}", value.to_bits())
}

fn go_spans(spans: &[Span]) -> Vec<GoSpan> {
    spans
        .iter()
        .map(|&Span { offset, length }| GoSpan { offset, length })
        .collect()
}

fn describe(sample: &Sample<Histogram>) -> Expected {
    let histogram = &sample.value;
    Expected {
        timestamp: sample.timestamp,
        start: sample.start_timestamp.map_or(0, NonZeroI64::get),
        hint: match histogram.counter_reset_hint {
            CounterResetHint::Unknown => 0,
            CounterResetHint::Reset => 1,
            CounterResetHint::NotReset => 2,
            CounterResetHint::Gauge => 3,
        },
        schema: histogram.schema,
        zero_threshold: bits(histogram.zero_threshold),
        zero_count: histogram.zero_count,
        count: histogram.count,
        sum: bits(histogram.sum),
        positive_spans: go_spans(&histogram.positive_spans),
        negative_spans: go_spans(&histogram.negative_spans),
        positive_buckets: histogram.positive_buckets.clone(),
        negative_buckets: histogram.negative_buckets.clone(),
        custom_values: histogram.custom_values.iter().copied().map(bits).collect(),
    }
}

/// The histogram samples of any chunk, described like the fixture's.
fn decode(samples: ChunkSamples<'_>) -> impl Iterator<Item = Result<Expected>> {
    samples.map(|sample| {
        let sample = sample?;
        assert_eq!(sample.value.as_float(), None);
        let histogram = sample.value.as_histogram().expect("a histogram").clone();
        assert_eq!(
            sample.value.is_stale(),
            histogram.sum.to_bits() == STALE_NAN
        );
        Ok(describe(&sample.map(|_| histogram)))
    })
}

#[test]
fn histograms_decode_like_go() {
    for case in cases() {
        let payload = case.payload();
        let chunk = EncodedChunk::new(case.encoding(), &payload).unwrap();
        assert_eq!(chunk.num_samples(), case.samples.len(), "{}", case.name);
        let decoded: Result<Vec<_>> = decode(chunk.samples().unwrap()).collect();
        let decoded = decoded.unwrap();
        for (index, (actual, expected)) in decoded.iter().zip(&case.samples).enumerate() {
            let encoding = case.encoding;
            assert_eq!(actual, expected, "{} tag {encoding} #{index}", case.name);
        }
        assert_eq!(decoded.len(), case.samples.len(), "{}", case.name);
    }
}

#[test]
fn owned_chunks_move_their_payload_into_the_iterator() {
    for case in cases() {
        let payload = case.payload();
        let storage = payload.as_ptr();
        let chunk = EncodedChunk::from_bytes(case.encoding(), payload).unwrap();
        assert_eq!(chunk.bytes().as_ptr(), storage);
        let chunk = chunk.into_owned();
        assert_eq!(chunk.bytes().as_ptr(), storage);
        let decoded: Vec<_> = decode(chunk.into_samples().unwrap())
            .map(Result::unwrap)
            .collect();
        assert_eq!(decoded, case.samples, "{}", case.name);
    }
}

#[test]
fn samples_share_the_layout_of_their_chunk() {
    for name in ["exponential_120", "custom_120", "reserved_120"] {
        for case in cases().iter().filter(|case| case.name == name) {
            let payload = case.payload();
            let samples: Vec<_> = ChunkSamples::new(case.encoding(), &payload)
                .unwrap()
                .map(|sample| sample.unwrap().value.as_histogram().unwrap().clone())
                .collect();
            for pair in samples.windows(2) {
                let [a, b] = pair else { unreachable!() };
                assert!(Arc::ptr_eq(&a.positive_spans, &b.positive_spans));
                assert!(Arc::ptr_eq(&a.negative_spans, &b.negative_spans));
                assert!(Arc::ptr_eq(&a.custom_values, &b.custom_values));
            }
        }
    }
}

/// Empty spans take no bits after the first sample. When each sample copied or
/// reduced them, this chunk of 64 KiB took 64 GiB of copies and minutes.
#[test]
fn empty_spans_cost_nothing_in_later_samples() {
    const SPANS: usize = 130_000;
    // A zero threshold and all of the samples are zero bits.
    for (schema, spans) in [("0", SPANS), ("110001001", 0)] {
        let layout = format!("00000000{schema}111110{SPANS:018b}");
        let bits = layout.len() + 2 * SPANS + 1 + 3 + 64 + 4 * 65_534;
        let mut payload = vec![0xff, 0xff, 0];
        payload.extend(packed(&layout));
        payload.resize(3 + bits.div_ceil(8), 0);
        assert!(payload.len() < 65_536);
        let mut count = 0;
        for sample in HistogramSamples::new(&payload).unwrap() {
            assert_eq!(sample.unwrap().value.positive_spans.len(), spans);
            count += 1;
        }
        assert_eq!(count, 65_535);
    }
}

#[test]
fn iterators_detach_from_their_payload_midway() {
    for case in cases() {
        let half = case.samples.len() / 2;
        let payload = case.payload();
        let mut direct = match case.encoding() {
            ChunkEncoding::Histogram => HistogramSamples::new(&payload),
            _ => HistogramSamples::with_start_timestamps(&payload),
        }
        .unwrap();
        let mut dispatched = ChunkSamples::new(case.encoding(), &payload).unwrap();
        for _ in 0..half {
            direct.next().unwrap().unwrap();
            dispatched.next().unwrap().unwrap();
        }
        let (mut direct, dispatched) = (direct.into_owned(), dispatched.into_owned());
        drop(payload);
        let rest = case.samples.len() - half;
        assert_eq!(direct.size_hint(), (0, Some(rest)));
        assert_eq!(dispatched.size_hint(), (0, Some(rest)));
        let samples: Vec<_> = direct.by_ref().map(|s| describe(&s.unwrap())).collect();
        assert_eq!(samples, case.samples[half..], "{}", case.name);
        assert!(direct.next().is_none());
        assert_eq!(direct.size_hint(), (0, Some(0)));
        let samples: Vec<_> = decode(dispatched).map(Result::unwrap).collect();
        assert_eq!(samples, case.samples[half..], "{}", case.name);
    }
}

#[test]
fn truncated_payloads_yield_whole_samples_then_one_error() {
    for case in cases().iter().filter(|case| case.hex.len() < 1_000) {
        let payload = case.payload();
        for end in 0..payload.len() {
            let samples = ChunkSamples::new(case.encoding(), &payload[..end]);
            if end < 3 {
                let error = samples.err().unwrap();
                assert!(matches!(error.kind(), ErrorKind::UnexpectedEof));
                continue;
            }
            let mut samples = decode(samples.unwrap());
            let mut whole = 0;
            let error = loop {
                match samples.next().expect("an error before the end") {
                    Ok(sample) => assert_eq!(sample, case.samples[whole], "{}", case.name),
                    Err(error) => break error,
                }
                whole += 1;
            };
            assert!(matches!(error.kind(), ErrorKind::UnexpectedEof));
            assert_eq!(samples.size_hint(), (0, Some(0)));
            assert!(samples.next().is_none());
            assert!(samples.next().is_none());
        }
    }
}

#[test]
fn corrupt_payloads_never_panic() {
    let mut errors = 0;
    for case in cases().iter().filter(|case| case.hex.len() < 1_000) {
        let mut payload = case.payload();
        for bit in 0..payload.len() * 8 {
            payload[bit / 8] ^= 1 << (bit % 8);
            let mut samples = ChunkSamples::new(case.encoding(), &payload).unwrap();
            if let Some(error) = samples.by_ref().find_map(Result::err) {
                assert!(matches!(
                    error.kind(),
                    ErrorKind::UnexpectedEof | ErrorKind::InvalidData(_)
                ));
                errors += 1;
            }
            assert_eq!(samples.size_hint(), (0, Some(0)));
            assert!(samples.next().is_none());
            assert!(samples.next().is_none());
            payload[bit / 8] ^= 1 << (bit % 8);
        }
    }
    assert!(errors > 0);
}

/// Packs a string of bits into bytes, padded with zeros.
fn packed(bits: &str) -> Vec<u8> {
    bits.as_bytes()
        .chunks(8)
        .map(|byte| {
            let digits = std::str::from_utf8(byte).unwrap();
            u8::from_str_radix(digits, 2).unwrap() << (8 - byte.len())
        })
        .collect()
}

/// A chunk of one histogram whose layout starts with `layout`, a string of
/// bits, after a zero threshold of 0. Ones pad it, enough for any count.
fn decode_layout(layout: &str) -> ErrorKind {
    let mut payload = vec![0, 1, 0, 0];
    payload.extend(packed(&format!("{layout:1<4096}")));
    let mut samples = HistogramSamples::new(&payload).unwrap();
    let error = samples.next().unwrap().unwrap_err();
    assert_eq!(samples.size_hint(), (0, Some(0)));
    assert!(samples.next().is_none());
    assert!(samples.next().is_none());
    error.into_kind()
}

#[test]
fn layouts_that_go_would_truncate_or_allocate_for_are_rejected() {
    let wide = |value: i64| format!("11111111{value:064b}");
    for schema in [-54, -10, 53, 1 << 32, i64::MIN] {
        assert!(matches!(
            decode_layout(&wide(schema)),
            ErrorKind::InvalidData("unknown histogram schema")
        ));
    }
    // Schema 0 is one zero bit, one span is 10001, an empty length or offset 0.
    assert!(matches!(
        decode_layout(&format!("010001{}0", wide(1 << 32))),
        ErrorKind::InvalidData("histogram span length overflow")
    ));
    assert!(matches!(
        decode_layout(&format!("0100010{}", wide(1 << 31))),
        ErrorKind::InvalidData("histogram span offset overflow")
    ));
    // Counts beyond the input: spans, buckets and custom bounds.
    let custom_schema = wide(-53);
    for layout in [
        format!("0{}", wide(-1)),
        format!("010001{}00", wide(i64::from(u32::MAX))),
        // Two spans whose lengths add up to zero in 32 bits.
        format!("010010{}010001000", wide(i64::from(u32::MAX))),
        format!("{custom_schema}00{}", wide(i64::MAX)),
    ] {
        assert!(matches!(decode_layout(&layout), ErrorKind::UnexpectedEof));
    }
}

#[test]
fn negative_span_gaps_of_reserved_schemas_are_rejected() {
    // Two spans of one bucket, at offsets 0 and -1.
    let spans = "100101000101000110111";
    assert!(matches!(
        decode_layout(&format!("110001001{spans}0")),
        ErrorKind::InvalidData("negative histogram span offset")
    ));
    // The same on the negative side.
    assert!(matches!(
        decode_layout(&format!("1100010010{spans}")),
        ErrorKind::InvalidData("negative histogram span offset")
    ));
}

/// Decodes samples without buckets at timestamps given as deltas of deltas.
fn decode_timestamps(deltas_of_deltas: &[i64]) -> (Vec<i64>, Option<ErrorKind>) {
    // Zero threshold 0, schema 0 and no spans.
    let mut bits = "0".repeat(11);
    for (index, delta) in deltas_of_deltas.iter().enumerate() {
        // Zero counts and sum. The first sum has 64 bits.
        let sum_bits = if index == 0 { 64 } else { 1 };
        bits += &format!("11111111{delta:064b}00{}", "0".repeat(sum_bits));
    }
    let mut payload = vec![0, deltas_of_deltas.len() as u8, 0];
    payload.extend(packed(&bits));
    let mut samples = HistogramSamples::new(&payload).unwrap();
    let mut timestamps = Vec::new();
    let mut error = None;
    for sample in samples.by_ref() {
        match sample {
            Ok(sample) => timestamps.push(sample.timestamp),
            Err(e) => error = Some(e.into_kind()),
        }
    }
    assert_eq!(samples.size_hint(), (0, Some(0)));
    assert!(samples.next().is_none());
    (timestamps, error)
}

#[test]
fn timestamps_cover_their_range_but_never_decrease() {
    let (timestamps, error) = decode_timestamps(&[i64::MIN, -1, 1]);
    assert_eq!(timestamps, [i64::MIN, i64::MAX, i64::MAX]);
    assert!(error.is_none());

    for (deltas, valid) in [
        // An overflow, a negative first delta, and a delta that gets negative.
        (&[i64::MAX, 1][..], &[i64::MAX][..]),
        (&[10, -1], &[10]),
        (&[10, 5, -6], &[10, 15]),
    ] {
        let (timestamps, error) = decode_timestamps(deltas);
        assert_eq!(timestamps, valid);
        assert!(matches!(
            error,
            Some(ErrorKind::InvalidData("histogram timestamp overflow"))
        ));
    }
}

#[test]
fn start_timestamp_chunks_share_the_count_with_the_reset_header() {
    let count = |encoding, header: [u8; 3]| {
        let chunk = EncodedChunk::new(encoding, &header).unwrap();
        let samples = chunk.samples().unwrap();
        assert_eq!(samples.size_hint(), (0, Some(chunk.num_samples())));
        chunk.num_samples()
    };
    assert_eq!(count(ChunkEncoding::Histogram, [0xff; 3]), 0xffff);
    assert_eq!(count(ChunkEncoding::HistogramSt, [0xff; 3]), 0x3fff);
    assert_eq!(count(ChunkEncoding::HistogramSt, [0xc0, 5, 0]), 5);
}
