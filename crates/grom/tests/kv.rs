use std::{
    future::poll_fn,
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::Poll,
};

use grom::{Error, Kv, Result, Txn};
use tempfile::{TempDir, tempdir};

async fn open() -> (TempDir, Kv) {
    let dir = tempdir().unwrap();
    let kv = Kv::open(dir.path()).await.unwrap();
    (dir, kv)
}

async fn put(kv: &Kv, pairs: &[(&str, &str)]) {
    let mut txn = kv.begin();
    for (key, value) in pairs {
        txn.put(key.as_bytes(), value.as_bytes());
    }
    txn.commit().await.unwrap();
}

async fn get(txn: &Txn, key: &str) -> Option<String> {
    let value = txn.get(key.as_bytes()).await.unwrap()?;
    Some(String::from_utf8(value).unwrap())
}

/// The pairs in a range, written as `key=value`.
async fn scan(txn: &Txn, from: &str, to: &str) -> Vec<String> {
    let mut pairs = Vec::new();
    let mut scan = txn.scan(from.as_bytes(), to.as_bytes());
    while let Some((key, value)) = scan.next().await.unwrap() {
        pairs.push(String::from_utf8([key, b"=".to_vec(), value].concat()).unwrap());
    }
    pairs
}

#[tokio::test]
async fn a_transaction_sees_its_snapshot_and_its_own_writes() {
    let (_dir, kv) = open().await;
    put(&kv, &[("a", "1"), ("b", "1"), ("c", "1"), ("d", "1")]).await;
    kv.flush().await.unwrap();

    let mut txn = kv.begin();
    put(&kv, &[("a", "2"), ("e", "2")]).await;
    kv.compact().await.unwrap();
    put(&kv, &[("b", "3")]).await;

    assert_eq!(scan(&txn, "a", "z").await, ["a=1", "b=1", "c=1", "d=1"]);
    txn.put(b"bb", b"mine");
    txn.put(b"c", b"mine");
    txn.delete(b"d");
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

    let after = scan(&kv.begin(), "a", "z").await;
    assert_eq!(
        after,
        ["a=2", "b=3", "c=1", "d=1", "e=2"],
        "dropping discards"
    );
}

/// Whether a transaction that runs `body` conflicts with an overlapping commit to `b`.
async fn conflicts(body: impl AsyncFnOnce(&mut Txn)) -> bool {
    let (_dir, kv) = open().await;
    put(&kv, &[("a", "1"), ("b", "1"), ("c", "1")]).await;
    let mut txn = kv.begin();
    body(&mut txn).await;
    txn.put(b"x", b"");
    put(&kv, &[("b", "2")]).await;

    let conflicted = match txn.commit().await {
        Ok(()) => false,
        Err(Error::Conflict) => true,
        Err(other) => panic!("{other}"),
    };
    let written = get(&kv.begin(), "x").await.is_some();
    assert_eq!(written, !conflicted, "a conflict applies nothing");
    conflicted
}

#[tokio::test]
async fn commits_conflict_exactly_when_they_overlap() {
    assert!(conflicts(async |txn| drop(get(txn, "b").await)).await);
    assert!(conflicts(async |txn| drop(scan(txn, "a", "c").await)).await);
    assert!(conflicts(async |txn| txn.put(b"b", b"mine")).await);
    assert!(conflicts(async |txn| txn.delete(b"b")).await);

    assert!(!conflicts(async |_| ()).await);
    assert!(!conflicts(async |txn| drop(get(txn, "a").await)).await);
    assert!(!conflicts(async |txn| drop(scan(txn, "a", "b").await)).await);
    assert!(!conflicts(async |txn| txn.put(b"c", b"mine")).await);
}

#[tokio::test]
async fn a_key_that_appears_in_a_scanned_range_is_a_conflict() {
    let (_dir, kv) = open().await;
    let mut txn = kv.begin();
    assert!(scan(&txn, "a", "z").await.is_empty());
    txn.put(b"count", b"0");
    put(&kv, &[("new", "1")]).await;
    assert!(matches!(txn.commit().await, Err(Error::Conflict)));
}

#[tokio::test]
async fn a_transaction_that_only_reads_always_commits() {
    let (_dir, kv) = open().await;
    put(&kv, &[("a", "1")]).await;
    let txn = kv.begin();
    assert_eq!(get(&txn, "a").await.as_deref(), Some("1"));
    put(&kv, &[("a", "2")]).await;
    txn.commit().await.unwrap();
}

