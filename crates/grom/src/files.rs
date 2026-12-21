//! The files of a database, and where in them each value is.
//!
//! They are numbered, and newer ones win: a flush adds a file with what changed, and a
//! compaction adds one with everything, after which the older ones are deleted. A file gets its
//! name only once it is finished, so there are no half-written ones.

use std::{
    fs::{self, File},
    io::{self, BufReader, BufWriter, ErrorKind, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use grom_format::{Header, Slot};
use rkyv::util::AlignedVec;
use rpds::RedBlackTreeMapSync;

use crate::{Error, Result};

/// Everything in the database. Cloning it is cheap, and later changes to one clone copy only
/// the nodes they touch, which is what makes it a snapshot.
pub(crate) type Map = RedBlackTreeMapSync<Vec<u8>, Stored>;

#[derive(Clone)]
pub(crate) enum Stored {
    Memory(Arc<AlignedVec>),
    Disk(Arc<DataFile>, Slot),
}

/// Stays readable for as long as a snapshot needs it, even after it is deleted.
pub(crate) struct DataFile {
    path: PathBuf,
    file: Mutex<BufReader<File>>,
}

pub(crate) fn read(value: &Stored) -> Result<Arc<AlignedVec>> {
    match value {
        Stored::Memory(bytes) => Ok(Arc::clone(bytes)),
        Stored::Disk(data, slot) => {
            let mut file = data.file.lock().expect("reading does not panic");
            let bytes = grom_format::read_value(&mut *file, *slot).map_err(at(&data.path))?;
            Ok(Arc::new(bytes))
        }
    }
}

/// Reads the headers of the files in `dir`. Returns their contents, the files that make up the
/// database, and the next file's number. Deletes files that are no longer needed, if `tidy`.
pub(crate) fn load(dir: &Path, tidy: bool) -> Result<(Map, Vec<PathBuf>, u64)> {
    let mut map = Map::new_sync();
    let numbers = numbers_in(dir)?;
    let Some(last) = numbers.last() else {
        return Ok((map, Vec::new(), 0));
    };

    // From the newest back to a complete one. Anything older was left by a compaction that did
    // not get around to deleting it.
    let mut files = Vec::new();
    for &number in numbers.iter().rev() {
        let (file, header) = open(path_of(dir, number))?;
        let complete = header.complete;
        files.push((file, header));
        if complete || number == 0 {
            if number + files.len() as u64 != last + 1 {
                break;
            }
            let mut paths = Vec::new();
            for (file, header) in files.into_iter().rev() {
                add(&mut map, &file, header);
                paths.push(file.path.clone());
            }
            if tidy {
                delete_before(dir, number);
            }
            return Ok((map, paths, last + 1));
        }
    }
    let missing = io::Error::new(ErrorKind::NotFound, "one of the files is missing");
    Err(at(dir)(missing))
}

/// Writes a new file with the values that `keys` have in `map`, and makes `map` refer to it.
/// Returns its path once it is durable. After an error, the same number can be used again.
pub(crate) fn save<'a>(
    dir: &Path,
    number: u64,
    complete: bool,
    keys: impl Iterator<Item = &'a Vec<u8>>,
    map: &mut Map,
) -> Result<PathBuf> {
    let unfinished = dir.join("unfinished");
    let entries: Vec<_> = keys.map(|key| (key, map.get(key))).collect();
    let sizes = entries.iter().map(|(key, value)| {
        let size = value.map(|value| match value {
            Stored::Memory(bytes) => grom_format::measure(bytes),
            Stored::Disk(_, slot) => (slot.len, slot.crc),
        });
        (key.to_vec(), size)
    });

    let file = File::create(&unfinished).map_err(at(&unfinished))?;
    let mut out = BufWriter::new(file);
    grom_format::write_header(&mut out, complete, sizes).map_err(at(&unfinished))?;
    for value in entries.iter().filter_map(|(_, value)| *value) {
        out.write_all(&read(value)?).map_err(at(&unfinished))?;
    }
    let file = out.into_inner().map_err(io::IntoInnerError::into_error);
    let synced = file.and_then(|file| file.sync_all());
    synced.map_err(at(&unfinished))?;

    let path = path_of(dir, number);
    fs::rename(&unfinished, &path).map_err(at(&path))?;
    sync_dir(dir).map_err(at(dir))?;

    let (file, header) = open(path.clone())?;
    add(map, &file, header);
    if complete {
        delete_before(dir, number);
    }
    Ok(path)
}

/// Where a value is: in which file, and at which offset. `None` if it is only in memory.
pub(crate) fn location(value: &Stored) -> Option<(PathBuf, u64)> {
    match value {
        Stored::Memory(_) => None,
        Stored::Disk(file, slot) => Some((file.path.clone(), slot.offset)),
    }
}

fn open(path: PathBuf) -> Result<(Arc<DataFile>, Header)> {
    let mut file = BufReader::new(File::open(&path).map_err(at(&path))?);
    let header = grom_format::read_header(&mut file).map_err(at(&path))?;
    let file = Mutex::new(file);
    Ok((Arc::new(DataFile { path, file }), header))
}

/// Applies the changes in a file to `map`.
fn add(map: &mut Map, file: &Arc<DataFile>, header: Header) {
    for (key, slot) in header.entries {
        set(
            map,
            key,
            slot.map(|slot| Stored::Disk(Arc::clone(file), slot)),
        );
    }
}

pub(crate) fn set(map: &mut Map, key: Vec<u8>, value: Option<Stored>) {
    match value {
        Some(value) => map.insert_mut(key, value),
        None => {
            map.remove_mut(&key);
        }
    }
}

/// Turns an IO error into ours, for use with `map_err`.
pub(crate) fn at(path: &Path) -> impl FnOnce(io::Error) -> Error {
    let path = path.to_owned();
    |source| Error::File { path, source }
}

fn path_of(dir: &Path, number: u64) -> PathBuf {
    dir.join(format!("{number:08}.grom"))
}

/// The inverse of `path_of`; `None` for files that are not ours.
fn number_of(path: &Path) -> Option<u64> {
    let number = path.file_stem()?.to_str()?.parse().ok()?;
    (path.file_name() == path_of(Path::new(""), number).file_name()).then_some(number)
}

fn numbers_in(dir: &Path) -> Result<Vec<u64>> {
    let mut numbers = Vec::new();
    for entry in fs::read_dir(dir).map_err(at(dir))? {
        numbers.extend(number_of(&entry.map_err(at(dir))?.path()));
    }
    numbers.sort_unstable();
    Ok(numbers)
}

/// Deletes files that a complete one has replaced. Failing at that is harmless, because `load`
/// ignores them and tries again.
fn delete_before(dir: &Path, number: u64) {
    let numbers = numbers_in(dir).unwrap_or_default();
    for old in numbers.into_iter().filter(|old| *old < number) {
        let _ = fs::remove_file(path_of(dir, old));
    }
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// Other platforms cannot open a directory as a file.
#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}
