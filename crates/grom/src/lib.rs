//! A typed, transactional database over [`grom_store`] files.
//!
//! ```
//! use grom::{Db, col};
//!
//! #[grom::schema]
//! pub struct Address {
//!     pub country: String,
//! }
//!
//! #[grom::schema]
//! pub struct User {
//!     pub name: String,
//!     pub age: u32,
//!     pub address: Address,
//! }
//!
//! # #[tokio::main]
//! # async fn main() -> grom::Result<()> {
//! # let dir = tempfile::tempdir().unwrap();
//! # let path = dir.path();
//! let mut db = Db::open(path).await?;
//! db.register::<User>().await?;
//!
//! let mut txn = db.begin();
//! let address = Address { country: "US".into() };
//! db.insert(&mut txn, [User { name: "Ada".into(), age: 36, address }]).await?;
//! txn.commit().await?;
//!
//! let users: Vec<User> = db
//!     .table::<User>()
//!     .filter(col("address.country").eq("US").and(col("age").gte(30)))
//!     .order_by("age")
//!     .limit(20)
//!     .fetch(&db.begin())
//!     .await?;
//! assert_eq!(users[0].name, "Ada");
//!
//! db.flush().await?; // commits are in memory until this returns
//! # Ok(())
//! # }
//! ```
//!
//! The layers, from the bottom:
//!
//! - [`grom_store`], the file format, also usable on its own;
//! - [`Kv`] and [`Txn`], transactions over byte keys and values;
//! - [`mod@schema`], which describes structs marked [`#[grom::schema]`](macro@schema);
//! - [`Db`] and [`Query`], which put typed tables on top of that.
//!
//! # How rows are stored
//!
//! There are no primary keys or indexes yet. Each table is a single value under a single key,
//! holding all its rows in insertion order, so every query reads the whole table, every insert
//! rewrites it, and two transactions that insert into the same table conflict. All of that is
//! decided in one private module, `rows`, so that a real key layout can replace it.

mod db;
mod error;
mod kv;
mod query;
mod rows;

pub use db::{Db, Table};
pub use error::{Error, Result};
pub use grom_schema as schema;
pub use grom_schema::schema;
pub use grom_store::Options;
pub use kv::{Kv, Scan, Txn};
pub use query::{Col, Expr, Query, col};
