use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    ops::Bound,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
};

use grom_store::{Options, Record, Snapshot, Store};
use tokio::sync::Mutex as AsyncMutex;

use crate::{Error, Result};

/// A transactional key-value store over a [`grom_store::Store`] directory. Clones share the same
/// store.
///
/// Commits are applied in memory, and reach the disk with the next [`flush`](Self::flush) or
/// [`compact`](Self::compact). Both write whole commits or nothing, so a crash loses the commits
/// since the last one but never part of a commit.
///
/// The async methods have to be called from within a tokio runtime, which they use for file IO.
#[derive(Clone)]
pub struct Kv {
    shared: Arc<Shared>,
}

type Bytes = Vec<u8>;

struct Shared {
    /// Held while the contents change: briefly by a commit, for the whole run by a flush or a
    /// compaction. Always locked before `state`.
    store: AsyncMutex<Store<Bytes>>,
    /// Never held during IO, so transactions can begin and read while the store is flushing.
    state: Mutex<State>,
}

struct State {
    /// The contents of the store as of `version`.
    snapshot: Snapshot<Bytes>,
    /// The number of commits so far.
    version: u64,
    /// The keys written by each commit that an open transaction did not see, by version.
    commits: BTreeMap<u64, Vec<Bytes>>,
    /// How many open transactions began at each version.
    open: BTreeMap<u64, usize>,
}

impl Kv {
    /// Opens the store in `dir`, creating it if needed.
    pub async fn open(dir: impl Into<PathBuf>) -> Result<Self> {
        Self::open_with(dir, Options::default()).await
    }

    pub async fn open_with(dir: impl Into<PathBuf>, options: Options) -> Result<Self> {
        let store = Store::open_with(dir, options).await?;
        let state = State {
            snapshot: store.snapshot(),
            version: 0,
            commits: BTreeMap::new(),
            open: BTreeMap::new(),
        };
        Ok(Self {
            shared: Arc::new(Shared {
                store: AsyncMutex::new(store),
                state: Mutex::new(state),
            }),
        })
    }

    /// Starts a transaction that reads from a snapshot taken now. Needs no IO and never waits
    /// for a flush or a compaction.
    pub fn begin(&self) -> Txn {
        let mut state = self.shared.state();
        let version = state.version;
        *state.open.entry(version).or_default() += 1;
        Txn {
            snapshot: state.snapshot.clone(),
            reads: Mutex::default(),
            writes: BTreeMap::new(),
            registration: Registration {
                shared: Arc::clone(&self.shared),
                version,
            },
        }
    }

    /// Writes everything committed so far to new shard files. Once this returns, it survives a
    /// crash. Commits wait until it is done; reads do not.
    ///
    /// Dropping the future, for example in a timeout, stops the waiting but not the flush, which
    /// keeps the directory locked until it is done.
    pub async fn flush(&self) -> Result<()> {
        let shared = Arc::clone(&self.shared);
        run_to_completion(async move {
            let mut store = shared.store.lock().await;
            let result = store.flush().await;
            shared.state().snapshot = store.snapshot();
            result
        })
        .await
    }

    /// Like [`flush`](Self::flush), but also merges all shards and reclaims the space of
    /// overwritten and deleted values.
    pub async fn compact(&self) -> Result<()> {
        let shared = Arc::clone(&self.shared);
        run_to_completion(async move {
            let mut store = shared.store.lock().await;
            let result = store.compact().await;
            shared.state().snapshot = store.snapshot();
            result
        })
        .await
    }
}

/// Runs `task` separately from the caller, because abandoning a [`Store`] halfway through writing
/// files could leave an operation behind that interferes with the next attempt.
async fn run_to_completion(
    task: impl Future<Output = grom_store::Result<()>> + Send + 'static,
) -> Result<()> {
    Ok(tokio::spawn(task).await.map_err(io::Error::from)??)
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("a commit panicked halfway")
    }
}

/// A transaction on a [`Kv`]. Dropping it without calling [`commit`](Self::commit) discards its
/// writes.
pub struct Txn {
    snapshot: Snapshot<Bytes>,
    /// What the outcome of this transaction depends on.
    reads: Mutex<Reads>,
    /// `None` marks a deleted key.
    writes: BTreeMap<Bytes, Option<Bytes>>,
    registration: Registration,
}

#[derive(Default)]
struct Reads {
    keys: BTreeSet<Bytes>,
    ranges: Vec<(Bytes, Bytes)>,
}

impl Txn {
    /// Reads a key, seeing this transaction's own writes first.
    pub async fn get(&self, k: &[u8]) -> Result<Option<Vec<u8>>> {
        if !self.writes.contains_key(k) {
            self.reads().keys.insert(k.to_vec());
        }
        self.read(k).await
    }

