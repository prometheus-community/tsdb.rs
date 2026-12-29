//! Lookup and checksum an encoded block chunk without decoding samples.
//!
//! Recommended CLI invocation:
//! ```sh
//! cargo bench --bench chunk_segment -- -benchtime 1s -count 8 -cpu 1 -benchmem
//! ```

use std::hint::black_box;

use benchfmt::{CountingAlloc, Suite};
use prometheus_tsdb::ChunkSegment;

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc::new();

fn main() {
    let segment = ChunkSegment::new(include_bytes!("../testdata/chunk-segment/000001")).unwrap();
    let mut suite = Suite::from_env("prometheus_tsdb").with_alloc(&ALLOC);
    for (offset, samples) in [(16, 5), (53, 120)] {
        let chunk = segment.chunk(offset).unwrap();
        assert_eq!(chunk.num_samples(), samples);
        let size = chunk.bytes().len();
        suite = suite.bench(format!("ChunkSegment/samples={samples}"), move |b| {
            b.set_bytes(size as u64);
            b.report_allocs();
            while b.keep_running() {
                black_box(segment.chunk(black_box(offset)).unwrap());
            }
        });
    }
    suite.run();
}
