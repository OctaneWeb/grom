use std::{
    future::poll_fn,
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::Poll,
};

use grom::{Db, Error, Result};
use tempfile::{TempDir, tempdir};

async fn open() -> (TempDir, Db) {
    let dir = tempdir().unwrap();
    let db = Db::open(dir.path()).await.unwrap();
    (dir, db)
}

fn put(db: &Db, pairs: &[(&str, &str)]) {
    let mut txn = db.begin();
    for (key, value) in pairs {
        txn.put(key.as_bytes(), value.as_bytes()).unwrap();
    }
    txn.commit().unwrap();
}

async fn get(txn: &Db, key: &str) -> Option<String> {
    let value = txn.get(key.as_bytes()).await.unwrap()?;
    Some(String::from_utf8(value).unwrap())
}

/// The pairs in a range, written as `key=value`.
async fn scan(txn: &Db, from: &str, to: &str) -> Vec<String> {
    let pairs = txn.scan(from.as_bytes(), to.as_bytes()).await.unwrap();
    let pairs = pairs.into_iter();
    pairs
        .map(|(key, value)| String::from_utf8([key, b"=".to_vec(), value].concat()).unwrap())
        .collect()
}

#[tokio::test]
async fn a_transaction_sees_its_snapshot_and_its_own_writes() {
    let (_dir, db) = open().await;
    put(&db, &[("a", "1"), ("b", "1"), ("c", "1"), ("d", "1")]);
    db.flush().await.unwrap();

    let mut txn = db.begin();
    put(&db, &[("a", "2"), ("e", "2")]);
    db.compact().await.unwrap();
    put(&db, &[("b", "3")]);

    assert_eq!(scan(&txn, "a", "z").await, ["a=1", "b=1", "c=1", "d=1"]);
    txn.put(b"bb", b"mine").unwrap();
    txn.put(b"c", b"mine").unwrap();
    txn.delete(b"d").unwrap();
    assert_eq!(get(&txn, "c").await.as_deref(), Some("mine"));
    assert_eq!(get(&txn, "d").await, None);
    assert_eq!(
        scan(&txn, "a", "z").await,
        ["a=1", "b=1", "bb=mine", "c=mine"]
    );
    assert_eq!(
        scan(&txn, "b", "c").await,
        ["b=1", "bb=mine"],
        "`to` is excluded"
    );
    assert!(scan(&txn, "c", "b").await.is_empty());
    drop(txn);

    let after = scan(&db.begin(), "a", "z").await;
    assert_eq!(
        after,
        ["a=2", "b=3", "c=1", "d=1", "e=2"],
        "dropping discards"
    );
}

/// Whether a transaction that runs `body` conflicts with an overlapping commit to `b`.
async fn conflicts(body: impl AsyncFnOnce(&mut Db)) -> bool {
    let (_dir, db) = open().await;
    put(&db, &[("a", "1"), ("b", "1"), ("c", "1")]);
    let mut txn = db.begin();
    body(&mut txn).await;
    txn.put(b"x", b"").unwrap();
    put(&db, &[("b", "2")]);

    let conflicted = match txn.commit() {
        Ok(()) => false,
        Err(Error::Conflict) => true,
        Err(other) => panic!("{other}"),
    };
    let written = get(&db.begin(), "x").await.is_some();
    assert_eq!(written, !conflicted, "a conflict applies nothing");
    conflicted
}

#[tokio::test]
async fn commits_conflict_exactly_when_they_overlap() {
    assert!(conflicts(async |txn| drop(get(txn, "b").await)).await);
    assert!(conflicts(async |txn| drop(scan(txn, "a", "c").await)).await);
    assert!(conflicts(async |txn| txn.put(b"b", b"mine").unwrap()).await);
    assert!(conflicts(async |txn| txn.delete(b"b").unwrap()).await);

    assert!(!conflicts(async |_| ()).await);
    assert!(!conflicts(async |txn| drop(get(txn, "a").await)).await);
    assert!(!conflicts(async |txn| drop(scan(txn, "a", "b").await)).await);
    assert!(!conflicts(async |txn| txn.put(b"c", b"mine").unwrap()).await);
}

#[tokio::test]
async fn a_key_that_appears_in_a_scanned_range_is_a_conflict() {
    let (_dir, db) = open().await;
    let mut txn = db.begin();
    assert!(scan(&txn, "a", "z").await.is_empty());
    txn.put(b"count", b"0").unwrap();
    put(&db, &[("new", "1")]);
    assert!(matches!(txn.commit(), Err(Error::Conflict)));
}

#[tokio::test]
async fn a_transaction_that_only_reads_always_commits() {
    let (_dir, db) = open().await;
    put(&db, &[("a", "1")]);
    let txn = db.begin();
    assert_eq!(get(&txn, "a").await.as_deref(), Some("1"));
    put(&db, &[("a", "2")]);
    txn.commit().unwrap();
}

#[tokio::test]
async fn flushed_commits_survive_reopening() {
    let dir = tempdir().unwrap();
    let db = Db::open(dir.path()).await.unwrap();
    put(&db, &[("a", "1"), ("b", "1")]);
    db.flush().await.unwrap();
    let mut txn = db.begin();
    txn.delete(b"a").unwrap();
    txn.commit().unwrap();
    db.flush().await.unwrap();
    put(&db, &[("c", "never flushed")]);
    drop(db);

    let db = Db::open(dir.path()).await.unwrap();
    assert_eq!(scan(&db.begin(), "a", "z").await, ["b=1"]);
}

