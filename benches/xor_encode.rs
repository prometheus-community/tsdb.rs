//! XOR and XOR2 chunk encoding microbenchmarks using `benchfmt.rs`.
//!
//! Recommended CLI invocation:
//! ```sh
//! cargo bench --bench xor_encode -- -benchtime 1s -count 8 -cpu 1 -benchmem
//! ```

use std::hint::black_box;
use std::num::NonZeroI64;

use benchfmt::{CountingAlloc, Suite};
use prometheus_tsdb::{EncodedChunk, FloatChunkEncoding, Sample};

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc::new();

const START: i64 = 1_700_000_000_000;

fn samples(point: impl Fn(i64) -> (Option<i64>, i64, f64)) -> Vec<Sample<f64>> {
    (0..120)
        .map(|i| {
            let (start, timestamp, value) = point(i);
            Sample {
                start_timestamp: start.and_then(NonZeroI64::new),
                timestamp,
                value,
            }
        })
        .collect()
}

fn constant(i: i64) -> (Option<i64>, i64, f64) {
    (None, START + i * 15_000, 42.0)
}

fn counter(i: i64) -> (Option<i64>, i64, f64) {
    (None, START + i * 15_000, 1_000.0 + (i as f64) * 3.25)
}

fn irregular(i: i64) -> (Option<i64>, i64, f64) {
    let jitter = ((i * 131) % 997) - 498;
    let value = ((i as f64) * 0.37).sin() * 1_000.0 + (i as f64) * 1.1;
    (None, START + i * 15_000 + jitter, value)
}

fn active_st(i: i64) -> (Option<i64>, i64, f64) {
    let (_, timestamp, value) = counter(i);
    (Some(timestamp - 500 - ((i * 7) % 19) * 3), timestamp, value)
}

fn main() {
    let cases = [
        (
            "XorEncode/case=const_120",
            FloatChunkEncoding::Xor,
            samples(constant),
        ),
        (
            "XorEncode/case=counter_120",
            FloatChunkEncoding::Xor,
            samples(counter),
        ),
        (
            "XorEncode/case=irregular_120",
            FloatChunkEncoding::Xor,
            samples(irregular),
        ),
        (
            "Xor2Encode/case=const_120",
            FloatChunkEncoding::Xor2,
            samples(constant),
        ),
        (
            "Xor2Encode/case=counter_120",
            FloatChunkEncoding::Xor2,
            samples(counter),
        ),
        (
            "Xor2Encode/case=irregular_120",
            FloatChunkEncoding::Xor2,
            samples(irregular),
        ),
        (
            "Xor2Encode/case=active_st_120",
            FloatChunkEncoding::Xor2,
            samples(active_st),
        ),
    ];

    let mut suite = Suite::from_env("prometheus_tsdb").with_alloc(&ALLOC);
    for (name, encoding, input) in cases {
        let encode = move |input: &[Sample<f64>]| {
            EncodedChunk::from_float_samples(encoding, input.iter().copied())
                .expect("valid benchmark input")
        };
        let encoded_bytes = encode(&input).bytes().len() as u64;
        suite = suite.bench(name, move |b| {
            b.set_bytes(encoded_bytes);
            b.report_allocs();
            while b.keep_running() {
                black_box(encode(black_box(&input)));
            }
            b.report_metric(input.len() as f64, "samples/op");
        });
    }
    suite.run();
}
