//! Typed single-entity operations. See the README for schema and consistency requirements.
#![forbid(unsafe_code)]

use marshal::{JsonText, Marshaler};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    collections::HashMap,
    future::Future,
    marker::PhantomData,
    sync::{Arc, Mutex},
};

pub mod aws;
pub mod azure;
mod dynamic;
pub mod gcp;
pub mod keys;
pub mod mapping;
pub mod marshal;
#[cfg(feature = "mongo")]
pub mod mongo;
pub mod oracle;

pub use dynamic::{DynBackend, DynRepository, DynVersion};
pub use mapping::{Connect, Database, Mapped, NamedConnection, Service, TableNames};
pub use marshal::Limits;

pub type Result<T, E = Error> = std::result::Result<T, E>;
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("invalid key component or shard count")]
    InvalidKey,
    #[error("entity identity differs from the requested key")]
    KeyMismatch,
    /// Only [`Repository::first_or_fail`] returns this. It leaves out the key, which can be
    /// sensitive.
    #[error("no entity has the requested key")]
    NotFound,
    #[error("conditional operation rejected")]
    Conflict,
    /// Only a [`DynRepository`] returns this. Two connections to one service have the same adapter,
    /// so a snapshot that crosses between them is a `Conflict`.
    #[error("the snapshot came from another adapter")]
    ForeignSnapshot,
    #[error("missing or malformed persisted metadata")]
    Corrupt,
    #[error("JSON encoding or decoding failed")]
    Json(#[from] serde_json::Error),
    #[error("{service} does not accept the table name {name:?}: {rule}")]
    InvalidTable {
        name: String,
        service: &'static str,
        rule: &'static str,
    },
    /// The database could not give this entity back unchanged, so the write was not sent. `path`
    /// names the field, or it is `the record` or `the key`. The text holds no field value, but it
    /// can hold a map key.
    #[error("cannot store {path}: {reason}")]
    Unstorable { path: String, reason: String },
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
    /// Returns the version of the record that this call stored. Take it from the write itself, not
    /// from a read. Return Storage if the write succeeded but its response has no version. Return
    /// Unstorable, before any request, for a value that a read could not give back.
    /// `marshal::JsonText` does that for JSON text.
    fn write(
        &self,
        key: &Key,
        value: &T,
        expected: Option<&Self::Version>,
    ) -> impl Future<Output = Result<Self::Version>> + Send;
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
    version: Option<V>,
    created: bool,
}
impl<T: Entity, V> Snapshot<T, V> {
    fn unsaved(value: T) -> Result<Self> {
        Ok(Self {
            key: value.key()?,
            value,
            version: None,
            created: false,
        })
    }
}
impl<T, V> Snapshot<T, V> {
    /// Whether this was read from the database or saved to it. Does not ask the database, so it
    /// stays true after a delete.
    pub fn exists(&self) -> bool {
        self.version.is_some()
    }
    /// Whether the call that returned this snapshot, or a [`Repository::save`] of it, inserted the
    /// record. A hint only: it is false if the answer to the insert was lost.
    pub fn was_recently_created(&self) -> bool {
        self.created
    }
    fn expected(&self) -> Result<&V> {
        self.version.as_ref().ok_or(Error::Conflict)
    }
}

fn verify_key<T: Entity>(key: &Key, value: &T) -> Result<()> {
    if *key == value.key()? {
        Ok(())
    } else {
        Err(Error::KeyMismatch)
    }
}

