//! Describes plain Rust structs as table schemas.
//!
//! Put [`#[schema]`](macro@schema) on a struct, and on every struct it contains:
//!
//! ```
//! use grom_schema::{Schema, schema};
//!
//! #[schema(crate = grom_schema)] // just `#[grom::schema]` when using the `grom` crate
//! pub struct Address {
//!     pub country: String,
//! }
//!
//! #[schema(crate = grom_schema)]
//! pub struct User {
//!     pub id: i64,
//!     pub address: Address,
//! }
//!
//! assert_eq!(User::SCHEMA.to_string(), "{ id: i64, address: { country: String } }");
//! ```
//!
//! That makes the struct storable with rkyv and gives it:
//!
//! - [`Schema::SCHEMA`], a description of its fields, available at compile time;
//! - [`Schema::path`], which looks up a column such as `"address.country"`, reports a mistake as
//!   an [`Error`], and then reads that column from archived rows without deserializing them.
//!
//! A [`Catalog`] keeps track of which structs are in use as tables.

mod catalog;
mod column;
mod error;
mod path;
mod scalar;
mod types;

pub use catalog::Catalog;
pub use column::{Column, Schema};
pub use error::{Error, Result};
/// Makes a struct a schema, which can be a table or a field of another schema.
///
/// Derives rkyv's `Archive`, `Serialize` and `Deserialize`, and implements [`Schema`] and
/// [`Column`](trait@Column). Fields can be integers up to 64 bits, floats, `bool`, `String`,
/// other schemas, and `Option`s and `Vec`s of those. Other attributes are kept, so options like
/// `#[rkyv(derive(Debug))]` can be added below it.
pub use grom_schema_derive::schema;
pub use path::Path;
#[doc(hidden)]
pub use rkyv;
pub use scalar::Scalar;
pub use types::{Field, StructType, Type};
