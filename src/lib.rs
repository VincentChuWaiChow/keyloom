//! Typed single-entity operations. See the README for schema and consistency requirements.
#![forbid(unsafe_code)]

use serde::{Serialize, de::DeserializeOwned};
use std::{collections::HashMap, future::Future, marker::PhantomData, sync::Mutex};

pub mod aws;
pub mod azure;
pub mod gcp;
pub mod keys;
#[cfg(feature = "mongo")]
pub mod mongo;
pub mod oracle;

pub type Result<T> = std::result::Result<T, Error>;
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid key component or shard count")]
    InvalidKey,
    #[error("entity identity differs from the requested key")]
    KeyMismatch,
    #[error("conditional operation rejected")]
    Conflict,
    #[error("missing or malformed persisted metadata")]
    Corrupt,
    #[error("JSON encoding or decoding failed")]
    Json(#[from] serde_json::Error),
    #[error("storage operation failed")]
    Storage(#[source] Box<dyn std::error::Error + Send + Sync>),
}
impl Error {
    pub fn storage(e: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Storage(Box::new(e))
    }
}

/// A deliberately restricted, unambiguous pair of portable string keys.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct Key {
    partition: String,
    id: String,
}
impl Key {
    pub fn new(partition: &str, id: &str) -> Result<Self> {
        keys::component(partition)?;
        keys::component(id)?;
        Ok(Self {
            partition: partition.into(),
            id: id.into(),
        })
    }
    pub fn partition(&self) -> &str {
        &self.partition
    }
    pub fn id(&self) -> &str {
        &self.id
    }
}

pub trait Entity: Serialize + DeserializeOwned + Send + Sync {
    fn key(&self) -> Result<Key>;
}

/// Adapter contract. None means insert only. Some requires an atomic version match.
/// Return Conflict when the condition fails, but Storage when an earlier attempt of the same
/// call may have committed. Never emulate this with read-then-write.
pub trait Backend<T: Entity>: Send + Sync {
    type Version: Send + Sync;
    fn read(&self, key: &Key) -> impl Future<Output = Result<Option<(T, Self::Version)>>> + Send;
    fn write(
        &self,
        key: &Key,
        value: &T,
        expected: Option<&Self::Version>,
    ) -> impl Future<Output = Result<()>> + Send;
    fn remove(
        &self,
        key: &Key,
        expected: &Self::Version,
    ) -> impl Future<Output = Result<()>> + Send;
}

/// Edit value in place. Identity and the original concurrency token stay private.
pub struct Snapshot<T, V> {
    pub value: T,
    key: Key,
    version: V,
}

fn verify_key<T: Entity>(key: &Key, value: &T) -> Result<()> {
    if *key == value.key()? {
        Ok(())
    } else {
        Err(Error::KeyMismatch)
    }
}

pub struct Repository<T, B> {
    backend: B,
    marker: PhantomData<fn() -> T>,
}
impl<T: Entity, B: Backend<T>> Repository<T, B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            marker: PhantomData,
        }
    }
    pub fn backend(&self) -> &B {
        &self.backend
    }
    pub async fn create(&self, value: &T) -> Result<()> {
        self.backend.write(&value.key()?, value, None).await
    }
    pub async fn get(&self, key: &Key) -> Result<Option<Snapshot<T, B::Version>>> {
        let Some((value, version)) = self.backend.read(key).await? else {
            return Ok(None);
        };
        verify_key(key, &value)?;
        Ok(Some(Snapshot {
            key: key.clone(),
            value,
            version,
        }))
    }
    pub async fn replace(&self, item: &Snapshot<T, B::Version>) -> Result<()> {
        verify_key(&item.key, &item.value)?;
        self.backend
            .write(&item.key, &item.value, Some(&item.version))
            .await
    }
    pub async fn delete(&self, item: &Snapshot<T, B::Version>) -> Result<()> {
        verify_key(&item.key, &item.value)?;
        self.backend.remove(&item.key, &item.version).await
    }
}

fn nonce() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Reference implementation for local tests. One instance per entity collection.
#[derive(Default)]
pub struct Memory(Mutex<HashMap<Key, (String, String)>>);
impl<T: Entity> Backend<T> for Memory {
    type Version = String;
    async fn read(&self, k: &Key) -> Result<Option<(T, String)>> {
        let row = self.0.lock().map_err(|_| Error::Corrupt)?.get(k).cloned();
        row.map(|(body, v)| Ok((serde_json::from_str(&body)?, v)))
            .transpose()
    }
    async fn write(&self, k: &Key, t: &T, expected: Option<&String>) -> Result<()> {
        let body = serde_json::to_string(t)?;
        let mut rows = self.0.lock().map_err(|_| Error::Corrupt)?;
        if rows.get(k).map(|r| &r.1) != expected {
            return Err(Error::Conflict);
        }
        rows.insert(k.clone(), (body, nonce()));
        Ok(())
    }
    async fn remove(&self, k: &Key, v: &String) -> Result<()> {
        let mut rows = self.0.lock().map_err(|_| Error::Corrupt)?;
        if rows.get(k).map(|r| &r.1) != Some(v) {
            return Err(Error::Conflict);
        }
        rows.remove(k);
        Ok(())
    }
}
