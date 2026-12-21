//! The database as keys and values: transactions in memory, and saving them to files.

use std::{
    any::TypeId,
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::{self, File, TryLockError},
    mem,
    ops::Bound,
    panic,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
};

use rkyv::util::AlignedVec;

use crate::{
    Error, Result,
    files::{self, Map, Stored, at},
};

/// A database, or a transaction on it.
///
/// [`begin`](Self::begin) gives another `Db`, which keeps seeing the database as it was then,
/// and whose changes nobody else sees until [`commit`](Self::commit). Without it, every call is
/// a transaction of its own.
pub struct Db {
    pub(crate) shared: Arc<Shared>,
    txn: Option<Txn>,
}

/// What all `Db`s of one database have in common.
pub(crate) struct Shared {
    dir: PathBuf,
    /// Never locked during IO, so a flush or compaction does not hold up transactions.
    state: Mutex<State>,
    /// The number of the next file. Locked while writing it, so that there is one at a time.
    next_file: Mutex<u64>,
    /// Keeps others out of `dir`. The OS releases it when the file is closed. `None` if the
    /// database is read-only.
    _lock: Option<File>,
}

pub(crate) struct State {
    map: Map,
    /// The keys that changed since the last flush.
    unsaved: BTreeSet<Vec<u8>>,
    /// The number of commits so far. Shared with the transactions that began since the last one.
    version: Arc<u64>,
    /// The version each recent commit replaced and the keys it wrote, for as long as there are
    /// transactions that did not see it.
    commits: VecDeque<(Arc<u64>, BTreeSet<Vec<u8>>)>,
    /// The registered structs, by name.
    pub tables: BTreeMap<&'static str, TypeId>,
    pub next_row_id: u64,
    /// The files that make up the database, oldest first.
    files: Vec<PathBuf>,
}

/// A range of keys that may be open-ended.
pub(crate) type KeyRange = (Bound<Vec<u8>>, Bound<Vec<u8>>);

pub(crate) struct Txn {
    /// The database as it was at the start, with this transaction's changes applied.
    map: Map,
    /// The keys that were changed.
    writes: BTreeSet<Vec<u8>>,
    /// The key ranges that the outcome of this transaction depends on.
    reads: Mutex<Vec<KeyRange>>,
    version: Arc<u64>,
}

impl Db {
    /// Opens the database in `dir`, creating it if needed.
    pub async fn open(dir: impl Into<PathBuf>) -> Result<Self> {
        Self::open_in(dir.into(), false).await
    }

    /// Opens what was last flushed to the database in `dir`, also while another process has it
    /// open. Changes stay in memory: [`flush`](Self::flush) and [`compact`](Self::compact) fail.
    /// Leaves the directory as it is.
    pub async fn open_read_only(dir: impl Into<PathBuf>) -> Result<Self> {
        Self::open_in(dir.into(), true).await
    }

    async fn open_in(dir: PathBuf, read_only: bool) -> Result<Self> {
        blocking(move || {
            let mut lock = None;
            if !read_only {
                fs::create_dir_all(&dir).map_err(at(&dir))?;
                let file = File::create(dir.join("LOCK")).map_err(at(&dir))?;
                match file.try_lock() {
                    Ok(()) => lock = Some(file),
                    Err(TryLockError::WouldBlock) => return Err(Error::Locked(dir)),
                    Err(TryLockError::Error(error)) => return Err(at(&dir)(error)),
                }
            }
            let (map, files, next_file) = files::load(&dir, !read_only)?;
            let state = State {
                map,
                unsaved: BTreeSet::new(),
                version: Arc::new(0),
                commits: VecDeque::new(),
                tables: BTreeMap::new(),
                next_row_id: 0,
                files,
            };
            let shared = Arc::new(Shared {
                dir,
                state: Mutex::new(state),
                next_file: Mutex::new(next_file),
                _lock: lock,
            });
            Ok(Self { shared, txn: None })
        })
        .await
    }

