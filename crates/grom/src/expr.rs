//! Conditions on the columns of a table.

use std::{
    fmt,
    marker::PhantomData,
    ops::{Not, Range},
};

use crate::{
    Scalar, Schema,
    schema::{NOT_NULL, NULL},
};

/// A column of the table `T` that holds a `V`. Found in [`columns`](crate::columns).
pub struct Col<T, V> {
    number: u32,
    /// Only matters when sorting by the column.
    descending: bool,
    _types: PhantomData<fn(&T) -> V>,
}

/// A condition on the rows of the table `T`. Made by comparing a [`Col`], or by [`all`].
#[derive(Clone, Debug)]
pub enum Expr<T> {
    All,
    /// The [encoded](crate::Column::encode) value of the column is in the range.
    In(Col<T, ()>, Range<Vec<u8>>),
    And(Box<Expr<T>>, Box<Expr<T>>),
    Or(Box<Expr<T>>, Box<Expr<T>>),
    Not(Box<Expr<T>>),
}

/// The condition that every row meets.
pub fn all<T>() -> Expr<T> {
    Expr::All
}

/// For a column that is `None`, or nested in a struct that is, `ne` any value is true and the
/// ordering comparisons are false.
impl<T, V: Scalar> Col<T, V> {
    pub fn eq(self, value: V::Literal<'_>) -> Expr<T> {
        let value = encode::<V>(value);
        self.within(value.clone()..after(value))
    }

    pub fn ne(self, value: V::Literal<'_>) -> Expr<T> {
        !self.eq(value)
    }

    pub fn lt(self, value: V::Literal<'_>) -> Expr<T> {
        self.within(vec![NOT_NULL]..encode::<V>(value))
    }

    pub fn lte(self, value: V::Literal<'_>) -> Expr<T> {
        self.within(vec![NOT_NULL]..after(encode::<V>(value)))
    }

    pub fn gt(self, value: V::Literal<'_>) -> Expr<T> {
        self.within(after(encode::<V>(value))..vec![NOT_NULL + 1])
    }

    pub fn gte(self, value: V::Literal<'_>) -> Expr<T> {
        self.within(encode::<V>(value)..vec![NOT_NULL + 1])
    }

    /// True if the column is `None`, or nested in a struct that is.
    pub fn is_null(self) -> Expr<T> {
        self.within(vec![NULL]..vec![NOT_NULL])
    }

    /// For sorting: smallest first, and `None` before everything else.
    pub fn asc(self) -> Col<T, ()> {
        self.untyped(false)
    }

    /// For sorting: largest first, and `None` last.
    pub fn desc(self) -> Col<T, ()> {
        self.untyped(true)
    }

    fn within(self, range: Range<Vec<u8>>) -> Expr<T> {
        Expr::In(self.untyped(false), range)
    }
}

impl<T, V> Col<T, V> {
    pub(crate) fn take(next: &mut u32) -> Self {
        let number = *next;
        *next += 1;
        Self {
            number,
            descending: false,
            _types: PhantomData,
        }
    }

    /// The position of this column among all columns of the table. It stays the same for as long
    /// as the fields do.
    pub fn number(self) -> u32 {
        self.number
    }

    fn untyped(self, descending: bool) -> Col<T, ()> {
        Col {
            number: self.number,
            descending,
            _types: PhantomData,
        }
    }
}

// Not derived, because that would need `T` and `V` to implement them too.
impl<T, V> Clone for Col<T, V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T, V> Copy for Col<T, V> {}

impl<T, V> fmt::Debug for Col<T, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Col({})", self.number)
    }
}

impl<T> Expr<T> {
    pub fn and(self, other: Self) -> Self {
        Self::And(Box::new(self), Box::new(other))
    }

    pub fn or(self, other: Self) -> Self {
        Self::Or(Box::new(self), Box::new(other))
    }
}

impl<T> Not for Expr<T> {
    type Output = Self;

    fn not(self) -> Self {
        Self::Not(Box::new(self))
    }
}

pub(crate) fn matches<T: Schema>(expr: &Expr<T>, row: &T::Archived) -> bool {
    match expr {
        Expr::All => true,
        Expr::In(column, range) => {
            let mut value = Vec::new();
            T::encode(row, column.number, &mut value);
            range.contains(&value)
        }
        Expr::And(a, b) => matches(a, row) && matches(b, row),
        Expr::Or(a, b) => matches(a, row) || matches(b, row),
        Expr::Not(a) => !matches(a, row),
    }
}

/// Bytes that sort the way `order` wants its rows to.
pub(crate) fn sort_key<T: Schema>(order: &[Col<T, ()>], row: &T::Archived) -> Vec<u8> {
    let mut key = Vec::new();
    for column in order {
        let start = key.len();
        T::encode(row, column.number, &mut key);
        if column.descending {
            key[start..].iter_mut().for_each(|byte| *byte = !*byte);
        }
    }
    key
}

fn encode<V: Scalar>(value: V::Literal<'_>) -> Vec<u8> {
    let mut out = Vec::new();
    V::encode_literal(value, &mut out);
    out
}

/// The first bytes after everything that starts with `prefix`, which must not be all 255.
pub(crate) fn after(mut prefix: Vec<u8>) -> Vec<u8> {
    while prefix.pop_if(|last| *last == u8::MAX).is_some() {}
    *prefix.last_mut().expect("the prefix is not all 255") += 1;
    prefix
}
