use std::{any::TypeId, collections::BTreeMap};

use crate::{Error, Result, Schema, StructType};

/// The structs in use as tables, by name.
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    tables: BTreeMap<&'static str, (TypeId, StructType)>,
}

impl Catalog {
    /// Adds `T` under its struct name. Adding the same struct again does nothing, but a
    /// different struct with the same name is an error.
    pub fn register<T: Schema + 'static>(&mut self) -> Result<()> {
        let table = (TypeId::of::<T>(), T::SCHEMA);
        let (registered, _) = self.tables.entry(T::SCHEMA.name).or_insert(table);
        if *registered != TypeId::of::<T>() {
            return Err(Error::NameTaken(T::SCHEMA.name));
        }
        Ok(())
    }

    /// Fails if `T` is not registered.
    pub fn require<T: Schema + 'static>(&self) -> Result<()> {
        match self.tables.get(T::SCHEMA.name) {
            Some((registered, _)) if *registered == TypeId::of::<T>() => Ok(()),
            _ => Err(Error::NotRegistered(T::SCHEMA.name)),
        }
    }

    /// Every registered table, sorted by name.
    pub fn tables(&self) -> impl Iterator<Item = &StructType> {
        self.tables.values().map(|(_, table)| table)
    }
}
