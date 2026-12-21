//! Tables of structs, kept as keys and values:
//!
//! ```text
//! grom/schema/User/                          how the struct was described
//! grom/indexes/User/{column}                 empty; there is an index on this column
//! grom/rows/User/{row id}                    a row: the whole struct, archived
//! grom/index/User/{column}{value}{row id}    empty; this row has this value
//! ```
//!
//! Numbers are big-endian, so rows are in insertion order. Values are
//! [encoded](crate::Column::encode) to sort like the values themselves, so the rows with one
//! value, or a range of them, are next to each other.

use std::{
    any::TypeId,
    collections::BTreeSet,
    ops::{
        Bound::{Excluded, Included, Unbounded},
        Range,
    },
    path::PathBuf,
    sync::Arc,
};

use rkyv::{rancor, util::AlignedVec};

use crate::{
    Col, Db, Error, Expr, Result, Schema, Type,
    db::{KeyRange, Txn, blocking},
    expr::{after, matches, sort_key},
    files::{self, Stored},
};

impl Db {
    /// Makes `T` usable as a table, named after the struct. Do this for every table each time
    /// the database is opened.
    ///
    /// Fails if the table was created with different fields. Its indexes may have changed, which
    /// reads the whole table once to build the new ones. Nested structs do not have to be
    /// registered unless they are also tables themselves.
    pub async fn register<T: Schema>(&self) -> Result<()> {
        let shared = Arc::clone(&self.shared);
        blocking(move || {
            let registered = shared.state().tables.get(T::NAME).copied();
            if registered.is_some_and(|other| other != TypeId::of::<T>()) {
                return Err(Error::NameTaken(T::NAME));
            }

            debug_assert_eq!(
                Type::parse(&T::describe()).map(|ty| ty.layout().0),
                Some(size_of::<T::Archived>()),
                "`grom::decode` would misread `{}`",
                T::NAME,
            );
            let mut txn = shared.begin();
            check_schema::<T>(&mut txn)?;
            update_indexes::<T>(&mut txn)?;
            let last_row = rows(&txn, T::NAME).last().map(|(id, _)| *id);
            shared.commit(txn)?;

            let mut state = shared.state();
            state.next_row_id = state.next_row_id.max(last_row.map_or(0, |id| id + 1));
            state.tables.insert(T::NAME, TypeId::of::<T>());
            Ok(())
        })
        .await
    }

    /// Adds rows to the table of `T`. There is no primary key, so nothing stops duplicates.
    ///
    /// Each row is serialized as a whole. Inserts do not conflict with each other.
    pub fn insert<T: Schema>(&mut self, rows: impl IntoIterator<Item = T>) -> Result<()> {
        self.require::<T>()?;
        let rows: Vec<T> = rows.into_iter().collect();
        let first_id = {
            // Not part of the transaction, or else every two inserts would conflict.
            let mut state = self.shared.state();
            let first_id = state.next_row_id;
            state.next_row_id += rows.len() as u64;
            first_id
        };
        self.write(|txn| {
            let indexes = indexes(txn, T::NAME);
            let mut changes = Vec::new();
            for (id, row) in (first_id..).zip(&rows) {
                let bytes = rkyv::to_bytes::<rancor::Error>(row)?;
                for &column in &indexes {
                    changes.push((index_key::<T>(column, &bytes, id)?, AlignedVec::new()));
                }
                changes.push((key("rows", T::NAME, &id.to_be_bytes()), bytes));
            }
            // Only now, so that an error leaves the transaction as it was.
            for (key, value) in changes {
                txn.set(key, Some(value));
            }
            Ok(())
        })
    }

    /// Returns the rows that match `filter`, in insertion order.
    ///
    /// Reads only the ones that the indexes cannot rule out, and deserializes only the result.
    pub async fn find<T: Schema>(&self, filter: Expr<T>) -> Result<Vec<T>> {
        self.find_sorted(filter, [], usize::MAX).await
    }

    /// Like [`find`](Self::find), but sorts by the columns in `order`, where later ones break
    /// ties, and returns at most `limit` rows. Without an order, it stops reading once it has
    /// that many.
    pub async fn find_sorted<T: Schema>(
        &self,
        filter: Expr<T>,
        order: impl IntoIterator<Item = Col<T, ()>>,
        limit: usize,
    ) -> Result<Vec<T>> {
        self.require::<T>()?;
        let order: Vec<_> = order.into_iter().collect();
        let candidates = self.read(|txn| candidates(txn, &filter));
        blocking(move || {
            let mut found = Vec::new();
            for value in candidates {
                if order.is_empty() && found.len() == limit {
                    break;
                }
                let bytes = files::read(&value)?;
                let row = access::<T>(&bytes)?;
                if matches(&filter, row) {
                    found.push((sort_key(&order, row), bytes));
                }
            }
            found.sort_by(|(a, _), (b, _)| a.cmp(b));
            found.truncate(limit);
            let rows = found.iter().map(|(_, bytes)| rkyv::from_bytes(bytes));
            Ok(rows.collect::<Result<_, rancor::Error>>()?)
        })
        .await
    }

