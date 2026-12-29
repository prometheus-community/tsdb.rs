//! Immutable block segment framing and Go ChunkOrIterable compatibility.

use prometheus_tsdb::{ChunkSegment, ErrorKind, Result};
use serde::Deserialize;

const SEGMENT: &[u8] = include_bytes!("../testdata/chunk-segment/000001");

#[derive(Deserialize)]
struct Record {
    offset: u32,
    encoding: u8,
    count: usize,
    payload: String,
}

fn records() -> Vec<Record> {
    serde_json::from_str(include_str!("../testdata/chunk-segment/expected.json")).unwrap()
}

#[test]
fn go_records_are_borrowed_and_readable_in_any_order() -> Result<()> {
    let records = records();
    assert_eq!(records.len(), 4);
    let segment = ChunkSegment::new(SEGMENT)?;
    for record in records.iter().rev() {
        let chunk = segment.chunk(record.offset)?;
        assert_eq!(chunk.encoding().as_u8(), record.encoding);
        assert_eq!(chunk.num_samples(), record.count);
        let payload = (0..record.payload.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&record.payload[i..i + 2], 16).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(chunk.bytes(), payload);
        assert!(SEGMENT.as_ptr_range().contains(&chunk.bytes().as_ptr()));
        let samples = chunk.samples()?.collect::<Result<Vec<_>>>()?;
        assert_eq!(samples.len(), record.count);
        for (i, sample) in samples.iter().enumerate() {
            assert_eq!(sample.timestamp, i as i64 * 1000 - 2000);
            assert_eq!(sample.start_timestamp, None);
            if record.count == 5 {
                let bits = [
                    (-0.0_f64).to_bits(),
                    0,
                    f64::INFINITY.to_bits(),
                    f64::NEG_INFINITY.to_bits(),
                    prometheus_tsdb::STALE_NAN,
                ];
                assert_eq!(sample.value.as_float().unwrap().to_bits(), bits[i]);
            }
        }
    }
    Ok(())
}

#[test]
fn validates_only_the_header_at_open() -> Result<()> {
    for end in 0..8 {
        assert!(matches!(
            ChunkSegment::new(&SEGMENT[..end]).unwrap_err().kind(),
            ErrorKind::UnexpectedEof
        ));
    }
    let mut header = SEGMENT[..8].to_vec();
    header[5..].fill(0xff);
    let segment = ChunkSegment::new(&header)?;
    assert!(matches!(
        segment.chunk(8).unwrap_err().kind(),
        ErrorKind::UnexpectedEof
    ));

    header[4] = 2;
    assert!(matches!(
        ChunkSegment::new(&header).unwrap_err().kind(),
        ErrorKind::UnsupportedVersion {
            format: "chunk segment",
            version: 2
        }
    ));
    header[4] = 1;
    for i in 0..4 {
        header[i] ^= 1;
        assert!(matches!(
            ChunkSegment::new(&header).unwrap_err().kind(),
            ErrorKind::InvalidData(_)
        ));
        header[i] ^= 1;
    }
    Ok(())
}

#[test]
fn checks_offsets_and_every_truncated_record() -> Result<()> {
    let segment = ChunkSegment::new(SEGMENT)?;
    for offset in 0..8 {
        assert!(matches!(
            segment.chunk(offset).unwrap_err().kind(),
            ErrorKind::InvalidData(_)
        ));
    }
    for offset in [SEGMENT.len() as u32, u32::MAX] {
        assert!(matches!(
            segment.chunk(offset).unwrap_err().kind(),
            ErrorKind::UnexpectedEof
        ));
    }
    let records = records();
    for (i, record) in records.iter().enumerate() {
        let end = records
            .get(i + 1)
            .map_or(SEGMENT.len(), |r| r.offset as usize);
        for cut in record.offset as usize..end {
            let truncated = ChunkSegment::new(&SEGMENT[..cut])?;
            assert!(
                matches!(
                    truncated.chunk(record.offset).unwrap_err().kind(),
                    ErrorKind::UnexpectedEof
                ),
                "offset {}, cut {cut}",
                record.offset
            );
        }
        ChunkSegment::new(&SEGMENT[..end])?.chunk(record.offset)?;
    }
    Ok(())
}

