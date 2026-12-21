//! Reads and writes grom's files.
//!
//! ```text
//! +-----------------------------------------+--------------------+-----------------------+
//! | magic, version, header checksum, length | header: rkyv       | payload               |
//! | 8 + 4 + 4 + 8 bytes, little-endian      | key -> its value's | the values, one after |
//! |                                         | place and checksum | the other             |
//! +-----------------------------------------+--------------------+-----------------------+
//! ```
//!
//! The functions work on anything that can be read or written, not just on files:
//!
//! ```
//! use std::io::{Cursor, Write};
//!
//! # fn main() -> std::io::Result<()> {
//! let mut file = Vec::new();
//! let ada = b"Ada Lovelace";
//! let entries = vec![(b"ada".to_vec(), Some(grom_format::measure(ada))), (b"bob".to_vec(), None)];
//! grom_format::write_header(&mut file, false, entries)?;
//! file.write_all(ada)?; // the payload: every value, in the same order
//!
//! let mut file = Cursor::new(file);
//! let header = grom_format::read_header(&mut file)?;
//! let (key, slot) = &header.entries[0];
//! assert_eq!(key, b"ada");
//! assert_eq!(*grom_format::read_value(&mut file, slot.unwrap())?, *ada);
//! # Ok(())
//! # }
//! ```
//!
//! A damaged file is reported as [`ErrorKind::InvalidData`].

use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};

use rkyv::{Archive, Deserialize, Serialize, rancor, util::AlignedVec};

const MAGIC: [u8; 8] = *b"GROMSHRD";
/// The version of the format that this crate reads and writes. It refuses others.
pub const VERSION: u32 = 2;
const PREAMBLE_LEN: u64 = 24;

#[derive(Archive, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Header {
    /// Whether the file has everything in it, so that older files no longer matter.
    pub complete: bool,
    /// The keys in the file, in the order of their values. `None` marks a key that was removed,
    /// and may still be in an older file.
    pub entries: Vec<(Vec<u8>, Option<Slot>)>,
}

/// Where a value is in its file.
#[derive(Archive, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    /// From the start of the file. In the file itself, from the start of the payload.
    pub offset: u64,
    pub len: u64,
    /// CRC-32 of the value.
    pub crc: u32,
}

/// The length and checksum of a value, which [`write_header`] needs before the value is written.
pub fn measure(value: &[u8]) -> (u64, u32) {
    (value.len() as u64, crc32fast::hash(value))
}

/// Writes everything that comes before the payload. The caller then has to write the values
/// themselves, in the same order and with nothing in between.
pub fn write_header(
    out: &mut impl Write,
    complete: bool,
    entries: impl IntoIterator<Item = (Vec<u8>, Option<(u64, u32)>)>,
) -> io::Result<()> {
    let mut offset = 0;
    let entries = entries.into_iter().map(|(key, value)| {
        let slot = value.map(|(len, crc)| {
            let slot = Slot { offset, len, crc };
            offset += len;
            slot
        });
        (key, slot)
    });
    let entries = entries.collect();
    let header = rkyv::to_bytes::<rancor::Error>(&Header { complete, entries });
    let header = header.map_err(io::Error::other)?;

    out.write_all(&MAGIC)?;
    out.write_all(&VERSION.to_le_bytes())?;
    out.write_all(&crc32fast::hash(&header).to_le_bytes())?;
    out.write_all(&(header.len() as u64).to_le_bytes())?;
    out.write_all(&header)
}

/// Reads and checks everything but the values.
pub fn read_header(file: &mut (impl Read + Seek)) -> io::Result<Header> {
    let file_len = file.seek(SeekFrom::End(0))?;
    file.rewind()?;
    if file_len < PREAMBLE_LEN {
        return Err(damaged("the file is too short"));
    }
    if read_array(file)? != MAGIC {
        return Err(damaged("this is not a grom file"));
    }
    let version = u32::from_le_bytes(read_array(file)?);
    if version != VERSION {
        return Err(damaged(format!("format version {version} is unsupported")));
    }
    let crc = u32::from_le_bytes(read_array(file)?);
    let header_len = u64::from_le_bytes(read_array(file)?);
    // Checked before allocating that much.
    if header_len > file_len - PREAMBLE_LEN {
        return Err(damaged("the header is incomplete"));
    }
    let header = read_checked(file, header_len, crc)?;
    let mut header = rkyv::from_bytes::<Header, rancor::Error>(&header).map_err(damaged)?;

    let mut end = PREAMBLE_LEN + header_len;
    for slot in header
        .entries
        .iter_mut()
        .filter_map(|(_, slot)| slot.as_mut())
    {
        slot.offset = end;
        end = end.saturating_add(slot.len);
    }
    if end != file_len {
        return Err(damaged("the payload has the wrong length"));
    }
    Ok(header)
}

/// Reads a value, where `slot` is from the header of the same file. The bytes are aligned, so
/// that rkyv can access them in place.
pub fn read_value(file: &mut (impl Read + Seek), slot: Slot) -> io::Result<AlignedVec> {
    // Unlike `seek`, this keeps what a `BufReader` has read ahead.
    let position = file.stream_position()?;
    file.seek_relative(slot.offset as i64 - position as i64)?;
    read_checked(file, slot.len, slot.crc)
}

fn read_checked(file: &mut impl Read, len: u64, crc: u32) -> io::Result<AlignedVec> {
    let len = usize::try_from(len).map_err(io::Error::other)?;
    let mut bytes = AlignedVec::with_capacity(len);
    bytes.resize(len, 0);
    file.read_exact(&mut bytes)?;
    if crc32fast::hash(&bytes) != crc {
        return Err(damaged("a checksum does not match"));
    }
    Ok(bytes)
}

fn read_array<const N: usize>(file: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn damaged(reason: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, reason)
}
