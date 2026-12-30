//! Scalar chunk encoding.

use crate::ErrorKind;
use crate::{
    Result, Sample,
    encode::{BitBytes, in_bits},
    sample::STALE_NAN,
};

/// Scalar chunk encoding.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum FloatChunkEncoding {
    /// Classic XOR (tag 1), without start timestamps. This is the default,
    /// like Go.
    #[default]
    Xor,
    /// XOR2 (tag 4), retaining recorded start timestamps.
    Xor2,
}

/// A scalar chunk being appended to, like Go's `chunkenc.XORChunk` and
/// `chunkenc.XOR2Chunk` appenders.
#[derive(Clone, Debug)]
pub(crate) struct ScalarChunk {
    encoding: FloatChunkEncoding,
    sink: BitBytes,
    count: usize,
    timestamp: i64,
    delta: u64,
    value: u64,
    // 255 until the first value header is written.
    leading: u32,
    trailing: u32,
    start_timestamp: i64,
    st_difference: i64,
    st_header: u8,
}

impl ScalarChunk {
    pub(crate) fn new(encoding: FloatChunkEncoding) -> Result<Self> {
        let mut sink = BitBytes::default();
        sink.bytes
            .try_reserve(64)
            .map_err(|_| ErrorKind::AllocationFailed)?;
        // The two-byte sample count, then XOR2's start timestamp header.
        let header_bits = match encoding {
            FloatChunkEncoding::Xor => 16,
            FloatChunkEncoding::Xor2 => 24,
        };
        sink.write(0, header_bits);
        Ok(Self {
            encoding,
            sink,
            count: 0,
            timestamp: 0,
            delta: 0,
            value: 0,
            leading: 255,
            trailing: 0,
            start_timestamp: 0,
            st_difference: 0,
            st_header: 0,
        })
    }

    /// Append one sample, checking capacity and timestamp order first.
    pub(crate) fn append_checked(&mut self, sample: Sample<f64>) -> Result<()> {
        if self.count == usize::from(u16::MAX) {
            return Err(ErrorKind::ChunkCapacityExceeded.into());
        }
        if self.count > 0 && sample.timestamp < self.timestamp {
            return Err(ErrorKind::OutOfOrderTimestamp.into());
        }
        // A sample needs at most 80 timestamp, 78 value and 72 ST bits.
        self.sink
            .bytes
            .try_reserve(32)
            .map_err(|_| ErrorKind::AllocationFailed)?;
        self.append(sample.timestamp, sample.start_timestamp, sample.value);
        Ok(())
    }

    #[inline]
    fn append(
        &mut self,
        timestamp: i64,
        start_timestamp: Option<std::num::NonZeroI64>,
        value: f64,
    ) {
        match self.encoding {
            FloatChunkEncoding::Xor => self.append_xor(timestamp, value.to_bits()),
            FloatChunkEncoding::Xor2 => self.append_xor2(
                timestamp,
                start_timestamp.map_or(0, std::num::NonZeroI64::get),
                value.to_bits(),
            ),
        }
    }

    /// Go's `xorAppender.Append`. Start timestamps are not stored.
    #[inline]
    fn append_xor(&mut self, timestamp: i64, bits: u64) {
        let delta = timestamp.wrapping_sub(self.timestamp) as u64;
        match self.count {
            0 => {
                self.sink.varint(timestamp);
                self.sink.write(bits, 64);
            }
            1 => {
                self.sink.uvarint(delta);
                self.xor_value(bits);
            }
            _ => {
                let dod = delta.wrapping_sub(self.delta) as i64;
                if dod == 0 {
                    self.sink.write(0, 1);
                } else if in_bits(dod, 14) {
                    self.sink.write((0b10 << 14) | ((dod as u64) & 0x3fff), 16);
                } else if in_bits(dod, 17) {
                    self.sink
                        .write((0b110 << 17) | ((dod as u64) & 0x1_ffff), 20);
                } else if in_bits(dod, 20) {
                    self.sink
                        .write((0b1110 << 20) | ((dod as u64) & 0xf_ffff), 24);
                } else {
                    self.sink.write(0b1111, 4);
                    self.sink.write(dod as u64, 64);
                }
                self.xor_value(bits);
            }
        }
        self.value = bits;
        self.finish_sample(timestamp, delta);
    }

    /// Go's `xor2Appender.Append`. A `start` of 0 means unknown.
    #[inline]
    fn append_xor2(&mut self, timestamp: i64, start: i64, bits: u64) {
        let delta = timestamp.wrapping_sub(self.timestamp) as u64;
        match self.count {
            0 => {
                self.sink.varint(timestamp);
                self.sink.write(bits, 64);
                if start != 0 {
                    self.sink.varint(timestamp.wrapping_sub(start));
                    self.st_header = 128;
                }
            }
            1 => {
                self.sink.uvarint(delta);
                self.xor2_value(bits);
                self.xor2_start_timestamp(start);
            }
            _ => {
                self.xor2_joint(delta.wrapping_sub(self.delta) as i64, bits);
                self.xor2_start_timestamp(start);
            }
        }
        // Stale markers do not replace the value later samples are XORed with.
        if bits != STALE_NAN {
            self.value = bits;
        }
        self.start_timestamp = start;
        self.finish_sample(timestamp, delta);
        self.sink.header(2, self.st_header);
    }

