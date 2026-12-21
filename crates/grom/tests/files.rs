//! What ends up on disk, and what happens when something is wrong with it.

use std::{collections::BTreeMap, fs, io::ErrorKind, path::Path, sync::Arc};

use grom::{Db, Error};
use tempfile::tempdir;

async fn open(dir: &Path) -> Db {
    Db::open(dir).await.unwrap()
}

/// Commits the changes, where `None` deletes the key.
fn change(db: &Db, changes: &[(&str, Option<&str>)]) {
    let mut txn = db.begin();
    for (key, value) in changes {
        match value {
            Some(value) => txn.put(key.as_bytes(), value.as_bytes()).unwrap(),
            None => txn.delete(key.as_bytes()).unwrap(),
        }
    }
    txn.commit().unwrap();
}

async fn contents(db: &Db) -> BTreeMap<String, String> {
    let pairs = db.scan(b"", b"\xff").await.unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    pairs.into_iter().map(|(k, v)| (text(k), text(v))).collect()
}

fn pairs(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    let pairs = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string()));
    pairs.collect()
}

fn files(dir: &Path) -> Vec<String> {
    let names = fs::read_dir(dir).unwrap();
    let names = names.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let mut names: Vec<_> = names.filter(|name| name.ends_with(".grom")).collect();
    names.sort();
    names
}

fn header(path: &Path) -> grom_format::Header {
    grom_format::read_header(&mut fs::File::open(path).unwrap()).unwrap()
}

#[tokio::test]
async fn newer_files_win_and_deletions_persist() {
    let dir = tempdir().unwrap();
    let db = open(dir.path()).await;
    change(&db, &[("changed", Some("1")), ("deleted", Some("2"))]);
    assert!(files(dir.path()).is_empty(), "only in memory");
    db.flush().await.unwrap();
    db.flush().await.unwrap();
    assert_eq!(files(dir.path()), ["00000000.grom"], "nothing new to write");
    change(&db, &[("changed", Some("3")), ("deleted", None)]);
    db.flush().await.unwrap();
    assert_eq!(contents(&db).await, pairs(&[("changed", "3")]));
    drop(db);

    assert_eq!(files(dir.path()), ["00000000.grom", "00000001.grom"]);
    let newer = header(&dir.path().join("00000001.grom"));
    assert!(!newer.complete);
    assert_eq!(newer.entries[1], (b"deleted".to_vec(), None));
    let db = open(dir.path()).await;
    assert_eq!(contents(&db).await, pairs(&[("changed", "3")]));
}

#[tokio::test]
async fn compaction_keeps_only_what_is_live() {
    let dir = tempdir().unwrap();
    let db = open(dir.path()).await;
    change(
        &db,
        &[("a", Some("old")), ("b", Some("kept")), ("c", Some(""))],
    );
    db.flush().await.unwrap();
    change(
        &db,
        &[("a", Some("new")), ("c", None), ("d", Some("memory"))],
    );
    db.compact().await.unwrap();

    assert_eq!(files(dir.path()), ["00000001.grom"]);
    let bytes = fs::read(dir.path().join("00000001.grom")).unwrap();
    assert!(bytes.ends_with(b"newkeptmemory"));
    let compacted = header(&dir.path().join("00000001.grom"));
    assert!(compacted.complete);
    let keys: Vec<_> = compacted.entries.into_iter().map(|(key, _)| key).collect();
    assert_eq!(keys, [b"a", b"b", b"d"]);
    let expected = pairs(&[("a", "new"), ("b", "kept"), ("d", "memory")]);
    assert_eq!(contents(&db).await, expected);

    change(&db, &[("a", None), ("b", None), ("d", None)]);
    db.compact().await.unwrap();
    drop(db);
    assert_eq!(contents(&open(dir.path()).await).await, pairs(&[]));
}

#[tokio::test(flavor = "multi_thread")]
async fn behaves_like_a_map() {
    // Most of the time goes to syncing files, so the seeds run side by side.
    let seeds: Vec<_> = (1..=8)
        .map(|seed| tokio::spawn(compare_to_a_map(seed)))
        .collect();
    for seed in seeds {
        seed.await.unwrap();
    }
}

/// Random operations, checked against a `BTreeMap` after every step that touches the disk.
async fn compare_to_a_map(seed: u64) {
    let dir = tempdir().unwrap();
    let mut db = open(dir.path()).await;
    let mut model = BTreeMap::new();
    let mut state = seed;
    let mut random = |below: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % below
    };

    for step in 0..400 {
        let key = format!("key-{}", random(40));
        match random(100) {
            0..60 => {
                let value = "x".repeat(random(100) as usize);
                change(&db, &[(&key, Some(&value))]);
                model.insert(key, value);
                continue;
            }
            60..85 => {
                change(&db, &[(&key, None)]);
                model.remove(&key);
                continue;
            }
            85..94 => db.flush().await.unwrap(),
            94..97 => db.compact().await.unwrap(),
            _ => {
                db.flush().await.unwrap();
                drop(db);
                db = open(dir.path()).await;
            }
        }
        assert_eq!(contents(&db).await, model, "seed {seed}, step {step}");
    }
}

