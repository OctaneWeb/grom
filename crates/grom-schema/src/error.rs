pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("`{table}` has no column `{column}`")]
    UnknownColumn { table: &'static str, column: String },

    #[error("column `{column}` is a {ty}, which cannot be compared")]
    NotComparable { column: String, ty: String },

    #[error("column `{column}` is a {ty}, so it cannot be compared to {value}")]
    TypeMismatch {
        column: String,
        ty: String,
        value: String,
    },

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
}