/// Polls `future` up to `polls` times and then drops it, as a timeout or `select!` would.
/// Returns whether it finished.
async fn cancel_after(polls: usize, future: impl Future) -> bool {
    let mut future = pin!(future);
    for _ in 0..polls {
        let poll = poll_fn(|cx| Poll::Ready(future.as_mut().poll(cx).is_ready()));
        if poll.await {
            return true;
        }
        tokio::task::yield_now().await;
    }
    false
}

/// Opens the store again, once any cancelled flush has let go of the directory.
async fn reopen(dir: &TempDir) -> Db {
    loop {
        match Db::open(dir.path()).await {
            Err(Error::Locked(_)) => tokio::task::yield_now().await,
            other => return other.unwrap(),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_flush_still_finishes() {
    let (dir, db) = open().await;
    put(&db, &[("a", "1")]);
    assert!(!cancel_after(1, db.flush()).await);
    drop(db);
    assert_eq!(scan(&reopen(&dir).await, "a", "z").await, ["a=1"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_a_flush_or_compaction_loses_nothing() {
    let (dir, db) = open().await;
    let mut cancelled = 0;
    for round in 0..40 {
        put(&db, &[(&format!("{round:02}"), "1")]);
        let finished = match round % 2 {
            0 => cancel_after(round % 5 + 1, db.flush()).await,
            _ => cancel_after(round % 5 + 1, db.compact()).await,
        };
        cancelled += usize::from(!finished);
        assert_eq!(scan(&db.begin(), "0", "9").await.len(), round + 1);
    }
    assert!(cancelled > 20, "only {cancelled} were cancelled midway");
    db.flush().await.unwrap();
    drop(db);

    let db = reopen(&dir).await;
    assert_eq!(scan(&db.begin(), "0", "9").await.len(), 40);
}

const ACCOUNTS: u64 = 10;

async fn total(txn: &Db) -> i64 {
    let mut total = 0;
    for (_, balance) in txn.scan(b"account/", b"account0").await.unwrap() {
        total += String::from_utf8(balance).unwrap().parse::<i64>().unwrap();
    }
    total
}

async fn transfer(db: &Db, from: u64, to: u64) -> Result<()> {
    let mut txn = db.begin();
    for (account, change) in [(from, -1), (to, 1)] {
        let key = format!("account/{account}");
        let balance: i64 = get(&txn, &key).await.unwrap().parse().unwrap();
        txn.put(key.as_bytes(), (balance + change).to_string().as_bytes())
            .unwrap();
    }
    txn.commit()
}

/// Tasks move money between accounts while others flush, compact and check the total, which any
/// lost update, torn commit or inconsistent snapshot would change.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_transfers_keep_the_total() {
    let (_dir, db) = open().await;
    let mut txn = db.begin();
    for account in 0..ACCOUNTS {
        txn.put(format!("account/{account}").as_bytes(), b"100")
            .unwrap();
    }
    txn.commit().unwrap();

    let db = Arc::new(db);
    let done = Arc::new(AtomicBool::new(false));
    let writers: Vec<_> = (0..4)
        .map(|writer| {
            let db = db.clone();
            tokio::spawn(async move {
                for n in 0..150 {
                    let from = (n * 7 + writer) % ACCOUNTS;
                    let to = (from + 1 + n % (ACCOUNTS - 1)) % ACCOUNTS;
                    while let Err(error) = transfer(&db, from, to).await {
                        assert!(matches!(error, Error::Conflict), "{error}");
                    }
                }
            })
        })
        .collect();
    let flusher = tokio::spawn({
        let (db, done) = (db.clone(), done.clone());
        async move {
            while !done.load(Ordering::Relaxed) {
                db.flush().await.unwrap();
                db.compact().await.unwrap();
            }
        }
    });
    let checker = tokio::spawn({
        let (db, done) = (db.clone(), done.clone());
        async move {
            while !done.load(Ordering::Relaxed) {
                assert_eq!(total(&db.begin()).await, 100 * ACCOUNTS as i64);
                tokio::task::yield_now().await;
            }
        }
    });

    for writer in writers {
        writer.await.unwrap();
    }
    done.store(true, Ordering::Relaxed);
    flusher.await.unwrap();
    checker.await.unwrap();
    assert_eq!(total(&db.begin()).await, 100 * ACCOUNTS as i64);
}

/// A read dropped at any point, as a timeout would, must not disturb later reads of its file.
#[tokio::test(flavor = "multi_thread")]
async fn cancelled_reads_do_not_affect_later_ones() {
    let (_dir, db) = open().await;
    for n in 0..20 {
        put(&db, &[(&n.to_string(), &"x".repeat(n * 1000))]);
    }
    db.flush().await.unwrap();
    let txn = db.begin();
    let mut cancelled = 0;
    for round in 0..2000 {
        let finished = cancel_after(round % 4, get(&txn, &(round % 20).to_string())).await;
        cancelled += usize::from(round % 4 > 0 && !finished);
        let n = round * 7 % 20;
        let value = get(&txn, &n.to_string()).await.unwrap();
        assert_eq!(value.len(), n * 1000);
    }
    assert!(cancelled > 100, "only {cancelled} were cancelled midway");
}
