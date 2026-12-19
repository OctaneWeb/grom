use std::fmt;

/// The type of a column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    Bool,
    /// Any integer, by its Rust name.
    Int(&'static str),
    F32,
    F64,
    String,
    Option(&'static Type),
    List(&'static Type),
    Struct(&'static StructType),
}

/// The name and fields of a struct.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StructType {
    pub name: &'static str,
    pub fields: &'static [Field],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: &'static str,
    pub ty: Type,
}

impl Type {
    /// The type inside any `Option`s.
    pub(crate) fn non_null(self) -> Self {
        match self {
            Self::Option(inner) => inner.non_null(),
            other => other,
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool => f.write_str("bool"),
            Self::Int(name) => f.write_str(name),
            Self::F32 => f.write_str("f32"),
            Self::F64 => f.write_str("f64"),
            Self::String => f.write_str("String"),
            Self::Option(inner) => write!(f, "Option<{inner}>"),
            Self::List(inner) => write!(f, "Vec<{inner}>"),
            Self::Struct(inner) => inner.fmt(f),
        }
    }
}

/// Writes out every field in order, including nested ones.
///
/// Two structs that print the same have the same stored bytes, so this text is what gets saved
/// to detect a changed schema. Struct names are left out because they do not affect the bytes.
impl fmt::Display for StructType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("{")?;
        for (i, field) in self.fields.iter().enumerate() {
            let separator = if i == 0 { " " } else { ", " };
            write!(f, "{separator}{}: {}", field.name, field.ty)?;
        }
        f.write_str(" }")
    }
}
