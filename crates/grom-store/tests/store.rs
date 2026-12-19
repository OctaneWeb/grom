use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    pin::pin,
    task::{Context, Waker},
    thread,
    time::Duration,
};

use grom_store::{Error, Options, Shard, Stats, Store};
use rkyv::{Archive, Deserialize, Serialize};
use tempfile::tempdir;

#[derive(Archive, Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Doc {
    title: String,
    tags: Vec<String>,
    score: u128,
}

fn doc(n: u64) -> Doc {
    Doc {
        title: format!("a title long enough to be stored out of line: {n}"),
        tags: (0..n % 4).map(|i| format!("tag-{i}")).collect(),
        score: n.into(),
    }
}

const TINY: Options = Options { shard_bytes: 400 };

fn shard_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".grom"))
        .collect();
    names.sort();
    names
}

async fn read(store: &Store<Doc>, key: &str) -> Option<Doc> {
    let record = store.get(key).await.unwrap()?;
    Some(record.deserialize().unwrap())
}

#[tokio::test]
async fn reads_from_memory_then_disk_then_after_reopening() {
    let dir = tempdir().unwrap();
    let mut store = Store::open(dir.path()).await.unwrap();
    store.put("a", &doc(3)).unwrap();
    assert_eq!(read(&store, "a").await, Some(doc(3)));
    assert!(shard_files(dir.path()).is_empty());

    store.flush().await.unwrap();
    assert_eq!(store.memory_bytes(), 0);
    assert_eq!(read(&store, "a").await, Some(doc(3)));
    assert_eq!(read(&store, "b").await, None);

    drop(store);
    let store = Store::<Doc>::open(dir.path()).await.unwrap();
    let record = store.get("a").await.unwrap().unwrap();
    assert_eq!(record.title, doc(3).title);
    assert_eq!(record.score, 3);
}

#[tokio::test]
async fn newer_shards_win_and_removals_persist() {
    let dir = tempdir().unwrap();
    let mut store = Store::open(dir.path()).await.unwrap();
    store.put("changed", &doc(1)).unwrap();
    store.put("removed", &doc(2)).unwrap();
    store.flush().await.unwrap();
    store.put("changed", &doc(10)).unwrap();
    store.remove("removed");
    store.remove("never existed");
    assert_eq!(read(&store, "removed").await, None);
    store.flush().await.unwrap();

    drop(store);
    let store = Store::open(dir.path()).await.unwrap();
    assert_eq!(store.shards().len(), 2);
    assert_eq!(read(&store, "changed").await, Some(doc(10)));
    assert_eq!(read(&store, "removed").await, None);
    assert_eq!(store.keys().collect::<Vec<_>>(), [b"changed"]);
    assert_eq!(store.shards()[1].slot(b"removed"), Some(None));
    assert_eq!(store.shards()[1].slot(b"never existed"), None);
}

#[tokio::test]
async fn compaction_reclaims_exactly_the_dead_bytes() {
    let dir = tempdir().unwrap();
    let mut store = Store::open(dir.path()).await.unwrap();
    for n in 0..20 {
        store.put(format!("{n:02}"), &doc(n)).unwrap();
    }
    store.flush().await.unwrap();
    for n in 0..10 {
        store.put(format!("{n:02}"), &doc(n + 100)).unwrap();
    }
    store.remove("19");
    store.flush().await.unwrap();

    let before = store.stats();
    assert!(before.dead_bytes() > 0);
    let files_before = shard_files(dir.path());
    store.compact().await.unwrap();

    let after = store.stats();
    let expected = Stats {
        shards: 1,
        disk_bytes: before.live_bytes,
        live_bytes: before.live_bytes,
        ..Stats::default()
    };
    assert_eq!(after, expected);
    let files_after = shard_files(dir.path());
    assert_eq!(files_after.len(), 1);
    assert!(!files_before.contains(&files_after[0]));
    assert_eq!(
        store.shards()[0].slot(b"19"),
        None,
        "removal marker is gone"
    );
    assert_eq!(read(&store, "05").await, Some(doc(105)));
    assert_eq!(read(&store, "15").await, Some(doc(15)));
}

#[tokio::test]
async fn compacting_everything_away_leaves_no_shards() {
    let dir = tempdir().unwrap();
    let mut store = Store::open(dir.path()).await.unwrap();
    store.put("a", &doc(1)).unwrap();
    store.flush().await.unwrap();
    store.remove("a");
    store.compact().await.unwrap();
    assert_eq!(store.stats(), Stats::default());
    assert!(shard_files(dir.path()).is_empty());
}

#[tokio::test]
async fn splits_by_size_and_each_shard_reads_on_its_own() {
    let dir = tempdir().unwrap();
    let mut store = Store::open_with(dir.path(), TINY).await.unwrap();
    for n in 0..30 {
        store.put(format!("{n:02}"), &doc(n)).unwrap();
    }
    store.flush().await.unwrap();
    assert!(store.shards().len() > 5);
    assert!(
        store
            .shards()
            .iter()
            .all(|s| s.value_bytes() <= TINY.shard_bytes)
    );

    let mut found = Vec::new();
    for name in shard_files(dir.path()) {
        let shard = Shard::open(dir.path().join(name)).await.unwrap();
        for (key, slot) in shard.index() {
            let value = shard.read::<Doc>(slot.unwrap()).await.unwrap();
            found.push((key.to_vec(), value.deserialize().unwrap()));
        }
    }
    let expected: Vec<_> = (0..30)
        .map(|n| (format!("{n:02}").into_bytes(), doc(n)))
        .collect();
    assert_eq!(found, expected);
}

