use std::{
    collections::HashSet,
    fs::TryLockError,
    path::{Path, PathBuf},
    sync::Arc,
};

use tokio::{
    fs::{self, File, OpenOptions},
    io::AsyncWriteExt,
};

use crate::{
    Error, Record, Result, Shard, Snapshot, Value,
    format::{self, MANIFEST_MAGIC, Manifest},
    shard::{self, Entry, Source},
    snapshot::{Memory, memory_entry},
};

const MANIFEST: &str = "MANIFEST";
const MANIFEST_TMP: &str = "MANIFEST.tmp";
const LOCK: &str = "LOCK";
const SHARD_EXT: &str = "grom";

#[derive(Clone, Debug)]
pub struct Options {
    /// Start a new shard once the current one holds this many bytes of values. A single value
    /// larger than this gets a shard of its own.
    pub shard_bytes: u64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            shard_bytes: 64 * 1024 * 1024,
        }
    }
}

/// Sizes of the serialized values in a store, without headers or padding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Keys changed in memory and not yet on disk, including removals.
    pub memory_entries: usize,
    pub memory_bytes: u64,
    pub shards: usize,
    pub disk_bytes: u64,
    /// The part of `disk_bytes` that `get` can still return.
    pub live_bytes: u64,
}

impl Stats {
    /// Bytes on disk that were overwritten or removed, and that a compaction would reclaim.
    pub fn dead_bytes(&self) -> u64 {
        self.disk_bytes - self.live_bytes
    }
}

/// A key-value store over a directory of shards. See the [crate docs](crate) for the layout.
///
/// Changes live only in memory until [`flush`](Self::flush) or [`compact`](Self::compact)
/// returns; dropping the store loses anything after that. The value type is not recorded on
/// disk, so always open a store with the `V` it was written with.
pub struct Store<V: Value> {
    dir: PathBuf,
    options: Options,
    contents: Snapshot<V>,
    memory_bytes: u64,
    next_id: u64,
    /// Keeps other stores out of `dir`; the OS releases it when the file is closed.
    _lock: std::fs::File,
}

impl<V: Value> Store<V> {
    /// Opens the store in `dir`, creating it if needed.
    pub async fn open(dir: impl Into<PathBuf>) -> Result<Self> {
        Self::open_with(dir, Options::default()).await
    }

