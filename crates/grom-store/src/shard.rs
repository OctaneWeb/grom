use std::{
    collections::BTreeMap,
    fmt,
    io::SeekFrom,
    ops::Bound,
    path::{Path, PathBuf},
};

use rkyv::util::AlignedVec;
use tokio::{
    fs::File,
    io::{AsyncSeekExt, AsyncWriteExt, BufWriter},
    sync::Mutex,
};

use crate::{
    Error, Record, Result, Slot, Value,
    format::{self, Header, PREAMBLE_LEN, SHARD_MAGIC, align_up},
};

pub(crate) type KeyRange<'a> = (Bound<&'a [u8]>, Bound<&'a [u8]>);

/// One immutable shard file. Its index is kept in memory; values are read on demand.
pub struct Shard {
    path: PathBuf,
    header: Record<Header>,
    data_start: u64,
    data_len: u64,
    /// Locked because a read is a seek followed by a read on one shared cursor.
    file: Mutex<File>,
}

impl Shard {
    /// Opens a shard file and loads its index. Works on a single file, without its store.
    pub async fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let mut file = File::open(&path).await?;
        let (header, data_len) =
            format::read_frame::<Header>(&mut file, &path, SHARD_MAGIC).await?;
        Ok(Self {
            data_start: PREAMBLE_LEN + align_up(header.as_bytes().len() as u64),
            data_len,
            header,
            file: Mutex::new(file),
            path,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Every key in this shard in sorted order, with the slot its value is in. A `None` slot
    /// means the key was removed.
    pub fn index(&self) -> impl Iterator<Item = (&[u8], Option<Slot>)> {
        self.index_range((Bound::Unbounded, Bound::Unbounded))
    }

    /// The part of [`index`](Self::index) whose keys are within `range`.
    pub(crate) fn index_range(
        &self,
        range: KeyRange<'_>,
    ) -> impl Iterator<Item = (&[u8], Option<Slot>)> {
        self.header
            .entries
            .range::<[u8], _>(range)
            .map(|(key, slot)| (key.as_slice(), slot.as_ref().map(|slot| slot.to_native())))
    }

    /// Looks `key` up in the index. The outer `Option` is whether this shard mentions the key
    /// at all, the inner one is `None` if it was removed.
    pub fn slot(&self, key: &[u8]) -> Option<Option<Slot>> {
        let slot = self.header.entries.get(key)?;
        Some(slot.as_ref().map(|slot| slot.to_native()))
    }

    /// Total size of the serialized values in this shard, without padding.
    pub fn value_bytes(&self) -> u64 {
        self.index()
            .filter_map(|(_, slot)| slot)
            .map(|s| s.len)
            .sum()
    }

    /// Reads the value in `slot`, which must come from this shard's index.
    pub async fn read<V: Value>(&self, slot: Slot) -> Result<Record<V>> {
        Record::from_bytes(self.read_bytes(slot).await?)
    }

    async fn read_bytes(&self, slot: Slot) -> Result<AlignedVec> {
        let end = slot.offset.checked_add(slot.len);
        if end.is_none_or(|end| end > self.data_len) {
            return Err(Error::corrupt(
                &self.path,
                "slot is outside the value region",
            ));
        }
        let bytes = {
            let mut file = self.file.lock().await;
            file.seek(SeekFrom::Start(self.data_start + slot.offset))
                .await?;
            format::read_aligned(&mut file, slot.len).await?
        };
        if crc32fast::hash(&bytes) != slot.crc {
            return Err(Error::corrupt(&self.path, "value checksum mismatch"));
        }
        Ok(bytes)
    }
}

impl fmt::Debug for Shard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shard")
            .field("path", &self.path)
            .field("entries", &self.header.entries.len())
            .field("data_len", &self.data_len)
            .finish()
    }
}

/// Each buffer handed to a tokio file is a trip to its blocking thread pool, so make them large.
const WRITE_BUFFER: usize = 256 * 1024;

/// Where the bytes of a value about to be written come from.
#[derive(Clone, Copy)]
pub(crate) enum Source<'a> {
    Memory(&'a [u8]),
    Disk(&'a Shard, Slot),
}

impl Source<'_> {
    pub fn len(&self) -> u64 {
        match self {
            Self::Memory(bytes) => bytes.len() as u64,
            Self::Disk(_, slot) => slot.len,
        }
    }

    fn crc(&self) -> u32 {
        match self {
            Self::Memory(bytes) => crc32fast::hash(bytes),
            Self::Disk(_, slot) => slot.crc,
        }
    }
}

/// A key and where its value comes from, or `None` if the key was removed.
pub(crate) type Entry<'a> = (&'a [u8], Option<Source<'a>>);

/// Writes `entries` as a new shard and syncs it to disk.
///
/// All lengths are known up front, so the header can be written first and the values streamed
/// after it one at a time, even when they come from other shards.
pub(crate) async fn write(path: PathBuf, entries: &[Entry<'_>]) -> Result<Shard> {
    let mut data_len = 0;
    let mut index = BTreeMap::new();
    for (key, source) in entries {
        let slot = source.map(|source| {
            let slot = Slot {
                offset: data_len,
                len: source.len(),
                crc: source.crc(),
            };
            data_len += align_up(slot.len);
            slot
        });
        index.insert(key.to_vec(), slot);
    }

    let mut out = BufWriter::with_capacity(WRITE_BUFFER, File::create(&path).await?);
    format::write_frame(&mut out, SHARD_MAGIC, &Header { entries: index }, data_len).await?;
    for source in entries.iter().filter_map(|(_, source)| *source) {
        match source {
            Source::Memory(bytes) => out.write_all(bytes).await?,
            Source::Disk(shard, slot) => out.write_all(&shard.read_bytes(slot).await?).await?,
        }
        format::write_padding(&mut out, source.len()).await?;
    }
    // tokio reports a failed write on the next operation, so flush before trusting the sync.
    out.flush().await?;
    out.get_ref().sync_all().await?;

    Shard::open(path).await
}