    /// Record an appended sample and update the sample count header.
    #[inline]
    fn finish_sample(&mut self, timestamp: i64, delta: u64) {
        self.delta = if self.count == 0 { 0 } else { delta };
        self.timestamp = timestamp;
        self.count += 1;
        self.sink.header(0, (self.count >> 8) as u8);
        self.sink.header(1, self.count as u8);
    }

    /// Go's `xorWrite`.
    #[inline]
    fn xor_value(&mut self, bits: u64) {
        let delta = self.value ^ bits;
        if delta == 0 {
            self.sink.write(0, 1);
            return;
        }
        let leading = delta.leading_zeros().min(31);
        let trailing = delta.trailing_zeros();
        if self.leading != 255 && leading >= self.leading && trailing >= self.trailing {
            self.write_in_window(0b10, 2, delta);
        } else {
            self.write_new_window(0b11, 2, leading, trailing, delta);
        }
    }

    /// Go's `encodeJoint`: the delta of delta and the value share a control
    /// prefix.
    #[inline]
    fn xor2_joint(&mut self, dod: i64, bits: u64) {
        if dod == 0 {
            if bits == STALE_NAN {
                self.sink.write(0b11111, 5);
            } else if bits == self.value {
                self.sink.write(0, 1);
            } else {
                // The `10` control is written together with the window control.
                self.xor2_window(self.value ^ bits, (0b100, 3), (0b101, 3), 11);
            }
            return;
        }
        if (-4096..=4095).contains(&dod) {
            self.sink.write((0b110 << 13) | ((dod as u64) & 0x1fff), 16);
        } else if (-524288..=524287).contains(&dod) {
            self.sink
                .write((0b1110 << 20) | ((dod as u64) & 0xf_ffff), 24);
        } else {
            self.sink.write(0b11110, 5);
            self.sink.write(dod as u64, 64);
        }
        self.xor2_value(bits);
    }

    /// Go's `writeVDelta` for XOR2.
    #[inline]
    fn xor2_value(&mut self, bits: u64) {
        if bits == STALE_NAN {
            self.sink.write(0b111, 3);
        } else if bits == self.value {
            self.sink.write(0, 1);
        } else {
            self.xor2_window(self.value ^ bits, (0b10, 2), (0b110, 3), 12);
        }
    }

    /// Write a non-zero value delta, in the current window or in a new one.
    ///
    /// `reuse` and `replace` are the control bits and their width. `overhead`
    /// is what a new window costs on top of reusing the current one. Go has
    /// two copies of this: `writeVDelta` and `writeVDeltaKnownNonZero`.
    #[inline]
    fn xor2_window(&mut self, delta: u64, reuse: (u64, u32), replace: (u64, u32), overhead: u32) {
        let mut leading = delta.leading_zeros().min(31);
        let mut trailing = delta.trailing_zeros();
        if self.leading != 255 {
            if leading >= self.leading && trailing >= self.trailing {
                if leading + trailing <= self.leading + self.trailing + overhead {
                    self.write_in_window(reuse.0, reuse.1, delta);
                    return;
                }
            } else {
                // When widening, keep the old boundaries if that adds at most
                // half of the overhead in payload bits.
                let union_leading = leading.min(self.leading);
                let union_trailing = trailing.min(self.trailing);
                if leading + trailing - union_leading - union_trailing <= overhead / 2 {
                    leading = union_leading;
                    trailing = union_trailing;
                }
            }
        }
        self.write_new_window(replace.0, replace.1, leading, trailing, delta);
    }

    /// Write the start timestamp of any sample but the first, if needed.
    #[inline]
    fn xor2_start_timestamp(&mut self, start: i64) {
        let difference = self.timestamp.wrapping_sub(start);
        if self.st_header & 127 != 0 {
            self.sink
                .varbit(difference.wrapping_sub(self.st_difference));
            self.st_difference = difference;
        } else if start != self.start_timestamp || self.count == 127 {
            self.sink.varbit(difference);
            self.st_difference = difference;
            self.st_header |= self.count as u8;
        }
    }

    /// Write `prefix`, then the bits of `delta` inside the current window.
    #[inline]
    fn write_in_window(&mut self, prefix: u64, prefix_width: u32, delta: u64) {
        let sig_bits = 64 - self.leading - self.trailing;
        self.write_pair(prefix, prefix_width, delta >> self.trailing, sig_bits);
    }

