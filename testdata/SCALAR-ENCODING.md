# Exact scalar chunk encoding

`tools/generate-scalar-encoding-fixtures.go` invokes the real XOR
and XOR2 appenders at Prometheus commit
`bd517f6636ce1b6263dada9dfecb3fe92c84d96f`.
Unpack the compressed JSON inputs first, run the generator from that Go
checkout, and re-pack afterwards:

```sh
./testdata/zst.sh unpack
(cd /path/to/prometheus && go run /path/to/tsdb.rs/tools/generate-scalar-encoding-fixtures.go /path/to/tsdb.rs/testdata/scalar-replay/sizes.json /path/to/tsdb.rs/testdata/scalar-encoding.json)
./testdata/zst.sh pack
```

The 48 cases (16 XOR, 32 XOR2) contain 182,630 input samples and 5,130 exact
payload snapshots. They reuse the independent scalar replay inputs and add
timestamp bucket boundaries (including unchanged values, and both a return to
the value before a stale marker and a changed value after one, on `dod != 0`),
full unsigned timestamp deltas, minimum/maximum timestamps, narrow-to-wide
value-window sweeps covering all 64 `sigbits` widths, XOR2 window union and
reuse/replacement boundaries (`union_extra` 4..7 and reuse extra 10..13 on both
`dod == 0` and `dod != 0`), start-difference varbit buckets from the 3-bit lower
bound upward, delayed first ST changes around index 127, empty chunks and the
maximum 65,535-sample count. Values include ordinary floats, signed zero,
`+Inf`/`-Inf`, stale markers and other NaN payloads. The generator also asserts
that Go panics when appending a 65,536th sample.

`tests/scalar_encoding.rs` compares Rust bytes, encoding tags and
sample counts at every recorded prefix. It also decodes complete outputs and
checks exact float bits, timestamps and ST against input values; XOR has no ST
field. Separate regressions verify that decreasing timestamps and excess samples
return errors and stop consuming the caller's iterator. Rust deliberately
rejects decreasing timestamps instead of encoding a malformed chronological
chunk. Both encodings permit equal timestamps.

Two independent generations are byte-identical. The JSON uses one case per
line to reduce formatting overhead. `scalar-encoding-provenance.json` records
the input, generator and output hashes.
