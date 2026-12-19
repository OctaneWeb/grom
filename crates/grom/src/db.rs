use std::path::PathBuf;

use grom_store::Value;

use crate::{
    Kv, Query, Result, Txn, rows,
    schema::{Catalog, Schema},
};

/// A struct that can be stored as a table: any struct marked [`#[grom::schema]`](macro@crate::schema).
pub trait Table: Schema + Value + 'static {}

impl<T: Schema + Value + 'static> Table for T {}

/// Typed tables over a [`Kv`].
pub struct Db {
    kv: Kv,
    catalog: Catalog,
}

impl Db {
    /// Opens the database in `dir`, creating it if needed.
    pub async fn open(dir: impl Into<PathBuf>) -> Result<Self> {
        Kv::open(dir).await.map(Self::new)
    }

    /// Puts tables on a key-value store that is already open, for example one opened with
    /// [`Kv::open_with`].
    pub fn new(kv: Kv) -> Self {
        Self {
            kv,
            catalog: Catalog::default(),
        }
    }

    /// Makes `T` usable as a table, named after the struct. Do this for every table each time
    /// the database is opened.
    ///
    /// Fails if the table was created with different fields. Nested structs do not have to be
    /// registered unless they are also tables themselves.
    pub async fn register<T: Table>(&mut self) -> Result<()> {
        let mut catalog = self.catalog.clone();
        catalog.register::<T>()?;
        let mut txn = self.begin();
        rows::check_schema::<T>(&mut txn).await?;
        txn.commit().await?;
        self.catalog = catalog;
        Ok(())
    }

    /// The registered tables.
    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    /// Starts a transaction, which is needed for both reading and writing.
    pub fn begin(&self) -> Txn {
        self.kv.begin()
    }

    /// Starts a query on the table of `T`.
    pub fn table<T: Table>(&self) -> Query<T> {
        Query::new(self.catalog.require::<T>())
    }

    /// Adds rows to the table of `T`. There is no primary key, so nothing stops duplicates.
    ///
    /// Each call rewrites the table, so pass many rows at once rather than one at a time.
    pub async fn insert<T: Table>(
        &self,
        txn: &mut Txn,
        rows: impl IntoIterator<Item = T>,
    ) -> Result<()> {
        self.catalog.require::<T>()?;
        rows::append(txn, rows).await
    }

    /// Makes everything committed so far durable. See [`Kv::flush`].
    pub async fn flush(&self) -> Result<()> {
        self.kv.flush().await
    }

    /// Like `flush`, and also reclaims unused space. See [`Kv::compact`].
    pub async fn compact(&self) -> Result<()> {
        self.kv.compact().await
    }
}
