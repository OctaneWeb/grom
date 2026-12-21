use std::{io, path::PathBuf};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Reading or writing failed, or what was read is damaged.
    #[error("{}: {source}", path.display())]
    File { path: PathBuf, source: io::Error },

    #[error("{} is already open", .0.display())]
    Locked(PathBuf),

    #[error("rkyv: {0}")]
    Rkyv(#[from] rkyv::rancor::Error),

    #[error("`{0}` is not registered")]
    NotRegistered(&'static str),

    #[error("another struct is already registered as `{0}`")]
    NameTaken(&'static str),

    #[error("`{table}` was stored as {stored} but is now {current}")]
    Changed {
        table: &'static str,
        stored: String,
        current: String,
    },

    /// A row is not what its table's description says. Only [`decode`](crate::decode) can tell.
    #[error("the row does not match the description of its table")]
    Mismatch,

    /// The database was opened with [`Db::open_read_only`](crate::Db::open_read_only).
    #[error("the database was opened read-only")]
    ReadOnly,

    /// Something the transaction read or wrote was changed by another commit after it began.
    /// None of its writes were applied. Running it again from `begin` may succeed.
    #[error("the transaction conflicts with a more recent commit")]
    Conflict,
}
