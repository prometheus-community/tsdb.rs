//! Prometheus TSDB data in native Rust types and iterators.
//!
//! This version encodes and decodes float chunks byte for byte like
//! Prometheus: classic XOR (encoding tag 1) and XOR2 (tag 4), which also
//! stores start timestamps. It also decodes integer native histogram chunks,
//! without (tag 2) and with start timestamps (tag 5). [`EncodedChunk`] holds
//! one chunk payload, [`ChunkSamples`] decodes any supported payload, and
//! [`XorSamples`], [`Xor2Samples`] and [`HistogramSamples`] decode one encoding
//! without dispatch. Histogram encoding, float histograms, blocks, the WAL and
//! the head are added separately.
//!
//! ```
//! use prometheus_tsdb::{EncodedChunk, FloatChunkEncoding, Sample};
//!
//! let samples = [1_000, 2_000, 3_000].map(|timestamp| Sample {
//!     timestamp,
//!     start_timestamp: None,
//!     value: 1.0,
//! });
//! let chunk = EncodedChunk::from_float_samples(FloatChunkEncoding::Xor, samples)?;
//! assert_eq!(chunk.num_samples(), 3);
//! for sample in chunk.samples()? {
//!     let sample = sample?;
//!     println!("{} {:?}", sample.timestamp, sample.value);
//! }
//! # Ok::<(), prometheus_tsdb::Error>(())
//! ```

mod bits;
mod chunk;
mod encode;
mod error;
mod histogram;
mod histogram_chunk;
mod sample;
mod scalar_chunk;
mod st;
mod xor;
mod xor2;

pub use chunk::{ChunkEncoding, ChunkSamples, EncodedChunk};
pub use error::{Error, ErrorKind, Result};
pub use histogram::{CounterResetHint, Histogram, Span};
pub use histogram_chunk::HistogramSamples;
pub use sample::{STALE_NAN, Sample, SampleValue, is_stale_nan};
pub use scalar_chunk::FloatChunkEncoding;
pub use xor::XorSamples;
pub use xor2::Xor2Samples;

#[cfg(test)]
#[path = "../tests/support/zst.rs"]
mod test_zst;
