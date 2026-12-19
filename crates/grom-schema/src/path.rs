use std::{fmt, marker::PhantomData};

use crate::{Error, Result, Scalar, Schema, Type};

/// A column of `T` that is known to exist and to hold a scalar. Made by [`Schema::path`].
pub struct Path<T> {
    name: String,
    /// The field to take at each level of nesting.
    indices: Vec<usize>,
    /// Never an `Option`, a list or a struct.
    ty: Type,
    _table: PhantomData<fn(&T)>,
}

impl<T: Schema> Path<T> {
    pub(crate) fn resolve(path: &str) -> Result<Self> {
        let mut ty = T::TYPE;
        let mut indices = Vec::new();
        for name in path.split('.') {
            let field = match ty.non_null() {
                Type::Struct(parent) => {
                    let mut fields = parent.fields.iter().enumerate();
                    fields.find(|(_, field)| field.name == name)
                }
                _ => None,
            };
            let Some((index, field)) = field else {
                return Err(Error::UnknownColumn {
                    table: T::SCHEMA.name,
                    column: path.to_owned(),
                });
            };
            indices.push(index);
            ty = field.ty;
        }

        let ty = ty.non_null();
        if let Type::Option(_) | Type::List(_) | Type::Struct(_) = ty {
            return Err(Error::NotComparable {
                column: path.to_owned(),
                ty: ty.to_string(),
            });
        }
        Ok(Self {
            name: path.to_owned(),
            indices,
            ty,
            _table: PhantomData,
        })
    }

    /// Reads this column from a row, without deserializing the row. Gives `Null` if the column,
    /// or a struct it is nested in, is `None`.
    pub fn read<'a>(&self, row: &'a T::Archived) -> Scalar<'a> {
        T::scalar(row, &self.indices)
    }

    /// Checks that `literal` can be compared to this column, and converts numbers to the
    /// column's precision. `Null` can be compared to anything.
    pub fn check(&self, literal: Scalar<'static>) -> Result<Scalar<'static>> {
        match (self.ty, literal) {
            (_, Scalar::Null) => Ok(Scalar::Null),
            (Type::Bool, value @ Scalar::Bool(_))
            | (Type::Int(_), value @ Scalar::Int(_))
            | (Type::F64, value @ Scalar::Float(_))
            | (Type::String, value @ Scalar::String(_)) => Ok(value),
            (Type::F64, Scalar::Int(value)) => Ok(Scalar::Float(value as f64)),
            // Round as the stored value was, or `eq(0.1)` would never match an `f32` 0.1.
            (Type::F32, Scalar::Float(value)) => Ok((value as f32).into()),
            (Type::F32, Scalar::Int(value)) => Ok((value as f32).into()),
            (ty, value) => Err(Error::TypeMismatch {
                column: self.name.clone(),
                ty: ty.to_string(),
                value: value.to_string(),
            }),
        }
    }
}

impl<T> fmt::Debug for Path<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Path({}: {})", self.name, self.ty)
    }
}
