use std::{collections::BTreeMap, ops::Bound, sync::Arc};

use rpds::RedBlackTreeMapSync;

use crate::{
    Record, Result, Shard, Value,
    shard::{Entry, KeyRange, Source},
};

/// Values not yet on disk. `None` marks a removed key that still exists in some shard.
///
/// A persistent map, so a snapshot shares it instead of copying it, and later writes copy only
/// the nodes they touch.
pub(crate) type Memory<V> = RedBlackTreeMapSync<Vec<u8>, Option<Record<V>>>;

/// The contents of a [`Store`](crate::Store) at one moment.
///
/// Cheap to clone and unaffected by later writes, flushes and compactions. It keeps the shards
/// it reads open, so their disk space is freed only once the last snapshot using them is gone.
pub struct Snapshot<V: Value> {
    pub(crate) memory: Memory<V>,
    /// Oldest first.
    pub(crate) shards: Arc<[Arc<Shard>]>,
}

impl<V: Value> Snapshot<V> {
    /// Looks in memory first, then in the shards from newest to oldest.
    pub async fn get(&self, key: impl AsRef<[u8]>) -> Result<Option<Record<V>>> {
        let key = key.as_ref();
        if let Some(record) = self.memory.get(key) {
            return Ok(record.clone());
        }
        for shard in self.shards.iter().rev() {
            if let Some(slot) = shard.slot(key) {
                return match slot {
                    Some(slot) => shard.read(slot).await.map(Some),
                    None => Ok(None),
                };
            }
        }
        Ok(None)
    }

    /// Every key that has a value, in sorted order. Reads only indexes.
    pub fn keys(&self) -> impl Iterator<Item = &[u8]> {
        self.live().into_keys()
    }

    /// The keys from `from` up to but not including `to`, in sorted order. Reads only indexes.
    pub fn keys_between(&self, from: &[u8], to: &[u8]) -> impl Iterator<Item = &[u8]> {
        let live = if from < to {
            self.live_in((Bound::Included(from), Bound::Excluded(to)))
        } else {
            BTreeMap::new()
        };
        live.into_keys()
    }

    pub(crate) fn live(&self) -> BTreeMap<&[u8], Source<'_>> {
        self.live_in((Bound::Unbounded, Bound::Unbounded))
    }

    /// Merges all indexes, letting newer entries replace older ones, and drops removed keys.
    fn live_in(&self, range: KeyRange<'_>) -> BTreeMap<&[u8], Source<'_>> {
        let on_disk = self.shards.iter().flat_map(|shard| {
            shard
                .index_range(range)
                .map(move |(key, slot)| (key, slot.map(|slot| Source::Disk(shard, slot))))
        });
        let in_memory = self.memory.range::<[u8], _>(range).map(memory_entry);

        let mut live = BTreeMap::new();
        for (key, source) in on_disk.chain(in_memory) {
            match source {
                Some(source) => live.insert(key, source),
                None => live.remove(key),
            };
        }
        live
    }
}

pub(crate) fn memory_entry<'a, V: Value>(
    (key, record): (&'a Vec<u8>, &'a Option<Record<V>>),
) -> Entry<'a> {
    let source = record.as_ref().map(|r| Source::Memory(r.as_bytes()));
    (key, source)
}

impl<V: Value> Clone for Snapshot<V> {
    fn clone(&self) -> Self {
        Self {
            memory: self.memory.clone(),
            shards: Arc::clone(&self.shards),
        }
    }
}
