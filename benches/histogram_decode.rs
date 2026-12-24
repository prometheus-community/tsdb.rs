//! Native histogram chunk decoding microbenchmarks using `benchfmt.rs`.
//!
//! Recommended CLI invocation:
//! ```sh
//! cargo bench --bench histogram_decode -- -benchtime 1s -count 8 -cpu 1 -benchmem
//! ```

#[path = "../tests/support/zst.rs"]
mod zst;

use std::hint::black_box;

use benchfmt::{CountingAlloc, Suite};
use prometheus_tsdb::{HistogramSamples, Result};

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc::new();

fn samples(encoding: u64, payload: &[u8]) -> Result<HistogramSamples<'_>> {
    match encoding {
        2 => HistogramSamples::new(payload),
        _ => HistogramSamples::with_start_timestamps(payload),
    }
}

fn main() {
    let corpus: serde_json::Value = serde_json::from_str(&zst::text(include_bytes!(
        "../testdata/histogram-decoding.json.zst"
    )))
    .expect("valid histogram-decoding.json");
    let mut suite = Suite::from_env("prometheus_tsdb").with_alloc(&ALLOC);
    for (benchmark, encoding) in [("HistogramDecode", 2), ("HistogramStDecode", 5)] {
        for name in ["exponential_120", "custom_120", "reserved_120"] {
            let case = corpus
                .as_array()
                .expect("array")
                .iter()
                .find(|case| case["encoding"] == encoding && case["name"] == name)
                .expect("benchmark case");
            let hex = case["hex"].as_str().expect("hex string");
            let payload: Vec<u8> = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                .collect();
            let expected_samples = samples(encoding, &payload).expect("valid chunk").count();
            suite = suite.bench(format!("{benchmark}/case={name}"), move |b| {
                b.set_bytes(payload.len() as u64);
                b.report_allocs();
                while b.keep_running() {
                    for sample in samples(encoding, black_box(&payload)).expect("valid chunk") {
                        black_box(sample.expect("valid sample"));
                    }
                }
                b.report_metric(expected_samples as f64, "samples/op");
            });
        }
    }
    suite.run();
}