#[tokio::test]
async fn flushed_commits_survive_reopening() {
    let dir = tempdir().unwrap();
    let kv = Kv::open(dir.path()).await.unwrap();
    put(&kv, &[("a", "1"), ("b", "1")]).await;
    kv.flush().await.unwrap();
    let mut txn = kv.begin();
    txn.delete(b"a");
    txn.commit().await.unwrap();
    kv.flush().await.unwrap();
    put(&kv, &[("c", "never flushed")]).await;
    drop(kv);

    let kv = Kv::open(dir.path()).await.unwrap();
    assert_eq!(scan(&kv.begin(), "a", "z").await, ["b=1"]);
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
async fn reopen(dir: &TempDir) -> Kv {
    loop {
        match Kv::open(dir.path()).await {
            Err(Error::Store(grom_store::Error::Locked(_))) => tokio::task::yield_now().await,
            other => return other.unwrap(),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_flush_still_finishes() {
    let (dir, kv) = open().await;
    put(&kv, &[("a", "1")]).await;
    assert!(!cancel_after(1, kv.flush()).await);
    drop(kv);
    assert_eq!(scan(&reopen(&dir).await.begin(), "a", "z").await, ["a=1"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_a_flush_or_compaction_loses_nothing() {
    let (dir, kv) = open().await;
    let mut cancelled = 0;
    for round in 0..40 {
        put(&kv, &[(&format!("{round:02}"), "1")]).await;
        let finished = match round % 2 {
            0 => cancel_after(round % 5 + 1, kv.flush()).await,
            _ => cancel_after(round % 5 + 1, kv.compact()).await,
        };
        cancelled += usize::from(!finished);
        assert_eq!(scan(&kv.begin(), "0", "9").await.len(), round + 1);
    }
    assert!(cancelled > 20, "only {cancelled} were cancelled midway");
    kv.flush().await.unwrap();
    drop(kv);

    let kv = reopen(&dir).await;
    assert_eq!(scan(&kv.begin(), "0", "9").await.len(), 40);
}

const ACCOUNTS: u64 = 10;

async fn total(txn: &Txn) -> i64 {
    let mut total = 0;
    let mut accounts = txn.scan(b"account/", b"account0");
    while let Some((_, balance)) = accounts.next().await.unwrap() {
        total += String::from_utf8(balance).unwrap().parse::<i64>().unwrap();
    }
    total
}

async fn transfer(kv: &Kv, from: u64, to: u64) -> Result<()> {
    let mut txn = kv.begin();
    for (account, change) in [(from, -1), (to, 1)] {
        let key = format!("account/{account}");
        let balance: i64 = get(&txn, &key).await.unwrap().parse().unwrap();
        txn.put(key.as_bytes(), (balance + change).to_string().as_bytes());
    }
    txn.commit().await
}

/// Tasks move money between accounts while others flush, compact and check the total, which any
/// lost update, torn commit or inconsistent snapshot would change.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_transfers_keep_the_total() {
    let (_dir, kv) = open().await;
    let mut txn = kv.begin();
    for account in 0..ACCOUNTS {
        txn.put(format!("account/{account}").as_bytes(), b"100");
    }
    txn.commit().await.unwrap();

    let done = Arc::new(AtomicBool::new(false));
    let writers: Vec<_> = (0..4)
        .map(|writer| {
            let kv = kv.clone();
            tokio::spawn(async move {
                for n in 0..150 {
                    let from = (n * 7 + writer) % ACCOUNTS;
                    let to = (from + 1 + n % (ACCOUNTS - 1)) % ACCOUNTS;
                    while let Err(error) = transfer(&kv, from, to).await {
                        assert!(matches!(error, Error::Conflict), "{error}");
                    }
                }
            })
        })
        .collect();
    let flusher = tokio::spawn({
        let (kv, done) = (kv.clone(), done.clone());
        async move {
            while !done.load(Ordering::Relaxed) {
                kv.flush().await.unwrap();
                kv.compact().await.unwrap();
            }
        }
    });
    let checker = tokio::spawn({
        let (kv, done) = (kv.clone(), done.clone());
        async move {
            while !done.load(Ordering::Relaxed) {
                assert_eq!(total(&kv.begin()).await, 100 * ACCOUNTS as i64);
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
    assert_eq!(total(&kv.begin()).await, 100 * ACCOUNTS as i64);
}
