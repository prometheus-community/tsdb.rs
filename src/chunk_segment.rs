use crate::{ChunkEncoding, EncodedChunk, ErrorKind, Result};

const HEADER_LEN: usize = 8;
const MAGIC: [u8; 4] = 0x85bd_40dd_u32.to_be_bytes();

/// A borrowed v1 segment from an immutable Prometheus block's `chunks/` directory.
///
/// A block index chunk reference packs the zero-based segment number into its
/// high 32 bits and the byte offset into its low 32 bits. The caller selects
/// the segment and passes the offset to [`Self::chunk`]. This format differs
/// from the one used by the head's `chunks_head/` files.
///
/// ```
/// use prometheus_tsdb::ChunkSegment;
///
/// # let bytes = include_bytes!("../testdata/chunk-segment/000001");
/// let segment = ChunkSegment::new(bytes)?;
/// // In this example the block index gives offset 16.
/// let chunk = segment.chunk(16)?;
/// assert_eq!(chunk.num_samples(), 5);
/// for sample in chunk.samples()? {
///     println!("{:?}", sample?);
/// }
/// # Ok::<(), prometheus_tsdb::Error>(())
/// ```
#[derive(Clone, Copy, Debug)]
pub struct ChunkSegment<'a> {
    bytes: &'a [u8],
}

impl<'a> ChunkSegment<'a> {
    /// Check the segment header. Individual records are checked on access.
    pub fn new(bytes: &'a [u8]) -> Result<Self> {
        let header = bytes
            .first_chunk::<HEADER_LEN>()
            .ok_or(ErrorKind::UnexpectedEof)?;
        if header[..4] != MAGIC {
            return Err(ErrorKind::InvalidData("chunk segment magic").into());
        }
        // Go leaves the last three bytes reserved and ignores their values.
        if header[4] != 1 {
            return Err(ErrorKind::UnsupportedVersion {
                format: "chunk segment",
                version: i64::from(header[4]),
            }
            .into());
        }
        Ok(Self { bytes })
    }

    /// Borrow the encoded chunk at a record's byte offset from the segment start.
    ///
    /// The offset must point to a length field after the segment header. This
    /// checks only the addressed record, without scanning earlier records to
    /// establish a boundary. The CRC32C covers the encoding byte and payload.
    /// The sample header is checked here, and sample bodies are decoded lazily
    /// by [`EncodedChunk::samples`].
    pub fn chunk(&self, offset: u32) -> Result<EncodedChunk<'a>> {
        let offset = offset as usize;
        if offset < HEADER_LEN {
            return Err(ErrorKind::InvalidData("chunk offset inside segment header").into());
        }
        let record = self.bytes.get(offset..).ok_or(ErrorKind::UnexpectedEof)?;
        let (length, rest) = read_length(record)?;
        // The length excludes the encoding byte. Keep it with the payload
        // until after checksum verification, as in Go's ChunkOrIterable.
        let tagged_len = usize::try_from(length + 1).map_err(|_| ErrorKind::UnexpectedEof)?;
        let (tagged, tail) = rest
            .split_at_checked(tagged_len)
            .ok_or(ErrorKind::UnexpectedEof)?;
        let checksum = tail.first_chunk::<4>().ok_or(ErrorKind::UnexpectedEof)?;
        let expected = u32::from_be_bytes(*checksum);
        let actual = crc32c::crc32c(tagged);
        if actual != expected {
            return Err(ErrorKind::ChecksumMismatch { expected, actual }.into());
        }
        EncodedChunk::new(ChunkEncoding::try_from(tagged[0])?, &tagged[1..])
    }
}

// Go reads a uvarint from at most binary.MaxVarintLen32 bytes. Keep all
// 35 possible bits until the length has been checked on 32-bit platforms.
fn read_length(mut bytes: &[u8]) -> Result<(u64, &[u8])> {
    let mut length = 0;
    for i in 0..5 {
        let (&byte, rest) = bytes.split_first().ok_or(ErrorKind::UnexpectedEof)?;
        length |= u64::from(byte & 0x7f) << (7 * i);
        if byte < 0x80 {
            return Ok((length, rest));
        }
        bytes = rest;
    }
    Err(ErrorKind::InvalidData("chunk length exceeds five bytes").into())
}