#[test]
fn length_is_bounded_to_five_bytes_without_wrapping() -> Result<()> {
    // Go accepts non-minimal lengths. Extend the first two-byte payload's
    // length to five bytes without changing the checksum.
    let mut bytes = SEGMENT[..8].to_vec();
    bytes.extend([0x82, 0x80, 0x80, 0x80, 0]);
    bytes.extend_from_slice(&SEGMENT[9..16]);
    assert_eq!(ChunkSegment::new(&bytes)?.chunk(8)?.num_samples(), 0);

    // The high bits in byte five must not wrap the length back to two.
    bytes[12] = 0x10;
    assert!(matches!(
        ChunkSegment::new(&bytes)?.chunk(8).unwrap_err().kind(),
        ErrorKind::UnexpectedEof
    ));
    bytes[12] = 0x80;
    bytes.insert(13, 0);
    assert!(matches!(
        ChunkSegment::new(&bytes)?.chunk(8).unwrap_err().kind(),
        ErrorKind::InvalidData(_)
    ));
    Ok(())
}

#[test]
fn checksum_covers_encoding_and_payload_before_dispatch() -> Result<()> {
    // Flip each byte of the second record except its length, including
    // the stored CRC. Other records must remain independently readable.
    let records = records();
    let offset = records[1].offset;
    let next = records[2].offset;
    let crc_start = next as usize - 4;
    let mut bytes = SEGMENT.to_vec();
    for i in (offset as usize + 1)..next as usize {
        bytes[i] ^= 1;
        let want_expected = u32::from_be_bytes(bytes[crc_start..next as usize].try_into().unwrap());
        let want_actual = crc32c::crc32c(&bytes[offset as usize + 1..crc_start]);
        let segment = ChunkSegment::new(&bytes)?;
        assert!(
            matches!(
                segment.chunk(offset).unwrap_err().kind(),
                ErrorKind::ChecksumMismatch { expected, actual }
                    if *expected == want_expected && *actual == want_actual && expected != actual
            ),
            "byte {i}"
        );
        segment.chunk(records[0].offset)?;
        segment.chunk(next)?;
        bytes[i] ^= 1;
    }
    Ok(())
}

fn framed(tag: u8, payload: &[u8]) -> Vec<u8> {
    assert!(payload.len() < 128);
    let mut bytes = SEGMENT[..8].to_vec();
    bytes.extend([payload.len() as u8, tag]);
    bytes.extend_from_slice(payload);
    bytes.extend(crc32c::crc32c(&bytes[9..]).to_be_bytes());
    bytes
}

#[test]
fn valid_checksum_still_requires_a_known_encoding_and_payload_header() -> Result<()> {
    let unknown = framed(255, &[0, 0]);
    assert!(matches!(
        ChunkSegment::new(&unknown)?.chunk(8).unwrap_err().kind(),
        ErrorKind::UnsupportedEncoding(255)
    ));
    for payload in [&[][..], &[0]] {
        let short = framed(1, payload);
        assert!(matches!(
            ChunkSegment::new(&short)?.chunk(8).unwrap_err().kind(),
            ErrorKind::UnexpectedEof
        ));
    }
    // Declared sample count is valid. Only decoding discovers the missing body.
    let missing_body = framed(1, &[0, 1]);
    let chunk = ChunkSegment::new(&missing_body)?.chunk(8)?;
    assert_eq!(chunk.num_samples(), 1);
    let mut samples = chunk.samples()?;
    assert!(matches!(
        samples.next().unwrap().unwrap_err().kind(),
        ErrorKind::UnexpectedEof
    ));
    assert!(samples.next().is_none());
    Ok(())
}
