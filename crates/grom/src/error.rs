pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error(transparent)]
    Store(#[from] grom_store::Error),

    #[error(transparent)]
    Schema(#[from] grom_schema::Error),

    /// Something the transaction read or wrote was changed by another commit after it began.
    /// None of its writes were applied. Running it again from `begin` may succeed.
    #[error("the transaction conflicts with a more recent commit")]
    Conflict,
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Store(error.into())
    }
}

impl From<rkyv::rancor::Error> for Error {
    fn from(error: rkyv::rancor::Error) -> Self {
        Self::Store(error.into())
    }
}
