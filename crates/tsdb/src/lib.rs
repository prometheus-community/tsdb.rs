//! Experimental no-op skeleton for reading and writing Prometheus TSDB data in Rust.
//!
//! This crate is a placeholder established in the initial repository skeleton for
//! [`tsdb.rs`](https://github.com/prometheus-community/tsdb.rs).
//! Real storage, WAL, block read/write, and optional integrations will land in follow-up PRs.

/// No-op time series database placeholder.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct NoopTsdb;

impl NoopTsdb {
    /// Creates a new no-op TSDB instance.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Accepts a single sample and discards it.
    pub fn append(&mut self, _timestamp_ms: i64, _value: f64) {}
}

impl Drop for NoopTsdb {
    fn drop(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::NoopTsdb;

    #[test]
    fn noop_tsdb_append_and_drop() {
        let mut db = NoopTsdb::new();
        db.append(1_700_000_000_000, 42.0);
        drop(db);
    }
}
