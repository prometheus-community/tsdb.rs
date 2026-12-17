//! XOR and XOR2 chunk decoding microbenchmarks using `benchfmt.rs`.
//!
//! Recommended CLI invocation:
//! ```sh
//! cargo bench --bench xor_decode -- -benchtime 1s -count 8 -cpu 1 -benchmem
//! ```

use std::hint::black_box;
use std::num::NonZeroI64;

use benchfmt::{CountingAlloc, Suite};
use prometheus_tsdb::{EncodedChunk, FloatChunkEncoding, Sample, Xor2Samples, XorSamples};

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc::new();

fn encode(
    encoding: FloatChunkEncoding,
    samples: impl IntoIterator<Item = (i64, Option<NonZeroI64>, f64)>,
) -> Vec<u8> {
    let chunk = EncodedChunk::from_float_samples(
        encoding,
        samples
            .into_iter()
            .map(|(timestamp, start_timestamp, value)| Sample {
                timestamp,
                start_timestamp,
                value,
            }),
    )
    .expect("valid benchmark input");
    chunk.bytes().to_vec()
}

fn fixture_mixed_300(encoding: &str) -> Vec<u8> {
    let corpus: serde_json::Value =
        serde_json::from_str(include_str!("../testdata/codec-edges.json"))
            .expect("valid codec-edges.json");
    let case = corpus
        .as_array()
        .expect("array")
        .iter()
        .find(|case| case["encoding"] == encoding && case["name"] == "deterministic_mixed_300")
        .expect("deterministic_mixed_300 case");
    case["hex"]
        .as_str()
        .expect("hex string")
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn main() {
    let xor_cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "short_4",
            encode(
                FloatChunkEncoding::Xor,
                [(1_000, 1.0), (16_000, 1.0), (31_000, 2.0), (46_000, 3.0)]
                    .into_iter()
                    .map(|(t, v)| (t, None, v)),
            ),
        ),
        (
            "short_10_const",
            encode(
                FloatChunkEncoding::Xor,
                (0..10).map(|i| (1_700_000_000_000 + i * 15_000, None, 42.0)),
            ),
        ),
        (
            "short_10_varying",
            encode(
                FloatChunkEncoding::Xor,
                (0..10).map(|i| {
                    let jitter = ((i * 7) % 5) * 13;
                    (
                        1_700_000_000_000 + i * 15_000 + jitter,
                        None,
                        100.0 + (i as f64) * 1.37,
                    )
                }),
            ),
        ),
        (
            "regular_120_const",
            encode(
                FloatChunkEncoding::Xor,
                (0..120).map(|i| (1_700_000_000_000 + i * 15_000, None, 42.0)),
            ),
        ),
        (
            "regular_120_counter",
            encode(
                FloatChunkEncoding::Xor,
                (0..120).map(|i| {
                    (
                        1_700_000_000_000 + i * 15_000,
                        None,
                        1_000.0 + (i as f64) * 3.25,
                    )
                }),
            ),
        ),
        (
            "irregular_120",
            encode(
                FloatChunkEncoding::Xor,
                (0..120).map(|i| {
                    let jitter = ((i * 131) % 997) - 498;
                    let value = ((i as f64) * 0.37).sin() * 1_000.0 + (i as f64) * 1.1;
                    (1_700_000_000_000 + i * 15_000 + jitter, None, value)
                }),
            ),
        ),
        ("mixed_300", fixture_mixed_300("xor")),
    ];

    let const_st = NonZeroI64::new(1_699_999_000_000);
    let xor2_cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "regular_120_no_st",
            encode(
                FloatChunkEncoding::Xor2,
                (0..120).map(|i| {
                    (
                        1_700_000_000_000 + i * 15_000,
                        None,
                        1_000.0 + (i as f64) * 3.25,
                    )
                }),
            ),
        ),
        (
            "regular_120_const_st",
            encode(
                FloatChunkEncoding::Xor2,
                (0..120).map(|i| {
                    (
                        1_700_000_000_000 + i * 15_000,
                        const_st,
                        1_000.0 + (i as f64) * 3.25,
                    )
                }),
            ),
        ),
        (
            "regular_120_active_st",
            encode(
                FloatChunkEncoding::Xor2,
                (0..120).map(|i| {
                    let t = 1_700_000_000_000 + i * 15_000;
                    let st = NonZeroI64::new(t - 500 - ((i * 7) % 19) * 3);
                    (t, st, 1_000.0 + (i as f64) * 3.25)
                }),
            ),
        ),
        ("mixed_300", fixture_mixed_300("xor2")),
    ];

    let mut suite = Suite::from_env("prometheus_tsdb").with_alloc(&ALLOC);
    for (name, payload) in xor_cases {
        let expected_samples = XorSamples::new(&payload).expect("valid chunk").count();
        suite = suite.bench(format!("XorDecode/case={name}"), move |b| {
            b.set_bytes(payload.len() as u64);
            b.report_allocs();
            while b.keep_running() {
                let mut count = 0usize;
                let mut checksum = 0u64;
                for sample in XorSamples::new(black_box(payload.as_slice())).expect("valid chunk") {
                    let sample = sample.expect("valid sample");
                    checksum ^= sample.timestamp as u64 ^ sample.value.to_bits();
                    count += 1;
                }
                black_box(checksum);
                debug_assert_eq!(count, expected_samples);
            }
            b.report_metric(expected_samples as f64, "samples/op");
        });
    }
    for (name, payload) in xor2_cases {
        let expected_samples = Xor2Samples::new(&payload).expect("valid chunk").count();
        suite = suite.bench(format!("Xor2Decode/case={name}"), move |b| {
            b.set_bytes(payload.len() as u64);
            b.report_allocs();
            while b.keep_running() {
                let mut count = 0usize;
                let mut checksum = 0u64;
                for sample in Xor2Samples::new(black_box(payload.as_slice())).expect("valid chunk")
                {
                    let sample = sample.expect("valid sample");
                    checksum ^= sample.timestamp as u64
                        ^ sample.start_timestamp.map_or(0, NonZeroI64::get) as u64
                        ^ sample.value.to_bits();
                    count += 1;
                }
                black_box(checksum);
                debug_assert_eq!(count, expected_samples);
            }
            b.report_metric(expected_samples as f64, "samples/op");
        });
    }
    suite.run();
}
