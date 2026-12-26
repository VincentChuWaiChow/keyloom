//! Firestore in Native mode. Use one collection per entity type and exempt it from indexing.
use crate::{
    Backend, Connect, Entity, Error, Key, Mapped, Result, Service,
    gcp::FirestoreNative,
    marshal::{JsonText, Marshaler},
    nonce,
};
use gcloud_sdk::{
    GoogleApi, GoogleAuthMiddleware,
    google::firestore::v1::{
        BatchGetDocumentsRequest, CommitRequest, Document, Precondition, Value, Write,
        batch_get_documents_response::Result as Lookup, firestore_client::FirestoreClient,
        precondition::ConditionType, value::ValueType, write::Operation,
    },
    prost_types::Timestamp,
};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use tonic::Code;

/// Enterprise edition stores documents of up to 16 MiB. The client's default of 4 MB would accept
/// writes it cannot read back.
const MAX_RESPONSE: usize = 32 << 20;

/// This client sends each request once. A client that resends a commit on its own can report a
/// create that succeeded as a conflict.
pub type Client = GoogleApi<FirestoreClient<GoogleAuthMiddleware>>;

const CODEC: JsonText = JsonText(FirestoreNative::LIMITS);
pub struct Firestore {
    client: Client,
    database: String,
    collection: String,
}

/// The hash spreads sequential keys over the key range. It also rules out the names Firestore
/// reserves, such as `__a#b__`. The key stays readable, and `#` cannot occur inside it.
fn document_id(k: &Key) -> String {
    let key = format!("{}#{}", k.partition(), k.id());
    let h = Sha256::digest(key.as_bytes());
    format!("{:02x}{:02x}{:02x}{:02x}#{key}", h[0], h[1], h[2], h[3])
}
fn text(s: String) -> Value {
    Value {
        value_type: Some(ValueType::StringValue(s)),
    }
}

impl Firestore {
    /// `database` is the full name, `projects/{project}/databases/{database}`.
    pub fn new(client: Client, database: impl Into<String>, collection: impl Into<String>) -> Self {
        Self {
            client,
            database: database.into(),
            collection: collection.into(),
        }
    }
    fn name(&self, k: &Key) -> String {
        let (database, collection) = (&self.database, &self.collection);
        format!("{database}/documents/{collection}/{}", document_id(k))
    }
    /// Commits only if the document still has the version `expected`, or if None, does not exist.
    async fn commit(
        &self,
        k: &Key,
        operation: Operation,
        expected: Option<&Timestamp>,
    ) -> Result<Option<Timestamp>> {
        let condition = match expected {
            None => ConditionType::Exists(false),
            Some(v) => ConditionType::UpdateTime(*v),
        };
        let request = CommitRequest {
            database: self.database.clone(),
            writes: vec![Write {
                current_document: Some(Precondition {
                    condition_type: Some(condition),
                }),
                operation: Some(operation),
                ..Default::default()
            }],
            ..Default::default()
        };
        const ATTEMPTS: u32 = 5;
        let mut attempts = 1;
        loop {
            let s = match self.client.get().commit(request.clone()).await {
                Ok(r) => {
                    let result = r.get_ref().write_results.first();
                    return Ok(result.and_then(|w| w.update_time));
                }
                Err(s) => s,
            };
            let resend = match (s.code(), expected) {
                (Code::AlreadyExists, None) => return Err(Error::Conflict),
                // A stale token, a missing database or an unavailable encryption key.
                (Code::FailedPrecondition | Code::NotFound, Some(_)) => false,
                // The commit lost to other writers and was not stored. Never send a commit again
                // after another code.
                (Code::Aborted, _) if attempts < ATTEMPTS => true,
                _ => return Err(Error::storage(s)),
            };
            // Only a read shows whether the condition still holds.
            let current = self.find(k).await?.map(|(_, v)| v);
            if current.as_ref() != expected {
                return Err(Error::Conflict);
            }
            if !resend {
                return Err(Error::storage(s));
            }
            attempts += 1;
        }
    }
    async fn find(&self, k: &Key) -> Result<Option<(Document, Timestamp)>> {
        // GetDocument answers NOT_FOUND for a missing document and a missing database alike.
        // This call reports a missing document as a result.
        let mut results = self
            .client
            .get()
            .max_decoding_message_size(MAX_RESPONSE)
            .batch_get_documents(BatchGetDocumentsRequest {
                database: self.database.clone(),
                documents: vec![self.name(k)],
                ..Default::default()
            })
            .await
            .map_err(Error::storage)?
            .into_inner();
        while let Some(r) = results.message().await.map_err(Error::storage)? {
            match r.result {
                Some(Lookup::Found(document)) => {
                    let v = document.update_time.ok_or(Error::Corrupt)?;
                    return Ok(Some((document, v)));
                }
                Some(Lookup::Missing(_)) => return Ok(None),
                None => {}
            }
        }
        Err(Error::Corrupt)
    }
}

impl<T: Entity> Backend<T> for Firestore {
    type Version = Timestamp;
    async fn read(&self, k: &Key) -> Result<Option<(T, Timestamp)>> {
        let Some((mut document, v)) = self.find(k).await? else {
            return Ok(None);
        };
        let body = document.fields.remove("payload").and_then(|v| v.value_type);
        let Some(ValueType::StringValue(body)) = body else {
            return Err(Error::Corrupt);
        };
        Ok(Some((CODEC.unmarshal(body)?, v)))
    }
    async fn write(&self, k: &Key, t: &T, expected: Option<&Timestamp>) -> Result<Timestamp> {
        let document = Operation::Update(Document {
            name: self.name(k),
            fields: HashMap::from([
                ("payload".into(), text(CODEC.marshal(t)?)),
                // update_time stays the same when a write changes nothing, which would leave the
                // old token valid. A new rev makes every write a change.
                ("rev".into(), text(nonce())),
            ]),
            ..Default::default()
        });
        let t = self.commit(k, document, expected).await?;
        t.ok_or_else(|| Error::storage(std::io::Error::other("stored, no version in the response")))
    }
    async fn remove(&self, k: &Key, v: &Timestamp) -> Result<()> {
        self.commit(k, Operation::Delete(self.name(k)), Some(v))
            .await?;
        Ok(())
    }
}

/// The document name is a stored format. Changing it is a data migration.
#[test]
fn stored_document_name() {
    let k = Key::new("M-1042", "MATCH").unwrap();
    assert_eq!(document_id(&k), "cbc26dc4#M-1042#MATCH");
}

/// One Firestore database, for [`crate::Database`].
pub struct FirestoreDatabase {
    client: Client,
    database: String,
}
impl FirestoreDatabase {
    /// `database` is the full name, `projects/{project}/databases/{database}`.
    pub fn new(client: Client, database: impl Into<String>) -> Self {
        let database = database.into();
        Self { client, database }
    }
}
impl Connect for FirestoreNative {
    type Connection = FirestoreDatabase;
    type Adapter<T: Mapped> = Firestore;
    async fn open<T: Mapped>(db: &FirestoreDatabase, table: &str) -> Result<Firestore> {
        Ok(Firestore::new(db.client.clone(), &db.database, table))
    }
}