    pub async fn open_with(dir: impl Into<PathBuf>, options: Options) -> Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir).await?;
        let lock = lock(&dir).await?;

        let on_disk = shard_files(&dir).await?;
        let manifest = match read_manifest(&dir).await? {
            Some(manifest) => manifest,
            // A new store gets its manifest before its first shard, so shards without one
            // mean the manifest was lost. Carrying on would delete them as leftovers below.
            None if !on_disk.is_empty() => {
                return Err(Error::corrupt(&dir, "has shards but no manifest"));
            }
            None => {
                let manifest = Manifest {
                    next_id: 0,
                    shards: Vec::new(),
                };
                commit(&dir, &manifest).await?;
                manifest
            }
        };

        let mut shards = Vec::with_capacity(manifest.shards.len());
        for &id in &manifest.shards {
            shards.push(Arc::new(Shard::open(shard_path(&dir, id)).await?));
        }

        // Anything the manifest does not list was left by an interrupted flush or compaction.
        let live: HashSet<u64> = manifest.shards.iter().copied().collect();
        for id in on_disk.into_iter().filter(|id| !live.contains(id)) {
            fs::remove_file(shard_path(&dir, id)).await?;
        }

        Ok(Self {
            dir,
            options,
            contents: Snapshot {
                memory: Memory::new_sync(),
                shards: shards.into(),
            },
            memory_bytes: 0,
            next_id: manifest.next_id,
            _lock: lock,
        })
    }

    /// Serializes `value` into memory, replacing any earlier value for `key`.
    pub fn put(&mut self, key: impl Into<Vec<u8>>, value: &V) -> Result<()> {
        let record = Record::from_value(value)?;
        self.apply([(key.into(), Some(record))]);
        Ok(())
    }

    pub fn remove(&mut self, key: impl Into<Vec<u8>>) {
        self.apply([(key.into(), None)]);
    }

    /// Makes a batch of changes in memory, where `None` removes the key. The records are
    /// already serialized, so unlike a series of `put`s this cannot fail halfway.
    pub fn apply(&mut self, changes: impl IntoIterator<Item = (Vec<u8>, Option<Record<V>>)>) {
        let memory = &mut self.contents.memory;
        for (key, record) in changes {
            if let Some(Some(old)) = memory.get(&key) {
                self.memory_bytes -= old.as_bytes().len() as u64;
            }
            if let Some(new) = &record {
                self.memory_bytes += new.as_bytes().len() as u64;
            }
            let on_disk = || {
                let mut shards = self.contents.shards.iter();
                shards.any(|shard| shard.slot(&key).is_some())
            };
            if record.is_some() || on_disk() {
                memory.insert_mut(key, record);
            } else {
                memory.remove_mut(&key);
            }
        }
    }

    pub async fn get(&self, key: impl AsRef<[u8]>) -> Result<Option<Record<V>>> {
        self.contents.get(key).await
    }

    /// Every key that currently has a value, in sorted order. Reads only indexes.
    pub fn keys(&self) -> impl Iterator<Item = &[u8]> {
        self.contents.keys()
    }

    /// The store as it is now, which later changes to the store do not affect.
    pub fn snapshot(&self) -> Snapshot<V> {
        self.contents.clone()
    }

    /// The shards on disk, oldest first. Use [`Shard::index`] to see what is in each.
    pub fn shards(&self) -> &[Arc<Shard>] {
        &self.contents.shards
    }

    /// Serialized size of the values waiting in memory; useful for deciding when to flush.
    pub fn memory_bytes(&self) -> u64 {
        self.memory_bytes
    }

    /// Walks every index, so the cost grows with the number of keys.
    pub fn stats(&self) -> Stats {
        let live = self.contents.live();
        let live_on_disk = live
            .values()
            .filter(|source| matches!(source, Source::Disk(..)));
        Stats {
            memory_entries: self.contents.memory.size(),
            memory_bytes: self.memory_bytes,
            shards: self.shards().len(),
            disk_bytes: self.shards().iter().map(|shard| shard.value_bytes()).sum(),
            live_bytes: live_on_disk.map(Source::len).sum(),
        }
    }

    /// Writes everything in memory to new shards, leaving existing shards alone.
    ///
    /// On error nothing is lost: memory is kept, what was on disk stays readable, and the call
    /// can be retried. Let the future finish rather than cancelling it, for example in a
    /// `select!`.
    pub async fn flush(&mut self) -> Result<()> {
        if self.contents.memory.is_empty() {
            return Ok(());
        }
        let entries = self.contents.memory.iter().map(memory_entry);
        let new = write_shards(
            &self.dir,
            self.options.shard_bytes,
            &mut self.next_id,
            entries,
        )
        .await?;
        let shards = self.shards().iter().cloned().chain(new).collect();
        self.replace_shards(shards).await
    }

    /// Rewrites memory and all shards into new shards that hold only live values.
    ///
    /// Values are copied one at a time, so this needs disk space for a second copy of the live
    /// data but not the memory for it. Errors and cancellation behave as in
    /// [`flush`](Self::flush).
    pub async fn compact(&mut self) -> Result<()> {
        let live = self.contents.live();
        let entries = live.into_iter().map(|(key, source)| (key, Some(source)));
        let new = write_shards(
            &self.dir,
            self.options.shard_bytes,
            &mut self.next_id,
            entries,
        )
        .await?;

        let old = Arc::clone(&self.contents.shards);
        self.replace_shards(new.into()).await?;
        for shard in old.iter() {
            // The new shards are already committed, so this is not worth failing over: `open`
            // removes whatever is left.
            let _ = fs::remove_file(shard.path()).await;
        }
        Ok(())
    }

    /// Commits `shards`, which must include everything in memory, as the store's contents.
    async fn replace_shards(&mut self, shards: Arc<[Arc<Shard>]>) -> Result<()> {
        let manifest = Manifest {
            next_id: self.next_id,
            shards: shards.iter().filter_map(|s| shard_id(s.path())).collect(),
        };
        commit(&self.dir, &manifest).await?;
        self.contents = Snapshot {
            memory: Memory::new_sync(),
            shards,
        };
        self.memory_bytes = 0;
        Ok(())
    }
}