    /// The tables, by name, with the description of their structs. Read [`Type::parse`] for
    /// what it means, and [`rows`](Self::rows) for their contents.
    pub async fn tables(&self) -> Result<Vec<(String, String)>> {
        let (start, end) = prefixed(key("schema", "", &[]).split_last().unwrap().1.to_vec());
        let found =
            self.read(|txn| page(txn, (Included(start.clone()), Excluded(end)), 0..usize::MAX).1);
        let tables = blocking(move || read_all(found)).await?;
        let tables = tables.into_iter().map(|(key, schema, _)| {
            let name = key[start.len()..key.len() - 1].to_vec();
            let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
            (text(name), text(schema))
        });
        Ok(tables.collect())
    }

    /// Reads a part of the rows of a table, in insertion order, without knowing its struct.
    /// Returns how many rows there are, and the id, the bytes and the location of each row in
    /// `part`, which [`files`](Self::files) explains. Read the bytes with [`decode`].
    ///
    /// [`decode`]: crate::decode
    pub async fn rows(&self, table: &str, part: Range<usize>) -> Result<(usize, Vec<Found>)> {
        let (start, end) = prefixed(key("rows", table, &[]));
        let (total, found) = self.read(|txn| page(txn, (Included(start), Excluded(end)), part));
        let found = blocking(move || read_all(found)).await?;
        let rows = found
            .into_iter()
            .map(|(key, bytes, at)| (row_id(&key), bytes, at));
        Ok((total, rows.collect()))
    }

    /// Like [`rows`](Self::rows), but for every key of the database, including the ones that
    /// tables are made of.
    pub async fn entries(&self, part: Range<usize>) -> Result<(usize, Vec<Entry>)> {
        let (total, found) = self.read(|txn| page(txn, (Unbounded, Unbounded), part));
        Ok((total, blocking(move || read_all(found)).await?))
    }

    fn require<T: Schema>(&self) -> Result<()> {
        match self.shared.state().tables.get(T::NAME) {
            Some(registered) if *registered == TypeId::of::<T>() => Ok(()),
            _ => Err(Error::NotRegistered(T::NAME)),
        }
    }
}

/// Saves how `T` is described if the table is new, and otherwise checks that it has not changed,
/// because rows written with another schema would be misread.
fn check_schema<T: Schema>(txn: &mut Txn) -> Result<()> {
    let (start, end) = prefixed(key("schema", T::NAME, &[]));
    let current = T::describe();
    if let Some((_, stored)) = txn.range((Included(start.clone()), Excluded(end))).first() {
        let stored = files::read(stored)?;
        if stored.as_slice() != current.as_bytes() {
            return Err(Error::Changed {
                table: T::NAME,
                stored: String::from_utf8_lossy(&stored).into_owned(),
                current,
            });
        }
        return Ok(());
    }
    let mut bytes = AlignedVec::new();
    bytes.extend_from_slice(current.as_bytes());
    txn.set(start, Some(bytes));
    Ok(())
}

/// Builds and removes indexes to match `T::indexes`.
fn update_indexes<T: Schema>(txn: &mut Txn) -> Result<()> {
    let built = indexes(txn, T::NAME);
    let wanted = BTreeSet::from_iter(T::indexes());
    for column in &built - &wanted {
        let (start, end) = prefixed(key("index", T::NAME, &column.to_be_bytes()));
        let entries = txn.range((Included(start), Excluded(end))).into_iter();
        let entries: Vec<_> = entries.map(|(key, _)| key.clone()).collect();
        for key in entries {
            txn.set(key, None);
        }
        txn.set(key("indexes", T::NAME, &column.to_be_bytes()), None);
    }

    let missing = &wanted - &built;
    if missing.is_empty() {
        return Ok(());
    }
    for (id, value) in rows(txn, T::NAME) {
        let bytes = files::read(&value)?;
        for &column in &missing {
            let key = index_key::<T>(column, &bytes, id)?;
            txn.set(key, Some(AlignedVec::new()));
        }
    }
    for column in missing {
        let key = key("indexes", T::NAME, &column.to_be_bytes());
        txn.set(key, Some(AlignedVec::new()));
    }
    Ok(())
}

/// A row found by [`Db::rows`]: its id, its bytes, and the file and offset where it is.
pub type Found = (u64, Vec<u8>, Option<(PathBuf, u64)>);