/// `Repository<T>` is `T` on the service that it declares, see [`Mapped`]. `Repository<T, B>` names
/// the adapter and needs no declaration.
pub struct Repository<T, B = <<T as Mapped>::Service as Connect>::Adapter<T>> {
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
        self.backend.write(&value.key()?, value, None).await?;
        Ok(())
    }
    pub async fn get(&self, key: &Key) -> Result<Option<Snapshot<T, B::Version>>> {
        let Some((value, version)) = self.backend.read(key).await? else {
            return Ok(None);
        };
        verify_key(key, &value)?;
        Ok(Some(Snapshot {
            key: key.clone(),
            value,
            version: Some(version),
            created: false,
        }))
    }
    pub async fn replace(&self, item: &Snapshot<T, B::Version>) -> Result<()> {
        verify_key(&item.key, &item.value)?;
        self.backend
            .write(&item.key, &item.value, Some(item.expected()?))
            .await?;
        Ok(())
    }
    pub async fn delete(&self, item: &Snapshot<T, B::Version>) -> Result<()> {
        verify_key(&item.key, &item.value)?;
        self.backend.remove(&item.key, item.expected()?).await
    }

    /// Like [`get`](Self::get), but a missing record is [`Error::NotFound`].
    ///
    /// A missing Cosmos DB container or Bigtable column family can look like a missing record.
    pub async fn first_or_fail(&self, key: &Key) -> Result<Snapshot<T, B::Version>> {
        self.get(key).await?.ok_or(Error::NotFound)
    }
    /// Returns the stored record, or `new` as an unsaved snapshot. Writes nothing.
    ///
    /// Edit the result, then pass it to [`save`](Self::save).
    pub async fn first_or_new(&self, new: T) -> Result<Snapshot<T, B::Version>> {
        let new = Snapshot::unsaved(new)?;
        Ok(self.get(&new.key).await?.unwrap_or(new))
    }
    /// Inserts an unsaved snapshot, or replaces the version that the snapshot was read from.
    ///
    /// The snapshot then holds the new version, so it can be edited and saved again without a
    /// read. After an error it is as it was. This always writes, even if nothing changed.
    ///
    /// # Errors
    ///
    /// [`Error::Conflict`] means that another client wrote first. Read again and redo the edit.
    /// After [`Error::Storage`], or if the caller drops this call, the write may be stored. The
    /// notes on unknown outcomes at [`update_or_create`](Self::update_or_create) apply here too.
    pub async fn save(&self, item: &mut Snapshot<T, B::Version>) -> Result<()> {
        verify_key(&item.key, &item.value)?;
        let expected = item.version.as_ref();
        let version = self.backend.write(&item.key, &item.value, expected).await?;
        item.created |= item.version.is_none();
        item.version = Some(version);
        Ok(())
    }
    /// Returns the stored record, or inserts `new`.
    ///
    /// If another client inserts the record at the same moment, this returns the record of that
    /// client. After eight lost rounds it returns [`Error::Conflict`]. The notes on unknown
    /// outcomes at [`update_or_create`](Self::update_or_create) apply here too.
    pub async fn first_or_create(&self, new: T) -> Result<Snapshot<T, B::Version>> {
        let mut new = Snapshot::unsaved(new)?;
        for _ in 0..ROUNDS {
            if let Some(stored) = self.get(&new.key).await? {
                return Ok(stored);
            }
            match self.save(&mut new).await {
                Err(Error::Conflict) => {}
                result => return result.map(|()| new),
            }
        }
        Err(Error::Conflict)
    }
    /// Applies `change` to the stored record, or to `new` if there is none, and writes the result.
    ///
    /// If another client writes in between, this reads again and applies `change` to what it finds.
    /// After eight lost rounds it returns [`Error::Conflict`]. It does not wait between rounds.
    /// The returned entity is the one that this call wrote.
    ///
    /// # The change can run more than once
    ///
    /// It runs on every stored record that this call reads, and at most once on `new`. So it must
    /// only edit the entity it gets. A closure that moves out of a captured variable or assigns to
    /// one does not compile:
    ///
    /// ```compile_fail,E0594
    /// # use keyloom::*;
    /// # async fn f<T: Entity>(repo: Repository<T, Memory>, new: T) -> Result<()> {
    /// let mut runs = 0;
    /// repo.update_or_create(new, |_| runs += 1).await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// `Cell`, `RefCell`, `Mutex`, atomics and channels get past this check. Do not use them there.
    ///
    /// # Unknown outcomes
    ///
    /// After [`Error::Storage`], or if the caller drops this call, for example through a timeout,
    /// the write may be stored. Calling again can then apply the change twice. Two databases can
    /// also report a conflict for a write that they stored, and then this method itself applies the
    /// change twice:
    ///
    /// - Cosmos DB, when a partition split, merge or migration interrupts the driver's own retries.
    /// - A service with the MongoDB protocol that offers retryable writes but does not recognise the
    ///   repeat. Set `retryWrites=false` for such a service.
    ///
    /// The MongoDB driver advises against dropping its calls. Spawn this call and put the timeout on
    /// the task. The call then keeps running, and the outcome is unknown until the task ends.
    ///
    /// So let a change that must happen once recognise its own earlier run:
    ///
    /// ```
    /// # use keyloom::*;
    /// # use serde::{Deserialize, Serialize};
    /// #[derive(Serialize, Deserialize)]
    /// struct Match {
    ///     match_id: String,
    ///     goals: Vec<String>,
    /// }
    /// # impl Entity for Match {
    /// #     fn key(&self) -> Result<Key> {
    /// #         Key::new(&self.match_id, "MATCH")
    /// #     }
    /// # }
    /// # async fn f(repo: Repository<Match, Memory>, goal_id: String) -> Result<()> {
    /// let new = Match { match_id: "M-1042".into(), goals: vec![] };
    /// repo.update_or_create(new, |m| {
    ///     if !m.goals.contains(&goal_id) {
    ///         m.goals.push(goal_id.clone());
    ///     }
    /// })
    /// .await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// If another client deletes the record between the read and the write, this inserts it again.
    /// The DynamoDB and Cosmos DB SDKs can also repeat an insert whose answer was lost, and so
    /// restore a record that was deleted in the meantime.
    ///
    /// The database must return its latest writes to a read. Stale reads use up the rounds, and the
    /// result is then [`Error::Conflict`], never a lost update.
    pub async fn update_or_create(
        &self,
        new: T,
        change: impl Fn(&mut T),
    ) -> Result<Snapshot<T, B::Version>> {
        let mut new = Snapshot::unsaved(new)?;
        let mut new_is_changed = false;
        for _ in 0..ROUNDS {
            let mut stored = self.get(&new.key).await?;
            let item = stored.as_mut().unwrap_or(&mut new);
            // The new entity survives a lost round, so it may have the change already.
            if item.exists() || !new_is_changed {
                change(&mut item.value);
                new_is_changed |= !item.exists();
            }
            match self.save(item).await {
                Err(Error::Conflict) => {}
                result => return result.map(|()| stored.unwrap_or(new)),
            }
        }
        Err(Error::Conflict)
    }
}

