//! A typed, transactional, embedded database.
//!
//! ```
//! use grom::{Db, columns};
//!
//! #[grom::schema]
//! pub struct Address {
//!     pub country: String,
//! }
//!
//! #[grom::schema(index(address.country))]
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
//! let db = Db::open(path).await?;
//! db.register::<User>().await?;
//!
//! let mut txn = db.begin();
//! let address = Address { country: "US".into() };
//! txn.insert([User { name: "Ada".into(), age: 36, address }])?;
//! txn.commit()?;
//! db.flush().await?; // commits are in memory until this returns
//!
//! let user = columns::<User>();
//! let in_us = user.address.country.eq("US");
//! let users = db.find(in_us.and(user.age.gte(30))).await?;
//! assert_eq!(users[0].name, "Ada");
//!
//! let oldest = db.find_sorted(grom::all(), [user.age.desc()], 1).await?;
//! assert_eq!(oldest[0].name, "Ada");
//! # Ok(())
//! # }
//! ```
//!
//! Columns are fields, not names in strings, so a mistake does not compile:
//!
//! ```compile_fail
//! # #[grom::schema]
//! # pub struct User { pub age: u32 }
//! grom::columns::<User>().agee.eq(3); // no field `agee`
//! ```
//!
//! ```compile_fail
//! # #[grom::schema]
//! # pub struct User { pub age: u32 }
//! grom::columns::<User>().age.eq("3"); // expected `u32`, found `&str`
//! ```
//!
//! # How it works
//!
//! - Each row is a value of its own: the whole struct, nested ones included, in rkyv's format.
//!   [`Db::commit`] puts those bytes in memory, [`Db::flush`] writes them to a file as they are,
//!   and [`Db::compact`] merges all files into one. [`grom_format`] has the functions that read
//!   and write such a file.
//! - All keys are in memory, with where their value is, and values on disk are read when needed.
//! - `#[grom::schema(index(...))]` adds an index on a column. It has an entry for every row,
//!   which leads from the value of the column to the row, or rows, with that value.
//!   [`Db::find`] uses it for every comparison except `ne`, also in combination with `and` and
//!   `or`. Other queries read the whole table.
//! - [`Db::open_read_only`], [`Db::tables`], [`Db::rows`] and [`decode`] are for tools that
//!   show what is in a database without having its structs, such as `grom-inspect`.
//! - There are no primary keys, so rows can be added but not yet changed or removed. Plain keys
//!   and values can, with [`Db::put`] and [`Db::delete`].

mod db;
mod dynamic;
mod error;
mod expr;
mod files;
mod schema;
mod table;

pub use db::Db;
pub use dynamic::{Type, Value, decode};
pub use error::{Error, Result};
pub use expr::{Col, Expr, all};
/// Makes a struct a schema, which can be a table or a field of another schema.
///
/// Derives rkyv's `Archive`, `Serialize` and `Deserialize`, and implements [`Schema`] and
/// [`Column`]. Fields can be integers up to 64 bits, floats, `bool`, `String`, other schemas,
/// and `Option`s and `Vec`s of those. Other attributes are kept, so options like
/// `#[rkyv(derive(Debug))]` can be added below it.
///
/// `#[schema(index(email, address.country))]` asks for an index on each of those columns when
/// the struct is used as a table. It has no effect on tables that only contain the struct.
pub use grom_derive::schema;
#[doc(hidden)]
pub use rkyv;
pub use schema::{Column, Scalar, Schema, columns};
pub use table::{Entry, Found};
