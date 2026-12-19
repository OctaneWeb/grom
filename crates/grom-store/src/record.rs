use std::{fmt, marker::PhantomData, ops::Deref, sync::Arc};

use rkyv::{
    Archive, Deserialize, Serialize,
    api::high::{HighDeserializer, HighSerializer, HighValidator},
    bytecheck::CheckBytes,
    rancor,
    ser::allocator::ArenaHandle,
    util::AlignedVec,
};

use crate::Result;

/// Anything that can be stored. Implemented for every type that derives rkyv's `Archive`,
/// `Serialize` and `Deserialize`.
pub trait Value:
    Archive<
        Archived: for<'a> CheckBytes<HighValidator<'a, rancor::Error>>
                      + Deserialize<Self, HighDeserializer<rancor::Error>>,
    > + for<'a> Serialize<HighSerializer<AlignedVec, ArenaHandle<'a>, rancor::Error>>
    + Sized
{
}

impl<T> Value for T where
    T: Archive<
            Archived: for<'a> CheckBytes<HighValidator<'a, rancor::Error>>
                          + Deserialize<T, HighDeserializer<rancor::Error>>,
        > + for<'a> Serialize<HighSerializer<AlignedVec, ArenaHandle<'a>, rancor::Error>>
{
}

/// An owned rkyv archive of `T`.
///
/// Dereferences to `T::Archived`, so fields can be read without deserializing. Cloning is
/// cheap: clones share the same bytes.
pub struct Record<T: Archive> {
    bytes: Arc<AlignedVec>,
    _archived: PhantomData<T::Archived>,
}

impl<T: Value> Record<T> {
    /// Checks that `bytes` is a valid archive of `T`. Every `Record` is built here, which is
    /// what makes the unchecked access in `deref` sound.
    pub fn from_bytes(bytes: AlignedVec) -> Result<Self> {
        rkyv::access::<T::Archived, rancor::Error>(&bytes)?;
        Ok(Self {
            bytes: Arc::new(bytes),
            _archived: PhantomData,
        })
    }

    pub fn from_value(value: &T) -> Result<Self> {
        Self::from_bytes(rkyv::to_bytes::<rancor::Error>(value)?)
    }

    /// Copies the archive back into a plain `T`.
    pub fn deserialize(&self) -> Result<T> {
        Ok(rkyv::deserialize::<T, rancor::Error>(&**self)?)
    }
}

impl<T: Archive> Record<T> {
    /// The serialized bytes, exactly as they are stored in a shard.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl<T: Value> Deref for Record<T> {
    type Target = T::Archived;

    fn deref(&self) -> &T::Archived {
        // SAFETY: `from_bytes` validated these bytes as a `T::Archived`, and they are never mutated.
        unsafe { rkyv::access_unchecked::<T::Archived>(&self.bytes) }
    }
}

impl<T: Archive> Clone for Record<T> {
    fn clone(&self) -> Self {
        Self {
            bytes: Arc::clone(&self.bytes),
            _archived: PhantomData,
        }
    }
}

impl<T: Value<Archived: fmt::Debug>> fmt::Debug for Record<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}
