use std::{cmp::Ordering, marker::PhantomData, ops::Not};

use rkyv::{Archive, rancor};

use crate::{
    Result, Table, Txn, rows,
    schema::{self, Path, Scalar},
};

/// Names a column by its dotted path, for use in [`Query::filter`].
pub fn col(path: impl Into<String>) -> Col {
    Col { path: path.into() }
}

/// A column to compare. Made by [`col`].
#[derive(Clone, Debug)]
pub struct Col {
    path: String,
}

/// A condition on a row. Column names and types are checked when the query is fetched.
#[derive(Clone, Debug)]
pub struct Expr(Node);

#[derive(Clone, Debug)]
enum Node {
    Compare(String, Op, Scalar<'static>),
    And(Box<Node>, Box<Node>),
    Or(Box<Node>, Box<Node>),
    Not(Box<Node>),
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Eq,
    Ne,
    Lt,
    Lte,
    Gt,
    Gte,
}

/// For a column that is `None`, or nested in a struct that is, `ne` any value is true and the
/// ordering comparisons are false.
impl Col {
    pub fn eq(self, value: impl Into<Scalar<'static>>) -> Expr {
        self.compare(Op::Eq, value)
    }

    pub fn ne(self, value: impl Into<Scalar<'static>>) -> Expr {
        self.compare(Op::Ne, value)
    }

    pub fn lt(self, value: impl Into<Scalar<'static>>) -> Expr {
        self.compare(Op::Lt, value)
    }

    pub fn lte(self, value: impl Into<Scalar<'static>>) -> Expr {
        self.compare(Op::Lte, value)
    }

    pub fn gt(self, value: impl Into<Scalar<'static>>) -> Expr {
        self.compare(Op::Gt, value)
    }

    pub fn gte(self, value: impl Into<Scalar<'static>>) -> Expr {
        self.compare(Op::Gte, value)
    }

    /// True if the column is `None`, or nested in a struct that is.
    pub fn is_null(self) -> Expr {
        self.compare(Op::Eq, Scalar::Null)
    }

    fn compare(self, op: Op, value: impl Into<Scalar<'static>>) -> Expr {
        Expr(Node::Compare(self.path, op, value.into()))
    }
}

impl Expr {
    pub fn and(self, other: Self) -> Self {
        Self(Node::And(Box::new(self.0), Box::new(other.0)))
    }

    pub fn or(self, other: Self) -> Self {
        Self(Node::Or(Box::new(self.0), Box::new(other.0)))
    }
}

impl Not for Expr {
    type Output = Self;

    fn not(self) -> Self {
        Self(Node::Not(Box::new(self.0)))
    }
}

impl Op {
    fn holds(self, column: &Scalar<'_>, value: &Scalar<'_>) -> bool {
        let ordering = column.cmp(value);
        let has_null = matches!(column, Scalar::Null) || matches!(value, Scalar::Null);
        match self {
            Self::Eq => ordering.is_eq(),
            Self::Ne => ordering.is_ne(),
            Self::Lt => !has_null && ordering.is_lt(),
            Self::Lte => !has_null && ordering.is_le(),
            Self::Gt => !has_null && ordering.is_gt(),
            Self::Gte => !has_null && ordering.is_ge(),
        }
    }
}

type Predicate<T> = Box<dyn Fn(&<T as Archive>::Archived) -> bool + Send>;

impl Node {
    /// Checks every column against the schema of `T`, so that evaluating a row cannot fail.
    fn bind<T: Table>(self) -> schema::Result<Predicate<T>> {
        Ok(match self {
            Self::Compare(path, op, value) => {
                let path = T::path(&path)?;
                let value = path.check(value)?;
                Box::new(move |row| op.holds(&path.read(row), &value))
            }
            Self::And(a, b) => {
                let (a, b) = (a.bind::<T>()?, b.bind::<T>()?);
                Box::new(move |row| a(row) && b(row))
            }
            Self::Or(a, b) => {
                let (a, b) = (a.bind::<T>()?, b.bind::<T>()?);
                Box::new(move |row| a(row) || b(row))
            }
            Self::Not(a) => {
                let a = a.bind::<T>()?;
                Box::new(move |row| !a(row))
            }
        })
    }
}

/// A query on one table. Made by [`Db::table`](crate::Db::table).
///
/// Mistakes such as an unregistered table or an unknown column are reported by
/// [`fetch`](Self::fetch), even if the table is empty.
#[derive(Clone, Debug)]
#[must_use = "a query does nothing until it is fetched"]
pub struct Query<T> {
    registered: schema::Result<()>,
    filter: Option<Node>,
    /// Column paths, and whether each is descending.
    order: Vec<(String, bool)>,
    limit: Option<usize>,
    _table: PhantomData<fn() -> T>,
}

impl<T: Table> Query<T> {
    pub(crate) fn new(registered: schema::Result<()>) -> Self {
        Self {
            registered,
            filter: None,
            order: Vec::new(),
            limit: None,
            _table: PhantomData,
        }
    }

    /// Keeps only rows that match. With several filters, a row has to match all of them.
    pub fn filter(mut self, expr: Expr) -> Self {
        self.filter = Some(match self.filter {
            Some(filter) => Node::And(Box::new(filter), Box::new(expr.0)),
            None => expr.0,
        });
        self
    }

    /// Sorts by a column, smallest first and `None` before everything else. Further calls break
    /// ties, and rows that are still tied stay in insertion order.
    pub fn order_by(mut self, column: impl Into<String>) -> Self {
        self.order.push((column.into(), false));
        self
    }

    /// Like [`order_by`](Self::order_by), but largest first and `None` last.
    pub fn order_by_desc(mut self, column: impl Into<String>) -> Self {
        self.order.push((column.into(), true));
        self
    }

    /// Returns at most `limit` rows.
    pub fn limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Runs the query on the transaction's snapshot and its own writes.
    ///
    /// Filtering and sorting work on the archived rows, so only the returned ones are
    /// deserialized.
    pub async fn fetch(self, txn: &Txn) -> Result<Vec<T>> {
        self.registered?;
        let filter = self.filter.map(Node::bind::<T>).transpose()?;
        let order = self
            .order
            .into_iter()
            .map(|(path, desc)| Ok((T::path(&path)?, desc)));
        let order = order.collect::<schema::Result<Vec<_>>>()?;
        let limit = self.limit.unwrap_or(usize::MAX);

        let Some(table) = rows::load::<T>(txn).await? else {
            return Ok(Vec::new());
        };
        let matching = table
            .iter()
            .filter(|row| filter.as_ref().is_none_or(|filter| filter(row)));
        let selected: Vec<&T::Archived> = if order.is_empty() {
            matching.take(limit).collect()
        } else {
            let mut rows: Vec<_> = matching.collect();
            rows.sort_by(|a, b| compare(&order, a, b));
            rows.truncate(limit);
            rows
        };

        let deserialize = |row| Ok(rkyv::deserialize::<T, rancor::Error>(row)?);
        selected.into_iter().map(deserialize).collect()
    }
}

fn compare<T: Table>(order: &[(Path<T>, bool)], a: &T::Archived, b: &T::Archived) -> Ordering {
    let mut by_column = order.iter().map(|(path, descending)| {
        let ordering = path.read(a).cmp(&path.read(b));
        if *descending {
            ordering.reverse()
        } else {
            ordering
        }
    });
    by_column
        .find(|ordering| ordering.is_ne())
        .unwrap_or(Ordering::Equal)
}
