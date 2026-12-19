//! Where tables live in the key-value store.
//!
//! This is the only module that knows about keys. For now each table is one value under one key,
//! which avoids deciding what identifies a row. Introducing primary keys or indexes means
//! changing `load` and `append`, and the queries that could use them.

use grom_store::Record;
use rkyv::util::AlignedVec;

use crate::{Result, Table, Txn, schema};

/// The text of the schema that the table's rows were written with.
fn schema_key<T: Table>() -> Vec<u8> {
    format!("grom/schema/{}", T::SCHEMA.name).into_bytes()
}

/// All rows of the table, as an archived `Vec<T>` in insertion order.
fn rows_key<T: Table>() -> Vec<u8> {
    format!("grom/rows/{}", T::SCHEMA.name).into_bytes()
}

/// Saves the schema of `T` if the table is new, and otherwise checks that it has not changed,
/// because rows written with another schema would be misread.
pub(crate) async fn check_schema<T: Table>(txn: &mut Txn) -> Result<()> {
    let key = schema_key::<T>();
    let current = T::SCHEMA.to_string();
    match txn.get(&key).await? {
        None => txn.put(&key, current.as_bytes()),
        Some(stored) if stored == current.as_bytes() => {}
        Some(stored) => {
            return Err(schema::Error::Changed {
                table: T::SCHEMA.name,
                stored: String::from_utf8_lossy(&stored).into_owned(),
                current,
            }
            .into());
        }
    }
    Ok(())
}

/// Reads the table without deserializing it. `None` if nothing was ever inserted.
pub(crate) async fn load<T: Table>(txn: &Txn) -> Result<Option<Record<Vec<T>>>> {
    let Some(value) = txn.get(&rows_key::<T>()).await? else {
        return Ok(None);
    };
    let mut bytes = AlignedVec::with_capacity(value.len());
    bytes.extend_from_slice(&value);
    Ok(Some(Record::from_bytes(bytes)?))
}

pub(crate) async fn append<T: Table>(
    txn: &mut Txn,
    new: impl IntoIterator<Item = T>,
) -> Result<()> {
    let mut rows = match load::<T>(txn).await? {
        Some(rows) => rows.deserialize()?,
        None => Vec::new(),
    };
    rows.extend(new);
    txn.put(&rows_key::<T>(), Record::from_value(&rows)?.as_bytes());
    Ok(())
}