    /// Write `prefix`, a new window, then the bits of `delta` inside it.
    #[inline]
    fn write_new_window(
        &mut self,
        prefix: u64,
        prefix_width: u32,
        leading: u32,
        trailing: u32,
        delta: u64,
    ) {
        self.leading = leading;
        self.trailing = trailing;
        let sig_bits = 64 - leading - trailing;
        // Go stores 64 significant bits as 0.
        let header = (prefix << 11) | (u64::from(leading) << 6) | u64::from(sig_bits & 63);
        self.write_pair(header, prefix_width + 11, delta >> trailing, sig_bits);
    }

    /// Write two fields, with a single write when they fit in 64 bits.
    #[inline]
    fn write_pair(&mut self, first: u64, first_width: u32, second: u64, second_width: u32) {
        if first_width + second_width <= 64 {
            self.sink
                .write((first << second_width) | second, first_width + second_width);
        } else {
            self.sink.write(first, first_width);
            self.sink.write(second, second_width);
        }
    }

    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.sink.bytes
    }
}

pub(crate) fn encode(
    encoding: FloatChunkEncoding,
    samples: impl IntoIterator<Item = Sample<f64>>,
) -> Result<Vec<u8>> {
    let mut chunk = ScalarChunk::new(encoding)?;
    for sample in samples {
        chunk.append_checked(sample)?;
    }
    Ok(chunk.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Case {
        name: String,
        encoding: u8,
        points: Vec<Point>,
    }
    #[derive(Deserialize)]
    struct Point {
        time: i64,
        start: i64,
        bits: String,
        bytes: usize,
    }

    #[test]
    fn encoded_lengths_match_go_after_every_append() {
        let cases: Vec<Case> = serde_json::from_str(&crate::test_zst::text(include_bytes!(
            "../testdata/scalar-replay/sizes.json.zst"
        )))
        .unwrap();
        assert_eq!(cases.len(), 14);
        for case in cases {
            let encoding = match case.encoding {
                1 => FloatChunkEncoding::Xor,
                4 => FloatChunkEncoding::Xor2,
                other => panic!("{}: encoding {other}", case.name),
            };
            let mut chunk = ScalarChunk::new(encoding).unwrap();
            for (i, p) in case.points.iter().enumerate() {
                chunk.append(
                    p.time,
                    std::num::NonZeroI64::new(p.start),
                    f64::from_bits(u64::from_str_radix(&p.bits, 16).unwrap()),
                );
                assert_eq!(
                    chunk.sink.len(),
                    p.bytes,
                    "{} encoding {} sample {i}",
                    case.name,
                    case.encoding
                );
            }
        }
    }

    #[test]
    fn xor2_dod_zero_union_widening_boundary() {
        // With dod == 0, union widening allows up to 5 extra
        // payload bits (`overhead / 2 = 11 / 2 = 5`), matching Go's
        // `writeVDeltaKnownNonZero`. Cost 5 keeps the union; cost 6 replaces.
        for (extra, expected_trailing) in [(5u32, 20u32), (6, 26)] {
            let mut chunk = ScalarChunk::new(FloatChunkEncoding::Xor2).unwrap();
            let mut v = 0u64;
            chunk.append(0, None, f64::from_bits(v));
            // Sample 1 establishes window (leading = 20, trailing = 20).
            v ^= (1u64 << (63 - 20)) | (1u64 << 20);
            chunk.append(10, None, f64::from_bits(v));
            assert_eq!((chunk.leading, chunk.trailing), (20, 20));
            // Sample 2 has dod == 0, leading = 19 (< 20), trailing = 20 + extra
            // => union_extra == extra.
            v ^= (1u64 << (63 - 19)) | (1u64 << (20 + extra));
            chunk.append(20, None, f64::from_bits(v));
            assert_eq!(
                (chunk.leading, chunk.trailing),
                (19, expected_trailing),
                "union_extra={extra}"
            );
            let bytes = chunk.into_bytes();
            let decoded: Vec<_> = crate::Xor2Samples::new(&bytes)
                .unwrap()
                .collect::<Result<Vec<_>>>()
                .unwrap();
            assert_eq!(decoded.len(), 3);
            assert_eq!(decoded[2].value.to_bits(), v);
        }
    }

    #[test]
    fn xor2_first_window_is_not_widened() {
        // Before the first value header there is no window to widen. Taking the
        // initial `trailing` of 0 as one would cost no more than half of the
        // overhead here: 6 bits after a timestamp change, 5 with dod == 0.
        let cases = [
            (vec![0, 1u64 << 6], 6),
            (vec![STALE_NAN, STALE_NAN, 1u64 << 5], 5),
        ];
        for (values, expected_trailing) in cases {
            let mut chunk = ScalarChunk::new(FloatChunkEncoding::Xor2).unwrap();
            for (i, &bits) in values.iter().enumerate() {
                assert_eq!(chunk.leading, 255, "sample {i} of {values:x?}");
                chunk.append(i as i64 * 10, None, f64::from_bits(bits));
            }
            assert_eq!(
                (chunk.leading, chunk.trailing),
                (31, expected_trailing),
                "{values:x?}"
            );
        }
    }
}