#[tokio::test]
async fn a_snapshot_is_unaffected_by_later_changes() {
    let dir = tempdir().unwrap();
    let db = open(dir.path()).await;
    change(&db, &[("on disk", Some("1")), ("deleted", Some("2"))]);
    db.flush().await.unwrap();
    change(&db, &[("in memory", Some("3"))]);
    let snapshot = db.begin();

    let changes = [
        ("on disk", Some("10")),
        ("in memory", Some("30")),
        ("new", Some("4")),
    ];
    change(&db, &changes);
    change(&db, &[("deleted", None)]);
    db.compact().await.unwrap();

    for (key, value) in [("on disk", "1"), ("deleted", "2"), ("in memory", "3")] {
        let found = snapshot.get(key.as_bytes()).await.unwrap();
        assert_eq!(found.as_deref(), Some(value.as_bytes()), "{key}");
    }
    assert_eq!(snapshot.get(b"new").await.unwrap(), None);
}

/// Commits go on while files are written, and must neither get lost nor count as saved.
#[tokio::test(flavor = "multi_thread")]
async fn commits_during_a_flush_are_kept() {
    let dir = tempdir().unwrap();
    let db = Arc::new(open(dir.path()).await);
    let mut during = 0;
    for round in 0..30 {
        change(&db, &[("before", Some(&format!("{round}")))]);
        let saving = tokio::spawn({
            let db = db.clone();
            async move {
                match round % 2 {
                    0 => db.flush().await,
                    _ => db.compact().await,
                }
            }
        });
        let mut n = 0;
        while !saving.is_finished() {
            change(&db, &[("during", Some(&format!("{round}.{n}")))]);
            n += 1;
            tokio::task::yield_now().await;
        }
        saving.await.unwrap().unwrap();
        during += n;
        change(&db, &[("during", Some(&format!("{round} last")))]);
        let (before, last) = (round.to_string(), format!("{round} last"));
        let expected = pairs(&[("before", &before), ("during", &last)]);
        assert_eq!(contents(&db).await, expected);
    }
    assert!(during > 100, "only {during} commits overlapped");
    db.flush().await.unwrap();
    drop(db);
    let expected = pairs(&[("before", "29"), ("during", "29 last")]);
    assert_eq!(contents(&open(dir.path()).await).await, expected);
}

/// The places where a crash can leave something behind.
#[tokio::test]
async fn opening_recovers_from_an_interrupted_write() {
    let dir = tempdir().unwrap();
    let db = open(dir.path()).await;
    change(&db, &[("a", Some("1"))]);
    db.flush().await.unwrap();
    let old = fs::read(dir.path().join("00000000.grom")).unwrap();
    change(&db, &[("a", None), ("b", Some("2"))]);
    db.compact().await.unwrap();
    change(&db, &[("c", Some("3"))]);
    db.flush().await.unwrap();
    drop(db);

    fs::write(dir.path().join("unfinished"), "half a fi").unwrap();
    fs::write(dir.path().join("00000000.grom"), old).unwrap();
    fs::write(dir.path().join("notes.grom"), "not ours").unwrap();
    let db = open(dir.path()).await;
    let expected = ["00000001.grom", "00000002.grom", "notes.grom"];
    assert_eq!(files(dir.path()), expected);
    assert_eq!(contents(&db).await, pairs(&[("b", "2"), ("c", "3")]));
    change(&db, &[("d", Some("4"))]);
    db.flush().await.unwrap();
    drop(db);
    let expected = pairs(&[("b", "2"), ("c", "3"), ("d", "4")]);
    assert_eq!(contents(&open(dir.path()).await).await, expected);
}

#[tokio::test]
async fn a_missing_file_is_an_error_and_keeps_the_others() {
    for missing in ["00000000.grom", "00000001.grom"] {
        let dir = tempdir().unwrap();
        let db = open(dir.path()).await;
        for value in ["1", "2", "3"] {
            change(&db, &[("a", Some(value))]);
            db.flush().await.unwrap();
        }
        drop(db);
        fs::remove_file(dir.path().join(missing)).unwrap();
        let Err(Error::File { source, .. }) = Db::open(dir.path()).await else {
            panic!("opened without {missing}");
        };
        assert_eq!(source.kind(), ErrorKind::NotFound);
        assert_eq!(files(dir.path()).len(), 2);
    }
}

#[tokio::test]
async fn compaction_refuses_to_copy_a_damaged_value() {
    let dir = tempdir().unwrap();
    let db = open(dir.path()).await;
    change(&db, &[("a", Some("damaged"))]);
    db.flush().await.unwrap();
    drop(db);
    let path = dir.path().join("00000000.grom");
    let mut bytes = fs::read(&path).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&path, bytes).unwrap();

    let db = open(dir.path()).await;
    change(&db, &[("b", Some("intact"))]);
    let error = db.compact().await.unwrap_err();
    assert!(
        error.to_string().contains("00000000.grom: a checksum"),
        "{error}"
    );
    let expected = Some(b"intact".to_vec());
    assert_eq!(db.get(b"b").await.unwrap(), expected);
    assert_eq!(files(dir.path()), ["00000000.grom"]);
    db.flush().await.unwrap();
    drop(db);
    let db = open(dir.path()).await;
    assert_eq!(db.get(b"b").await.unwrap(), expected);
}

#[tokio::test]
async fn a_directory_can_only_be_open_once() {
    let dir = tempdir().unwrap();
    let first = open(dir.path()).await;
    let second = Db::open(dir.path()).await;
    assert!(matches!(second, Err(Error::Locked(_))));
    drop(first);
    open(dir.path()).await;
}
