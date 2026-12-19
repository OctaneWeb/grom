use rkyv::{Archive, option::ArchivedOption, string::ArchivedString, vec::ArchivedVec};

use crate::{Path, Result, Scalar, StructType, Type};

/// A type that can be a field of a [`Schema`].
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be a field of a schema",
    note = "if it is a struct, put `#[schema]` on it too"
)]
pub trait Column: Archive {
    const TYPE: Type;

    /// Follows `path`, a field index for each level of nesting, to a scalar inside `archived`.
    ///
    /// # Panics
    ///
    /// If `path` does not lead to a scalar. [`Schema::path`] only makes paths that do.
    fn scalar<'a>(archived: &'a Self::Archived, path: &[usize]) -> Scalar<'a>;
}

/// A struct that can be a table. Implemented by [`#[schema]`](macro@crate::schema).
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a schema",
    note = "put `#[schema]` on the struct"
)]
pub trait Schema: Column {
    const SCHEMA: StructType;

    /// Looks up a column by its dotted path, for example `"address.country"`.
    fn path(path: &str) -> Result<Path<Self>>
    where
        Self: Sized,
    {
        Path::resolve(path)
    }
}

macro_rules! numbers {
    ($($ty:ident => $type:expr, $variant:ident;)+) => {$(
        impl Column for $ty {
            const TYPE: Type = $type;

            fn scalar<'a>(archived: &'a Self::Archived, _: &[usize]) -> Scalar<'a> {
                Scalar::$variant(<$ty>::from(*archived).into())
            }
        }
    )+};
}

numbers! {
    bool => Type::Bool, Bool;
    i8 => Type::Int("i8"), Int;
    i16 => Type::Int("i16"), Int;
    i32 => Type::Int("i32"), Int;
    i64 => Type::Int("i64"), Int;
    u8 => Type::Int("u8"), Int;
    u16 => Type::Int("u16"), Int;
    u32 => Type::Int("u32"), Int;
    u64 => Type::Int("u64"), Int;
    f32 => Type::F32, Float;
    f64 => Type::F64, Float;
}

impl Column for String {
    const TYPE: Type = Type::String;

    fn scalar<'a>(archived: &'a ArchivedString, _: &[usize]) -> Scalar<'a> {
        Scalar::String(archived.as_str().into())
    }
}

impl<T: Column> Column for Option<T> {
    const TYPE: Type = Type::Option(&T::TYPE);

    fn scalar<'a>(archived: &'a ArchivedOption<T::Archived>, path: &[usize]) -> Scalar<'a> {
        match archived {
            ArchivedOption::Some(value) => T::scalar(value, path),
            ArchivedOption::None => Scalar::Null,
        }
    }
}

impl<T: Column> Column for Vec<T> {
    const TYPE: Type = Type::List(&T::TYPE);

    fn scalar<'a>(_: &'a ArchivedVec<T::Archived>, _: &[usize]) -> Scalar<'a> {
        unreachable!("a path never leads to or through a list")
    }
}