/// Writes `entries` to as many shards as `shard_bytes` calls for.
async fn write_shards<'a>(
    dir: &Path,
    shard_bytes: u64,
    next_id: &mut u64,
    entries: impl Iterator<Item = Entry<'a>>,
) -> Result<Vec<Arc<Shard>>> {
    let mut groups: Vec<Vec<Entry<'a>>> = Vec::new();
    let mut group_bytes = 0;
    for entry in entries {
        let len = entry.1.map_or(0, |source| source.len());
        match groups.last_mut() {
            Some(group) if group_bytes + len <= shard_bytes => {
                group.push(entry);
                group_bytes += len;
            }
            _ => {
                groups.push(vec![entry]);
                group_bytes = len;
            }
        }
    }

    let mut shards = Vec::with_capacity(groups.len());
    for group in groups {
        // Taken before writing, so a retry after an error never reuses a half-written file.
        let id = *next_id;
        *next_id += 1;
        shards.push(Arc::new(shard::write(shard_path(dir, id), &group).await?));
    }
    Ok(shards)
}

fn shard_path(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("{id:08}.{SHARD_EXT}"))
}

/// The inverse of `shard_path`; `None` for files that are not shards.
fn shard_id(path: &Path) -> Option<u64> {
    let id = path.file_stem()?.to_str()?.parse().ok()?;
    (path.file_name() == shard_path(Path::new(""), id).file_name()).then_some(id)
}

async fn shard_files(dir: &Path) -> Result<Vec<u64>> {
    let mut ids = Vec::new();
    let mut entries = fs::read_dir(dir).await?;
    while let Some(entry) = entries.next_entry().await? {
        ids.extend(shard_id(&entry.path()));
    }
    Ok(ids)
}

async fn lock(dir: &Path) -> Result<std::fs::File> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(LOCK))
        .await?
        .into_std()
        .await;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(Error::Locked(dir.to_owned())),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

async fn read_manifest(dir: &Path) -> Result<Option<Manifest>> {
    let path = dir.join(MANIFEST);
    let mut file = match File::open(&path).await {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let (manifest, _) = format::read_frame::<Manifest>(&mut file, &path, MANIFEST_MAGIC).await?;
    manifest.deserialize().map(Some)
}

/// Replaces the manifest atomically: after a crash, either the old or the new one is there.
async fn commit(dir: &Path, manifest: &Manifest) -> Result<()> {
    let tmp = dir.join(MANIFEST_TMP);
    let mut file = File::create(&tmp).await?;
    format::write_frame(&mut file, MANIFEST_MAGIC, manifest, 0).await?;
    file.flush().await?;
    file.sync_all().await?;
    drop(file);

    // The new shards' directory entries must be durable before a manifest that names them.
    sync_dir(dir).await?;
    fs::rename(&tmp, dir.join(MANIFEST)).await?;
    sync_dir(dir).await
}

#[cfg(unix)]
async fn sync_dir(dir: &Path) -> Result<()> {
    Ok(File::open(dir).await?.sync_all().await?)
}

/// Other platforms cannot open a directory as a file.
#[cfg(not(unix))]
async fn sync_dir(_dir: &Path) -> Result<()> {
    Ok(())
}