    /// Reads every pair with `from <= key < to`, in key order, including this transaction's own
    /// writes.
    pub fn scan(&self, from: &[u8], to: &[u8]) -> Scan<'_> {
        let mut keys = BTreeSet::new();
        if from < to {
            self.reads().ranges.push((from.to_vec(), to.to_vec()));
            let in_snapshot = self.snapshot.keys_between(from, to);
            keys.extend(in_snapshot.map(<[u8]>::to_vec));
            let range = (Bound::Included(from), Bound::Excluded(to));
            for (key, written) in self.writes.range::<[u8], _>(range) {
                match written {
                    Some(_) => keys.insert(key.clone()),
                    None => keys.remove(key),
                };
            }
        }
        Scan { txn: self, keys }
    }

    pub fn put(&mut self, k: &[u8], v: &[u8]) {
        self.writes.insert(k.to_vec(), Some(v.to_vec()));
    }

    pub fn delete(&mut self, k: &[u8]) {
        self.writes.insert(k.to_vec(), None);
    }

    /// Applies all writes, or none of them and returns [`Error::Conflict`] if another commit
    /// since `begin` changed anything this transaction read, scanned or wrote.
    ///
    /// A transaction without writes always commits, since its snapshot was consistent. Dropping
    /// the future before it is done discards the transaction.
    pub async fn commit(self) -> Result<()> {
        if self.writes.is_empty() {
            return Ok(());
        }
        // The only step that can fail, so it comes before anything is changed.
        let mut changes = Vec::with_capacity(self.writes.len());
        for (key, value) in &self.writes {
            let record = value.as_ref().map(Record::from_value).transpose()?;
            changes.push((key.clone(), record));
        }

        let shared = &self.registration.shared;
        let mut store = shared.store.lock().await;
        // Nothing below waits, so a cancelled commit has either fully happened or not at all.
        let mut state = shared.state();
        let reads = self.reads();
        let mut unseen = state.commits.range(self.registration.version + 1..);
        if unseen.any(|(_, keys)| keys.iter().any(|key| self.depends_on(&reads, key))) {
            return Err(Error::Conflict);
        }

        store.apply(changes);
        state.snapshot = store.snapshot();
        state.version += 1;
        let version = state.version;
        let keys = self.writes.keys().cloned().collect();
        state.commits.insert(version, keys);
        Ok(())
    }

    /// The value of `key` as this transaction sees it, without recording that it was read.
    async fn read(&self, key: &[u8]) -> Result<Option<Bytes>> {
        if let Some(written) = self.writes.get(key) {
            return Ok(written.clone());
        }
        let record = self.snapshot.get(key).await?;
        Ok(record.map(|record| record.as_slice().to_vec()))
    }

    fn reads(&self) -> MutexGuard<'_, Reads> {
        self.reads.lock().expect("nothing panics while holding it")
    }

    fn depends_on(&self, reads: &Reads, key: &Bytes) -> bool {
        self.writes.contains_key(key)
            || reads.keys.contains(key)
            || reads
                .ranges
                .iter()
                .any(|(from, to)| (from..to).contains(&key))
    }
}

/// The pairs in a key range. Made by [`Txn::scan`].
///
/// Only the keys are collected up front; each value is read when its turn comes.
pub struct Scan<'a> {
    txn: &'a Txn,
    /// The keys still to be returned.
    keys: BTreeSet<Bytes>,
}

impl Scan<'_> {
    /// The next pair in key order, or `None` at the end. Dropping the future before it is done
    /// does not skip a pair.
    pub async fn next(&mut self) -> Result<Option<(Vec<u8>, Vec<u8>)>> {
        while let Some(key) = self.keys.first() {
            let value = self.txn.read(key).await;
            // Only now, so that the key is still there if the read was cancelled.
            let key = self.keys.pop_first();
            if let Some(pair) = key.zip(value?) {
                return Ok(Some(pair));
            }
        }
        Ok(None)
    }
}

/// Counts a transaction as open until it is dropped, so that the commits it has to be checked
/// against are kept for as long as it needs them, and no longer.
struct Registration {
    shared: Arc<Shared>,
    version: u64,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut state = self.shared.state();
        if let Some(count) = state.open.get_mut(&self.version) {
            *count -= 1;
            if *count == 0 {
                state.open.remove(&self.version);
            }
        }
        let oldest = state.open.keys().next().copied().unwrap_or(state.version);
        state.commits = state.commits.split_off(&(oldest + 1));
    }
}
