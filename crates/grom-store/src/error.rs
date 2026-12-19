use std::path::{Path, PathBuf};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),

    /// A value could not be serialized, or its bytes are not a valid archive of the type.
    #[error("rkyv: {0}")]
    Rkyv(#[from] rkyv::rancor::Error),

    #[error("{} is corrupt: {reason}", path.display())]
    Corrupt { path: PathBuf, reason: &'static str },

    #[error("{} is already open in another store", .0.display())]
    Locked(PathBuf),
}

impl Error {
    pub(crate) fn corrupt(path: &Path, reason: &'static str) -> Self {
        Self::Corrupt {
            path: path.to_owned(),
            reason,
        }
    }
}
