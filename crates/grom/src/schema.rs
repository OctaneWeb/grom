//! What `#[schema]` implements, and the types that a field can have.

use rkyv::{
    Archive, Deserialize, Serialize,
    api::high::{HighDeserializer, HighSerializer, HighValidator},
    bytecheck::CheckBytes,
    option::ArchivedOption,
    rancor,
    ser::allocator::ArenaHandle,
    string::ArchivedString,
    util::AlignedVec,
    vec::ArchivedVec,
};

use crate::Col;

/// A struct that can be a table. Implemented by [`#[grom::schema]`](macro@crate::schema).
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a schema",
    note = "put `#[grom::schema]` on the struct"
)]
pub trait Schema:
    Column<
        Archived: for<'a> CheckBytes<HighValidator<'a, rancor::Error>>
                      + Deserialize<Self, HighDeserializer<rancor::Error>>,
    > + for<'a> Serialize<HighSerializer<AlignedVec, ArenaHandle<'a>, rancor::Error>>
    + Sized
    + Send
    + 'static
{
    /// The name of the struct, which is also the name of the table.
    const NAME: &'static str;

    /// The numbers of the columns listed in `#[schema(index(...))]`.
    fn indexes() -> Vec<u32>;
}

/// The columns of the table `T`, under the same names as the fields of the struct.
///
/// Comparing one gives an [`Expr`](crate::Expr), as in `columns::<User>().age.gte(30)`.
pub fn columns<T: Schema>() -> T::Columns<T> {
    T::columns_from(&mut 0)
}

/// A type that can be a field of a [`Schema`].
///
/// The scalars in a table are its columns, and are numbered in the order they are declared,
/// counting the ones in nested structs but not the ones in lists.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be a field of a schema",
    note = "if it is a struct, put `#[grom::schema]` on it too"
)]
pub trait Column: Archive {
    /// How many columns the type takes up.
    const WIDTH: u32;

    /// What [`columns`] gives for a field of this type: a [`Col`] for a scalar, and a struct
    /// with the same field names for a struct. An `Option` is the same as what is in it. Lists
    /// cannot be compared, so for them it is `()`.
    type Columns<T>;

    /// Makes the columns of this type, taking their numbers from `next`.
    fn columns_from<T>(next: &mut u32) -> Self::Columns<T>;

    /// Writes out the type, including the fields of structs. Types that are described the same
    /// are stored the same.
    fn describe() -> String;

    /// Appends the value of a column to `out` in an encoding that sorts like the values do, and
    /// of which none is the start of another. `column` counts from the first one of this type.
    ///
    /// # Panics
    ///
    /// If `column` is not less than `WIDTH`.
    fn encode(archived: &Self::Archived, column: u32, out: &mut Vec<u8>);
}

/// A type that a column can have.
pub trait Scalar: Column {
    /// What to pass to the comparisons: `&str` for a `String`, and otherwise the type itself.
    type Literal<'a>;

    fn encode_literal(value: Self::Literal<'_>, out: &mut Vec<u8>);
}

/// What the encoding of a column starts with, so that nulls come first.
pub(crate) const NULL: u8 = 0;
pub(crate) const NOT_NULL: u8 = 1;

macro_rules! scalars {
    ($($ty:ident: $literal:ty, |$archived:ident| $read:expr, |$value:ident| $encoding:expr;)+) => {$(
        impl Column for $ty {
            const WIDTH: u32 = 1;
            type Columns<T> = Col<T, Self>;

            fn columns_from<T>(next: &mut u32) -> Col<T, Self> {
                Col::take(next)
            }

            fn describe() -> String {
                stringify!($ty).into()
            }

            fn encode($archived: &Self::Archived, _: u32, out: &mut Vec<u8>) {
                Self::encode_literal($read, out);
            }
        }

        impl Scalar for $ty {
            type Literal<'a> = $literal;

            fn encode_literal($value: Self::Literal<'_>, out: &mut Vec<u8>) {
                out.push(NOT_NULL);
                out.extend($encoding);
            }
        }
    )+};
}

macro_rules! integers {
    ($($ty:ident)+) => {
        // For signed ones this flips the sign bit, which puts negative numbers first.
        scalars! { $($ty: $ty, |n| <$ty>::from(*n), |n| (n ^ <$ty>::MIN).to_be_bytes();)+ }
    };
}

integers! { i8 i16 i32 i64 u8 u16 u32 u64 }

scalars! {
    bool: bool, |value| *value, |value| [u8::from(value)];
    // Adding zero turns -0.0 into 0.0. Then this flips the sign bit as for integers, but a larger
    // negative float has to come earlier, so for those it flips every bit.
    f32: f32, |n| n.to_native(), |n| {
        let n = n + 0.0;
        (n.to_bits() ^ if n.is_sign_negative() { u32::MAX } else { 1 << 31 }).to_be_bytes()
    };
    f64: f64, |n| n.to_native(), |n| {
        let n = n + 0.0;
        (n.to_bits() ^ if n.is_sign_negative() { u64::MAX } else { 1 << 63 }).to_be_bytes()
    };
    String: &'a str, |text| ArchivedString::as_str(text), |text| {
        // Ends with 0 1, which sorts before any continuation. A 0 in the text becomes 0 255 to
        // tell it apart from the end.
        let escaped = text.bytes().flat_map(|byte| [Some(byte), (byte == 0).then_some(255)]);
        escaped.flatten().chain([0, 1])
    };
}

impl<C: Column> Column for Option<C> {
    const WIDTH: u32 = C::WIDTH;
    type Columns<T> = C::Columns<T>;

    fn columns_from<T>(next: &mut u32) -> C::Columns<T> {
        C::columns_from(next)
    }

    fn describe() -> String {
        format!("Option<{}>", C::describe())
    }

    fn encode(archived: &ArchivedOption<C::Archived>, column: u32, out: &mut Vec<u8>) {
        match archived {
            ArchivedOption::Some(value) => C::encode(value, column, out),
            ArchivedOption::None => out.push(NULL),
        }
    }
}

impl<C: Column> Column for Vec<C> {
    const WIDTH: u32 = 0;
    type Columns<T> = ();

    fn columns_from<T>(_: &mut u32) {}

    fn describe() -> String {
        format!("Vec<{}>", C::describe())
    }

    fn encode(_: &ArchivedVec<C::Archived>, _: u32, _: &mut Vec<u8>) {
        unreachable!("a list has no columns")
    }
}