#[tokio::test]
async fn a_value_larger_than_a_shard_is_stored_whole() {
    let dir = tempdir().unwrap();
    let mut store = Store::open_with(dir.path(), TINY).await.unwrap();
    // Also larger than the 2 MiB that tokio reads at once.
    let big = vec![7u8; 5_000_000];
    store.put("a", &vec![1u8]).unwrap();
    store.put("b", &big).unwrap();
    store.put("c", &Vec::new()).unwrap();
    store.flush().await.unwrap();
    assert_eq!(store.shards().len(), 3);
    assert_eq!(store.get("b").await.unwrap().unwrap().as_slice(), big);
    assert!(store.get("c").await.unwrap().unwrap().is_empty());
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
    let mut store = Store::open_with(dir.path(), TINY).await.unwrap();
    let mut model: BTreeMap<String, Doc> = BTreeMap::new();
    let mut state = seed;
    let mut random = |below: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % below
    };

    for _ in 0..400 {
        let key = format!("key-{}", random(40));
        match random(100) {
            0..60 => {
                let value = doc(random(1000));
                store.put(key.as_str(), &value).unwrap();
                model.insert(key, value);
                continue;
            }
            60..85 => {
                store.remove(key.as_str());
                model.remove(&key);
                continue;
            }
            85..94 => store.flush().await.unwrap(),
            94..97 => store.compact().await.unwrap(),
            _ => {
                store.flush().await.unwrap();
                drop(store);
                store = Store::open_with(dir.path(), TINY).await.unwrap();
            }
        }

        assert!(
            store.keys().eq(model.keys().map(|key| key.as_bytes())),
            "seed {seed}"
        );
        let (from, to) = (format!("key-{}", random(40)), format!("key-{}", random(40)));
        let snapshot = store.snapshot();
        let between = snapshot.keys_between(from.as_bytes(), to.as_bytes());
        let expected = model.keys().filter(|key| (&from..&to).contains(key));
        assert!(
            between.eq(expected.map(|key| key.as_bytes())),
            "seed {seed}: {from}..{to}"
        );
        for n in 0..40 {
            let key = format!("key-{n}");
            assert_eq!(
                read(&store, &key).await.as_ref(),
                model.get(&key),
                "seed {seed}"
            );
        }
        assert_eq!(store.stats().memory_bytes, 0);
        assert_eq!(shard_files(dir.path()).len(), store.shards().len());
    }
}

/// A read dropped at any point, as a timeout would, must not disturb later reads of its shard.
#[tokio::test(flavor = "multi_thread")]
async fn cancelled_reads_do_not_affect_later_ones() {
    let dir = tempdir().unwrap();
    let mut store = Store::open(dir.path()).await.unwrap();
    for n in 0..20 {
        store.put(format!("{n}"), &doc(n)).unwrap();
    }
    store.flush().await.unwrap();

    let mut cancelled = 0;
    for round in 0..2000 {
        let polls = round % 4;
        let finished = {
            let mut read = pin!(store.get(format!("{}", round % 20)));
            let mut context = Context::from_waker(Waker::noop());
            (0..polls).any(|_| {
                let ready = read.as_mut().poll(&mut context).is_ready();
                thread::sleep(Duration::from_micros(round % 7 * 5));
                ready
            })
        };
        cancelled += u64::from(polls > 0 && !finished);
        let n = round * 7 % 20;
        assert_eq!(read(&store, &n.to_string()).await, Some(doc(n)));
    }
    assert!(
        cancelled > 100,
        "only {cancelled} reads were cancelled midway"
    );
}

/// Flips each byte of a shard in turn. Every flip has to surface as an error, except in the
/// padding, which no checksum covers because nothing reads it.
#[tokio::test]
async fn any_flipped_byte_is_detected_or_harmless() {
    let dir = tempdir().unwrap();
    let mut store = Store::open(dir.path()).await.unwrap();
    store.put("a", &doc(1)).unwrap();
    store.put("b", &doc(2)).unwrap();
    store.flush().await.unwrap();
    let good = fs::read(store.shards()[0].path()).unwrap();

    let path = dir.path().join("damaged");
    let mut detected = 0;
    for at in 0..good.len() {
        let mut bad = good.clone();
        bad[at] ^= 0x10;
        fs::write(&path, bad).unwrap();
        let Ok(shard) = Shard::open(&path).await else {
            detected += 1;
            continue;
        };
        for (n, (_, slot)) in (1..).zip(shard.index()) {
            match shard.read::<Doc>(slot.unwrap()).await {
                Ok(record) => assert_eq!(record.deserialize().unwrap(), doc(n), "byte {at}"),
                Err(_) => detected += 1,
            }
        }
    }
    assert!(
        good.len() - detected < 3 * 16,
        "{detected} of {}",
        good.len()
    );

    for len in 0..good.len() {
        fs::write(&path, &good[..len]).unwrap();
        assert!(
            matches!(Shard::open(&path).await, Err(Error::Corrupt { .. })),
            "{len} bytes"
        );
    }
}

