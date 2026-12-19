//! A small key-value file format built on [rkyv](https://docs.rs/rkyv).
//!
//! Writes go to memory first. [`Store::flush`] moves them to disk as new shards, and
//! [`Store::compact`] merges memory and every shard into a fresh, tightly packed set.
//!
//! # On disk
//!
//! A store is a directory:
//!
//! ```text
//! MANIFEST         which shards are live, oldest first
//! 00000000.grom    a shard
//! 00000001.grom    a newer shard, whose keys win over older ones
//! LOCK             held while a store is open
//! ```
//!
//! Every shard starts with its own index, so it can be read without any other file:
//!
//! ```text
//! +----------+------------------------------+---------+-------+-----+-------+
//! | preamble | header: rkyv BTreeMap        | padding | value | ... | value |
//! | 32 bytes | key -> Slot {offset,len,crc} |         |       |     |       |
//! +----------+------------------------------+---------+-------+-----+-------+
//! ```
//!
//! The preamble is a fixed-size rkyv struct holding the header's length and checksum. It has
//! to come first because an rkyv archive is read from its end, so its length must be known.
//! Each value is a separate rkyv archive on a 16-byte boundary.
//!
//! # Example
//!
//! ```
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> grom_store::Result<()> {
//! # let dir = tempfile::tempdir().unwrap();
//! # let path = dir.path();
//! let mut store = grom_store::Store::<String>::open(path).await?;
//! store.put("greeting", &"hello".to_string())?;
//! store.flush().await?;
//!
//! let record = store.get("greeting").await?.unwrap();
//! assert_eq!(record.as_str(), "hello"); // zero-copy, through `ArchivedString`
//! # Ok(())
//! # }
//! ```

mod error;
mod format;
mod record;
mod shard;
mod snapshot;
mod store;

pub use error::{Error, Result};
pub use format::Slot;
pub use record::{Record, Value};
pub use shard::Shard;
pub use snapshot::Snapshot;
pub use store::{Options, Stats, Store};