    /// Starts a transaction on the latest state of the database. Dropping it instead of calling
    /// [`commit`](Self::commit) discards its changes.
    pub fn begin(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
            txn: Some(self.shared.begin()),
        }
    }

    /// Applies all changes of this transaction, or none of them and returns [`Error::Conflict`]
    /// if another commit since [`begin`](Self::begin) changed anything that this one read or
    /// wrote. A transaction without changes always commits, since what it read was consistent.
    ///
    /// The changes are then in memory, and reach the disk with the next [`flush`](Self::flush)
    /// or [`compact`](Self::compact).
    pub fn commit(self) -> Result<()> {
        match self.txn {
            Some(txn) => self.shared.commit(txn),
            None => Ok(()),
        }
    }

    /// Writes everything committed since the last flush to a new file. Once this returns, it
    /// survives a crash, which otherwise loses those commits, but never part of one.
    ///
    /// Dropping the future, for example in a timeout, stops the waiting but not the flush, which
    /// keeps the database open until it is done.
    pub async fn flush(&self) -> Result<()> {
        let shared = Arc::clone(&self.shared);
        blocking(move || shared.save(false)).await
    }

    /// Like [`flush`](Self::flush), but writes a single new file with everything in it, and
    /// deletes the others. That frees the space of values that were replaced or deleted.
    pub async fn compact(&self) -> Result<()> {
        let shared = Arc::clone(&self.shared);
        blocking(move || shared.save(true)).await
    }

    /// The files that make up the database, oldest first.
    pub fn files(&self) -> Vec<PathBuf> {
        self.shared.state().files.clone()
    }

    /// Reads the value of a plain key. Keys that start with `grom/` belong to tables.
    pub async fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        // The shortest key that comes after it.
        let next = [key, &[0]].concat();
        let found = self.scan(key, &next).await?;
        Ok(found.into_iter().next().map(|(_, value)| value))
    }

    /// Reads every pair of a key and its value with `from <= key < to`, in key order.
    pub async fn scan(&self, from: &[u8], to: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        let range = (Bound::Included(from.to_vec()), Bound::Excluded(to.to_vec()));
        let found: Vec<_> = self.read(|txn| {
            let found = txn.range(range).into_iter();
            found.map(|(k, v)| (k.clone(), v.clone())).collect()
        });
        blocking(move || {
            let found = found.into_iter();
            found
                .map(|(key, value)| Ok((key, files::read(&value)?.to_vec())))
                .collect()
        })
        .await
    }

    /// Sets the value of a plain key.
    pub fn put(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        let mut bytes = AlignedVec::with_capacity(value.len());
        bytes.extend_from_slice(value);
        self.write(|txn| {
            txn.set(key.to_vec(), Some(bytes));
            Ok(())
        })
    }

    /// Deletes a plain key.
    pub fn delete(&mut self, key: &[u8]) -> Result<()> {
        self.write(|txn| {
            txn.set(key.to_vec(), None);
            Ok(())
        })
    }

    /// Calls `f` with this transaction, or with a new one if there is none.
    pub(crate) fn read<R>(&self, f: impl FnOnce(&Txn) -> R) -> R {
        match &self.txn {
            Some(txn) => f(txn),
            None => f(&self.shared.begin()),
        }
    }

    /// Like [`read`](Self::read), but commits the transaction if it is a new one.
    pub(crate) fn write(&mut self, f: impl FnOnce(&mut Txn) -> Result<()>) -> Result<()> {
        match &mut self.txn {
            Some(txn) => f(txn),
            None => {
                let mut txn = self.shared.begin();
                f(&mut txn)?;
                self.shared.commit(txn)
            }
        }
    }
}

impl Shared {
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("a commit panicked halfway")
    }

    pub fn begin(&self) -> Txn {
        let state = self.state();
        Txn {
            map: state.map.clone(),
            writes: BTreeSet::new(),
            reads: Mutex::default(),
            version: Arc::clone(&state.version),
        }
    }

    pub fn commit(&self, txn: Txn) -> Result<()> {
        if txn.writes.is_empty() {
            return Ok(());
        }
        let reads = txn.reads.into_inner().expect("nothing panics holding it");
        let mut state = self.state();
        let unseen = state.commits.iter().filter(|(v, _)| *v >= txn.version);
        for (_, keys) in unseen {
            let is_read = |range: &KeyRange| keys.range(range.clone()).next().is_some();
            if !keys.is_disjoint(&txn.writes) || reads.iter().any(is_read) {
                return Err(Error::Conflict);
            }
        }

        for key in &txn.writes {
            files::set(&mut state.map, key.clone(), txn.map.get(key).cloned());
            state.unsaved.insert(key.clone());
        }
        let next = Arc::new(*state.version + 1);
        let replaced = mem::replace(&mut state.version, next);
        state.commits.push_back((replaced, txn.writes));

        // Forget the commits that every open transaction has seen.
        drop(txn.version);
        while let Some((version, _)) = state.commits.front()
            && Arc::strong_count(version) == 1
        {
            state.commits.pop_front();
        }
        Ok(())
    }

    /// Writes a new file, with everything if it should be `complete`, or else what is unsaved.
    fn save(&self, complete: bool) -> Result<()> {
        if self._lock.is_none() {
            return Err(Error::ReadOnly);
        }
        let mut number = self.next_file.lock().expect("an earlier flush panicked");
        let (before, unsaved) = {
            let mut state = self.state();
            (state.map.clone(), mem::take(&mut state.unsaved))
        };
        let mut map = before.clone();
        let saved = if complete {
            files::save(&self.dir, *number, complete, before.keys(), &mut map)
        } else if !unsaved.is_empty() {
            files::save(&self.dir, *number, complete, unsaved.iter(), &mut map)
        } else {
            return Ok(());
        };

        let mut state = self.state();
        let path = match saved {
            Ok(path) => path,
            Err(error) => {
                state.unsaved.extend(unsaved);
                return Err(error);
            }
        };
        if complete {
            state.files.clear();
        }
        state.files.push(path);
        // Whatever was committed in the meantime is still only in memory.
        for key in &state.unsaved {
            files::set(&mut map, key.clone(), state.map.get(key).cloned());
        }
        state.map = map;
        *number += 1;
        Ok(())
    }
}

impl Txn {
    /// The keys in `range` and their values, in order.
    pub fn range(&self, range: KeyRange) -> Vec<(&Vec<u8>, &Stored)> {
        if let (Bound::Included(from), Bound::Excluded(to)) = &range
            && from >= to
        {
            return Vec::new();
        }
        let found = self.map.range(range.clone()).collect();
        let mut reads = self.reads.lock().expect("nothing panics holding it");
        reads.push(range);
        found
    }

    /// Changes a key, or deletes it if `value` is `None`.
    pub fn set(&mut self, key: Vec<u8>, value: Option<AlignedVec>) {
        let value = value.map(|bytes| Stored::Memory(Arc::new(bytes)));
        files::set(&mut self.map, key.clone(), value);
        self.writes.insert(key);
    }
}

/// Runs `task` where it may wait for IO. It runs to its end even if the caller stops waiting.
pub(crate) async fn blocking<R: Send + 'static>(
    task: impl FnOnce() -> Result<R> + Send + 'static,
) -> Result<R> {
    match tokio::task::spawn_blocking(task).await {
        Ok(result) => result,
        Err(error) => panic::resume_unwind(error.into_panic()),
    }
}