/// With eight clients that each write once, a call can lose at most seven rounds.
const ROUNDS: usize = 8;

fn nonce() -> String {
    uuid::Uuid::new_v4().to_string()
}

type Rows = Arc<Mutex<HashMap<Key, (String, String)>>>;
/// Reference implementation for local tests. One instance per entity collection. It stores JSON
/// text of any size. A [`Database`] opens it with the rules of the service that the entity declares.
/// To learn whether every database holds an entity, call [`Limits::check`].
pub struct Memory {
    rows: Rows,
    codec: JsonText,
}
impl Default for Memory {
    fn default() -> Self {
        Self {
            rows: Rows::default(),
            codec: JsonText(Limits::TEXT),
        }
    }
}
impl<T: Entity> Backend<T> for Memory {
    type Version = String;
    async fn read(&self, k: &Key) -> Result<Option<(T, String)>> {
        let row = self
            .rows
            .lock()
            .map_err(|_| Error::Corrupt)?
            .get(k)
            .cloned();
        row.map(|(body, v)| Ok((self.codec.unmarshal(body)?, v)))
            .transpose()
    }
    async fn write(&self, k: &Key, t: &T, expected: Option<&String>) -> Result<String> {
        let body = self.codec.marshal(t)?;
        let mut rows = self.rows.lock().map_err(|_| Error::Corrupt)?;
        if rows.get(k).map(|r| &r.1) != expected {
            return Err(Error::Conflict);
        }
        let rev = nonce();
        rows.insert(k.clone(), (body, rev.clone()));
        Ok(rev)
    }
    async fn remove(&self, k: &Key, v: &String) -> Result<()> {
        let mut rows = self.rows.lock().map_err(|_| Error::Corrupt)?;
        if rows.get(k).map(|r| &r.1) != Some(v) {
            return Err(Error::Conflict);
        }
        rows.remove(k);
        Ok(())
    }
}

/// Marks an entity as living in MongoDB. Several providers offer the protocol, so it sits outside
/// them. Declare a [`NamedConnection`] for each.
pub enum MongoDb {}
impl Service for MongoDb {
    const ID: &'static str = "mongodb";
    const LIMITS: Limits = Limits::MONGODB;
    // https://www.mongodb.com/docs/manual/reference/limits/
    fn check_table(name: &str) -> Result<(), &'static str> {
        mapping::rule(
            (1..=253).contains(&name.len())
                && !name.contains(['$', '\0'])
                // Only the server documents this one, with its error.
                && !name.starts_with('.')
                && !name.starts_with("system.")
                && !name.contains(".system."),
            "1 to 253 bytes without $ or NUL, no . at the start, and no system. part",
        )
    }
}
