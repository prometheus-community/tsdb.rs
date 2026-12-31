# tsdb.rs

> Status: Experimental (Work in Progress)

Experimental Rust crate for reading and writing Prometheus TSDB data (blocks, indexes, chunks, WAL, and head storage), under the Prometheus.rs SIG.

## Scope

This repository hosts `prometheus-tsdb`, a standalone Prometheus TSDB read/write crate in Rust, designed to be reusable across [prometheus-community/prometheus.rs](https://github.com/prometheus-community/prometheus.rs) and external Rust tooling.

A few principles guide the repository from day one:

- Read and write compatibility. Support reading and writing Prometheus TSDB on-disk formats and head data with Go [prometheus/prometheus](https://github.com/prometheus/prometheus) as the compatibility reference.
- Minimize dependencies. Rust compile times are slow and dependency sprawl creates real maintenance and supply-chain cost. Prefer writing small, focused code directly over adding a third-party crate so the core crate stays fast to build and easy to audit.
- Standalone and reusable. Living in its own repository lets downstream projects (inside and outside Prometheus) depend on `prometheus-tsdb` without pulling in unrelated monorepo components.
- Future goal: DataFusion pluggability. Optional [Apache DataFusion](https://datafusion.apache.org/) integration (for example, pluggable query/table interfaces) is an exploratory future goal. Any DataFusion integration should remain opt-in (for example, behind a feature flag or in a separate crate) so minimal core consumers do not inherit its dependency footprint.
- Coexistence with Go Prometheus. Go [prometheus/prometheus](https://github.com/prometheus/prometheus) remains the reference implementation for TSDB formats and semantics.

## Reading a block chunk

Given the bytes of a block's `chunks/000001` file and a byte offset from the
block index, `ChunkSegment::new(bytes)?.chunk(offset)?` returns an
`EncodedChunk` borrowing its payload. The reader verifies the record's CRC32C
before returning it. Call `chunk.samples()?` to decode samples on demand.
The caller supplies the file bytes and selects the segment. Index lookup
and head chunk files are outside this API.

## Repository layout

This is an early skeleton and folder layout may evolve as functionality lands.

| Path | Scope |
| :--- | :--- |
| [`src`](./src) | `prometheus-tsdb` crate source (XOR and XOR2 float chunk encoding/decoding). |
| [`benches`](./benches) | Microbenchmarks using `benchfmt.rs`. |
| [`tests`](./tests) | Integration tests comparing Rust codec output against Go Prometheus fixtures. |
| [`testdata`](./testdata) | Test fixtures and reference data generated from Go Prometheus ([details](./testdata/README.md)). |
| [`tools`](./tools) | Go fixture generators run against pinned Go Prometheus commits. |

## Development and testing

Install [mise](https://mise.jdx.dev/) 2026.11.14 or newer, the version CI pins and [`mise.toml`](mise.toml) requires, then run from the repository root:

```sh
mise trust
mise install
mise run build
mise run test
```

[`rust-toolchain.toml`](rust-toolchain.toml) pins the compiler and components for both rustup and mise; [`Cargo.toml`](Cargo.toml) records the minimum supported Rust version, which CI checks separately. [`mise.lock`](mise.lock) locks tool downloads. After changing a tool version, run `mise lock` explicitly and commit the updated lockfile.

The tasks in [`mise.toml`](mise.toml) compile through [mbx](https://mr-boxington.jdx.dev/), which caches compiler outputs across checkouts. Plain Cargo remains supported, but does not use mbx's shared cache.

Use `mise tasks` to list tasks. `mise run fmt-check`, `mise run lint`, `mise run lint-no-default`, `mise run build`, `mise run test`, and `mise run test-no-default` run the corresponding CI checks, and `mise run ci` runs all of them in CI order; `mise run fmt` formats in place. Extra arguments are forwarded to Cargo, and mise consumes the first `--`, so test-binary and benchmark flags need two separators:

```sh
mise run test
mise run test -- -- --nocapture
```

See [CONTRIBUTING.md](./CONTRIBUTING.md) for contribution rules, AI accountability expectations, and how to become a maintainer, and [AGENTS.md](./AGENTS.md) for coding agent instructions.
