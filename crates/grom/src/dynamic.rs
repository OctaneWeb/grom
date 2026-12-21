//! Rows without their struct: the type that `#[schema]` describes, and decoding by it.
//!
//! The layout of an archived type follows from its description, because rkyv archives structs
//! as `repr(C)`, an `Option` as a `repr(u8)` enum, and a `String` or `Vec` as a relative pointer
//! and a length. `register` checks the size of each table's rows against the compiler's, in
//! debug builds.

use rkyv::{rancor, string::ArchivedString, util::AlignedVec};

use crate::{Error, Result};

/// The type of a field, as [`Column::describe`](crate::Column::describe) writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Type {
    Bool,
    Int { signed: bool, bits: u32 },
    F32,
    F64,
    String,
    Option(Box<Type>),
    List(Box<Type>),
    Struct(Vec<(String, Type)>),
}

/// A value of any [`Type`].
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i128),
    F32(f32),
    F64(f64),
    String(String),
    List(Vec<Value>),
    Struct(Vec<(String, Value)>),
}

impl Type {
    /// Reads a description, as stored for each table. `None` if it is not one.
    pub fn parse(text: &str) -> Option<Self> {
        let mut rest = text;
        let ty = parse(&mut rest, 0)?;
        rest.is_empty().then_some(ty)
    }

    /// The size and alignment of the archived type.
    pub(crate) fn layout(&self) -> (usize, usize) {
        match self {
            Self::Bool => (1, 1),
            Self::Int { bits, .. } => (*bits as usize / 8, *bits as usize / 8),
            Self::F32 => (4, 4),
            Self::F64 => (8, 8),
            Self::String | Self::List(_) => (8, 4),
            // A tag byte, then the value where its alignment allows.
            Self::Option(inner) => {
                let (size, align) = inner.layout();
                ((align + size).next_multiple_of(align), align)
            }
            Self::Struct(fields) => {
                let (mut size, mut align) = (0usize, 1usize);
                for (_, ty) in fields {
                    let (field_size, field_align) = ty.layout();
                    size = size.next_multiple_of(field_align) + field_size;
                    align = align.max(field_align);
                }
                (size.next_multiple_of(align), align)
            }
        }
    }
}

/// Reads a row of a table whose type is `ty`, without its struct.
pub fn decode(ty: &Type, row: &[u8]) -> Result<Value> {
    // rkyv needs the bytes to be as aligned as when they were written.
    let mut aligned = AlignedVec::<16>::with_capacity(row.len());
    aligned.extend_from_slice(row);
    let (size, _) = ty.layout();
    let root = row.len().checked_sub(size).ok_or(mismatch())?;
    decode_at(ty, &aligned, root)
}

fn decode_at(ty: &Type, row: &[u8], at: usize) -> Result<Value> {
    let bytes = |len: usize| {
        at.checked_add(len)
            .and_then(|end| row.get(at..end))
            .ok_or(mismatch())
    };
    Ok(match ty {
        Type::Bool => match bytes(1)?[0] {
            0 => Value::Bool(false),
            1 => Value::Bool(true),
            _ => return Err(mismatch()),
        },
        Type::Int { signed, bits } => {
            let bytes = bytes(*bits as usize / 8)?;
            let mut value = 0u128;
            for (i, byte) in bytes.iter().enumerate() {
                value |= u128::from(*byte) << (8 * i);
            }
            // Moves the sign bit to the top and back, which copies it into the bits above.
            let shift = 128 - bits;
            match signed {
                true => Value::Int(((value << shift) as i128) >> shift),
                false => Value::Int(value as i128),
            }
        }
        Type::F32 => Value::F32(f32::from_le_bytes(bytes(4)?.try_into().unwrap())),
        Type::F64 => Value::F64(f64::from_le_bytes(bytes(8)?.try_into().unwrap())),
        Type::String => {
            let text = rkyv::api::high::access_pos::<ArchivedString, rancor::Error>(row, at)?;
            Value::String(text.as_str().to_owned())
        }
        Type::Option(inner) => match bytes(1)?[0] {
            0 => Value::Null,
            1 => decode_at(inner, row, at + inner.layout().1)?,
            _ => return Err(mismatch()),
        },
        Type::List(inner) => {
            let pointer = i32::from_le_bytes(bytes(8)?[..4].try_into().unwrap());
            let len = u32::from_le_bytes(bytes(8)?[4..].try_into().unwrap()) as usize;
            let start = at.checked_add_signed(pointer as isize).ok_or(mismatch())?;
            let (size, _) = inner.layout();
            // Counts empty items as a byte each, so that a damaged length cannot make many.
            let end = len
                .checked_mul(size.max(1))
                .and_then(|len| start.checked_add(len));
            if end.is_none_or(|end| end > row.len()) {
                return Err(mismatch());
            }
            let items = (0..len).map(|i| decode_at(inner, row, start + i * size));
            Value::List(items.collect::<Result<_>>()?)
        }
        Type::Struct(fields) => {
            let mut offset = 0usize;
            let mut values = Vec::with_capacity(fields.len());
            for (name, ty) in fields {
                let (size, align) = ty.layout();
                offset = offset.next_multiple_of(align);
                values.push((name.clone(), decode_at(ty, row, at + offset)?));
                offset += size;
            }
            Value::Struct(values)
        }
    })
}

fn mismatch() -> Error {
    Error::Mismatch
}

fn parse(text: &mut &str, depth: usize) -> Option<Type> {
    // Deep enough for any real struct, and shallow enough not to run out of stack.
    if depth > 100 {
        return None;
    }
    if let Some(rest) = text.strip_prefix("{ ") {
        *text = rest;
        let mut fields = Vec::new();
        loop {
            if let Some(rest) = text.strip_prefix(" }") {
                *text = rest;
                return Some(Type::Struct(fields));
            }
            if !fields.is_empty() {
                *text = text.strip_prefix(", ")?;
            }
            let (name, rest) = text.split_once(": ")?;
            *text = rest;
            fields.push((name.to_owned(), parse(text, depth + 1)?));
        }
    }
    let end = text
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(text.len());
    let (word, rest) = text.split_at(end);
    *text = rest;
    let int = |signed, bits| Some(Type::Int { signed, bits });
    match word {
        "bool" => Some(Type::Bool),
        "i8" => int(true, 8),
        "i16" => int(true, 16),
        "i32" => int(true, 32),
        "i64" => int(true, 64),
        "u8" => int(false, 8),
        "u16" => int(false, 16),
        "u32" => int(false, 32),
        "u64" => int(false, 64),
        "f32" => Some(Type::F32),
        "f64" => Some(Type::F64),
        "String" => Some(Type::String),
        "Option" | "Vec" => {
            let rest = text.strip_prefix('<')?;
            *text = rest;
            let inner = Box::new(parse(text, depth + 1)?);
            *text = text.strip_prefix('>')?;
            Some(match word {
                "Option" => Type::Option(inner),
                _ => Type::List(inner),
            })
        }
        _ => None,
    }
}