#[tokio::test]
async fn compaction_refuses_to_copy_a_damaged_value() {
    let dir = tempdir().unwrap();
    let mut store = Store::open(dir.path()).await.unwrap();
    store.put("a", &doc(1)).unwrap();
    store.flush().await.unwrap();
    let path = store.shards()[0].path().to_owned();
    let mut bytes = fs::read(&path).unwrap();
    let at = bytes.windows(5).position(|w| w == b"title").unwrap();
    bytes[at] ^= 1;
    fs::write(&path, bytes).unwrap();

    store.put("b", &doc(2)).unwrap();
    assert!(matches!(store.compact().await, Err(Error::Corrupt { .. })));
    assert_eq!(
        read(&store, "b").await,
        Some(doc(2)),
        "memory survives the failure"
    );
    store.flush().await.unwrap();
    assert_eq!(read(&store, "b").await, Some(doc(2)));
}

#[tokio::test]
async fn a_snapshot_is_unaffected_by_later_changes() {
    let dir = tempdir().unwrap();
    let mut store = Store::open(dir.path()).await.unwrap();
    store.put("on disk", &doc(1)).unwrap();
    store.put("removed", &doc(2)).unwrap();
    store.flush().await.unwrap();
    store.put("in memory", &doc(3)).unwrap();
    let snapshot = store.snapshot();

    store.put("on disk", &doc(10)).unwrap();
    store.put("in memory", &doc(30)).unwrap();
    store.put("new", &doc(4)).unwrap();
    store.remove("removed");
    store.compact().await.unwrap();

    let keys: Vec<_> = snapshot.keys().collect();
    assert_eq!(keys, [&b"in memory"[..], b"on disk", b"removed"]);
    for (key, n) in [("on disk", 1), ("removed", 2), ("in memory", 3)] {
        let record = snapshot.get(key).await.unwrap().unwrap();
        assert_eq!(record.deserialize().unwrap(), doc(n));
    }
    assert!(snapshot.get("new").await.unwrap().is_none());
    assert_eq!(read(&store, "on disk").await, Some(doc(10)));
}

#[tokio::test]
async fn opening_cleans_up_after_an_interrupted_write() {
    let dir = tempdir().unwrap();
    let mut store = Store::open(dir.path()).await.unwrap();
    store.put("a", &doc(1)).unwrap();
    store.flush().await.unwrap();
    drop(store);
    fs::write(dir.path().join("00000001.grom"), "half a sha").unwrap();
    fs::write(dir.path().join("notes.grom"), "not ours").unwrap();

    let mut store = Store::open(dir.path()).await.unwrap();
    assert_eq!(shard_files(dir.path()), ["00000000.grom", "notes.grom"]);
    store.put("b", &doc(2)).unwrap();
    store.flush().await.unwrap();
    assert_eq!(read(&store, "a").await, Some(doc(1)));
    assert_eq!(read(&store, "b").await, Some(doc(2)));
}

#[tokio::test]
async fn a_lost_manifest_is_an_error_and_keeps_the_shards() {
    let dir = tempdir().unwrap();
    let mut store = Store::open(dir.path()).await.unwrap();
    store.put("a", &doc(1)).unwrap();
    store.flush().await.unwrap();
    drop(store);
    fs::remove_file(dir.path().join("MANIFEST")).unwrap();

    let result = Store::<Doc>::open(dir.path()).await;
    assert!(matches!(result, Err(Error::Corrupt { .. })));
    assert_eq!(shard_files(dir.path()).len(), 1);
}

#[tokio::test]
async fn a_directory_can_only_be_open_once() {
    let dir = tempdir().unwrap();
    let first = Store::<Doc>::open(dir.path()).await.unwrap();
    let second = Store::<Doc>::open(dir.path()).await;
    assert!(matches!(second, Err(Error::Locked(_))));
    drop(first);
    Store::<Doc>::open(dir.path()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn can_be_shared_between_tasks() {
    let dir = tempdir().unwrap();
    let mut store = Store::open_with(dir.path(), TINY).await.unwrap();
    let store = tokio::spawn(async move {
        for n in 0..50 {
            store.put(format!("{n}"), &doc(n)).unwrap();
        }
        store.flush().await.unwrap();
        store.compact().await.unwrap();
        store
    });
    let store = std::sync::Arc::new(store.await.unwrap());

    let readers: Vec<_> = (0..200)
        .map(|n| {
            let store = store.clone();
            tokio::spawn(async move {
                let n = n % 50;
                assert_eq!(read(&store, &n.to_string()).await, Some(doc(n)));
            })
        })
        .collect();
    for reader in readers {
        reader.await.unwrap();
    }
}