/// A key found by [`Db::entries`], with its value and where that is.
pub type Entry = (Vec<u8>, Vec<u8>, Option<(PathBuf, u64)>);

/// How many keys `range` has, and the ones at the positions in `part`.
fn page(txn: &Txn, range: KeyRange, part: Range<usize>) -> (usize, Vec<(Vec<u8>, Stored)>) {
    let all = txn.range(range);
    let part = part.start.min(all.len())..part.end.min(all.len());
    let found = all[part]
        .iter()
        .map(|(key, value)| ((*key).clone(), (*value).clone()));
    (all.len(), found.collect())
}

fn read_all(found: Vec<(Vec<u8>, Stored)>) -> Result<Vec<Entry>> {
    let found = found.into_iter().map(|(key, value)| {
        let bytes = files::read(&value)?.to_vec();
        Ok((key, bytes, files::location(&value)))
    });
    found.collect()
}

/// The columns that have an index, as far as this transaction can see.
///
/// Everything goes by this rather than by `T::indexes`, so that a transaction from before an
/// index was built does not rely on it, and conflicts if it inserts rows that would be missing.
fn indexes(txn: &Txn, table: &str) -> BTreeSet<u32> {
    let (start, end) = prefixed(key("indexes", table, &[]));
    let keys = txn.range((Included(start), Excluded(end))).into_iter();
    keys.map(|(key, _)| u32::from_be_bytes(*key.last_chunk().expect("ends with a column")))
        .collect()
}

/// The ids and values of all rows.
fn rows(txn: &Txn, table: &str) -> Vec<(u64, Stored)> {
    let (start, end) = prefixed(key("rows", table, &[]));
    let rows = txn.range((Included(start), Excluded(end))).into_iter();
    rows.map(|(key, value)| (row_id(key), value.clone()))
        .collect()
}

/// The rows that may match `filter`, in insertion order. Leaves out the ones that indexes can
/// rule out, but the rest still have to be checked.
fn candidates<T: Schema>(txn: &Txn, filter: &Expr<T>) -> Vec<Stored> {
    let rows_of = |id: u64| {
        let (start, end) = prefixed(key("rows", T::NAME, &id.to_be_bytes()));
        txn.range((Included(start), Excluded(end)))
    };
    match matching_ids(txn, &indexes(txn, T::NAME), filter) {
        Some(ids) => {
            let rows = ids.into_iter().flat_map(rows_of);
            rows.map(|(_, value)| value.clone()).collect()
        }
        None => {
            let rows = rows(txn, T::NAME).into_iter();
            rows.map(|(_, value)| value).collect()
        }
    }
}

/// Looks up the ids of the rows that match `filter`, and possibly some that do not. `None` if
/// that would take an index that does not exist.
fn matching_ids<T: Schema>(
    txn: &Txn,
    indexes: &BTreeSet<u32>,
    filter: &Expr<T>,
) -> Option<BTreeSet<u64>> {
    let ids = |filter| matching_ids(txn, indexes, filter);
    match filter {
        Expr::In(column, range) if indexes.contains(&column.number()) => {
            let index = key("index", T::NAME, &column.number().to_be_bytes());
            let from = [&index[..], &range.start].concat();
            let to = [&index[..], &range.end].concat();
            let entries = txn.range((Included(from), Excluded(to))).into_iter();
            Some(entries.map(|(key, _)| row_id(key)).collect())
        }
        Expr::All | Expr::In(..) | Expr::Not(_) => None,
        Expr::And(a, b) => match (ids(a), ids(b)) {
            (Some(a), Some(b)) => Some(&a & &b),
            (a, b) => a.or(b),
        },
        Expr::Or(a, b) => Some(&ids(a)? | &ids(b)?),
    }
}

fn access<T: Schema>(row: &[u8]) -> Result<&T::Archived> {
    Ok(rkyv::access::<T::Archived, rancor::Error>(row)?)
}

fn key(kind: &str, table: &str, rest: &[u8]) -> Vec<u8> {
    let mut key = format!("grom/{kind}/{table}/").into_bytes();
    key.extend(rest);
    key
}

fn index_key<T: Schema>(column: u32, row: &[u8], id: u64) -> Result<Vec<u8>> {
    let mut key = key("index", T::NAME, &column.to_be_bytes());
    T::encode(access::<T>(row)?, column, &mut key);
    key.extend(id.to_be_bytes());
    Ok(key)
}

/// The row id at the end of a row's key or an index entry's.
fn row_id(key: &[u8]) -> u64 {
    u64::from_be_bytes(*key.last_chunk().expect("ends with a row id"))
}

/// The range of all keys that start with `prefix`.
fn prefixed(prefix: Vec<u8>) -> (Vec<u8>, Vec<u8>) {
    (prefix.clone(), after(prefix))
}
