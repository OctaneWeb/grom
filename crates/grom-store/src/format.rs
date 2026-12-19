//! The structs that make up the files, and the checksummed frame that carries them.

use std::{collections::BTreeMap, path::Path};

use rkyv::{Archive, Deserialize, Serialize, util::AlignedVec};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWrite, AsyncWriteExt},
};

use crate::{Error, Record, Result, Value};

pub(crate) const SHARD_MAGIC: [u8; 8] = *b"GROMSHRD";
pub(crate) const MANIFEST_MAGIC: [u8; 8] = *b"GROMMANI";
const VERSION: u32 = 1;

/// Values start on this boundary, the strictest alignment `AlignedVec` provides.
const ALIGN: u64 = 16;

pub(crate) const PREAMBLE_LEN: u64 = size_of::<ArchivedPreamble>() as u64;
const _: () = assert!(
    PREAMBLE_LEN == 32,
    "changing the preamble breaks every file"
);

/// The first bytes of every file.
#[derive(Archive, Serialize, Deserialize)]
struct Preamble {
    magic: [u8; 8],
    version: u32,
    /// CRC-32 of the header.
    crc: u32,
    header_len: u64,
    /// Length of the value region, including padding between values.
    data_len: u64,
}

/// A shard's index. `None` marks a key that was removed and may still exist in an older shard.
#[derive(Archive, Serialize, Deserialize)]
pub(crate) struct Header {
    pub entries: BTreeMap<Vec<u8>, Option<Slot>>,
}

/// Where a value lives inside its shard.
#[derive(Archive, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    /// Offset from the start of the shard's value region.
    pub offset: u64,
    pub len: u64,
    /// CRC-32 of the value's bytes.
    pub crc: u32,
}

impl ArchivedSlot {
    pub(crate) fn to_native(&self) -> Slot {
        Slot {
            offset: self.offset.to_native(),
            len: self.len.to_native(),
            crc: self.crc.to_native(),
        }
    }
}

/// The list of live shards. Replacing this file is what commits a flush or a compaction.
#[derive(Archive, Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub next_id: u64,
    /// Oldest first.
    pub shards: Vec<u64>,
}

pub(crate) fn align_up(n: u64) -> u64 {
    n.next_multiple_of(ALIGN)
}

/// Writes the preamble, `header`, and padding up to where the value region starts.
pub(crate) async fn write_frame<T: Value>(
    out: &mut (impl AsyncWrite + Unpin),
    magic: [u8; 8],
    header: &T,
    data_len: u64,
) -> Result<()> {
    let header = Record::from_value(header)?;
    let header = header.as_bytes();
    let header_len = header.len() as u64;
    let preamble = Record::from_value(&Preamble {
        magic,
        version: VERSION,
        crc: crc32fast::hash(header),
        header_len,
        data_len,
    })?;

    out.write_all(preamble.as_bytes()).await?;
    out.write_all(header).await?;
    write_padding(out, header_len).await
}

/// Pads a block of `len` bytes to the alignment boundary.
pub(crate) async fn write_padding(out: &mut (impl AsyncWrite + Unpin), len: u64) -> Result<()> {
    let padding = (align_up(len) - len) as usize;
    out.write_all(&[0; ALIGN as usize][..padding]).await?;
    Ok(())
}

/// Reads and checks what `write_frame` wrote. Returns the header and the value region's length;
/// the region itself starts at `PREAMBLE_LEN + align_up(header length)`.
pub(crate) async fn read_frame<T: Value>(
    file: &mut File,
    path: &Path,
    magic: [u8; 8],
) -> Result<(Record<T>, u64)> {
    let file_len = file.metadata().await?.len();
    if file_len < PREAMBLE_LEN {
        return Err(Error::corrupt(path, "too short to hold a preamble"));
    }
    let preamble = Record::<Preamble>::from_bytes(read_aligned(file, PREAMBLE_LEN).await?)?;
    if preamble.magic != magic {
        return Err(Error::corrupt(path, "wrong magic bytes"));
    }
    if preamble.version != VERSION {
        return Err(Error::corrupt(path, "unsupported format version"));
    }

    // Check the lengths against the real file before allocating anything based on them.
    let header_len = preamble.header_len.to_native();
    let data_len = preamble.data_len.to_native();
    let expected_len = header_len
        .checked_next_multiple_of(ALIGN)
        .and_then(|n| n.checked_add(PREAMBLE_LEN))
        .and_then(|n| n.checked_add(data_len));
    if expected_len != Some(file_len) {
        return Err(Error::corrupt(path, "length does not match the preamble"));
    }

    let header = read_aligned(file, header_len).await?;
    if crc32fast::hash(&header) != preamble.crc {
        return Err(Error::corrupt(path, "header checksum mismatch"));
    }
    Ok((Record::from_bytes(header)?, data_len))
}

/// Reads `len` bytes from the current position into a buffer rkyv can access in place.
pub(crate) async fn read_aligned(file: &mut File, len: u64) -> Result<AlignedVec> {
    let len = usize::try_from(len).map_err(std::io::Error::other)?;
    let mut bytes = AlignedVec::with_capacity(len);
    bytes.resize(len, 0);
    file.read_exact(&mut bytes).await?;
    Ok(bytes)
}
