//! Firestore in Native mode. Use one collection per entity type and exempt it from indexing.
use crate::{Backend, Entity, Error, Key, Result, nonce};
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
use tonic::{Code, Status};

/// Enterprise edition stores documents of up to 16 MiB. The client's default of 4 MB would accept
/// writes it cannot read back.
const MAX_RESPONSE: usize = 32 << 20;

/// This client sends each request once. A client that resends a commit on its own can report a
/// create that succeeded as a conflict.
pub type Client = GoogleApi<FirestoreClient<GoogleAuthMiddleware>>;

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
    async fn commit(
        &self,
        operation: Operation,
        condition: ConditionType,
    ) -> std::result::Result<Option<Timestamp>, Status> {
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
        // ABORTED means that the commit lost to other writers and was not stored. The next attempt
        // usually finds their write and gets a definite answer. Never do this for another code.
        const ATTEMPTS: u32 = 5;
        let mut attempts = 1;
        let response = loop {
            match self.client.get().commit(request.clone()).await {
                Err(s) if s.code() == Code::Aborted && attempts < ATTEMPTS => attempts += 1,
                answer => break answer?.into_inner(),
            }
        };
        Ok(response.write_results.first().and_then(|w| w.update_time))
    }
    /// Commits only if the document still has the version `v`.
    async fn commit_at(
        &self,
        k: &Key,
        operation: Operation,
        v: &Timestamp,
    ) -> Result<Option<Timestamp>> {
        let s = match self.commit(operation, ConditionType::UpdateTime(*v)).await {
            Ok(t) => return Ok(t),
            Err(s) => s,
        };
        match s.code() {
            // A missing database or an unavailable encryption key gives the same codes as a stale
            // token. Only a stale token still allows a read.
            Code::FailedPrecondition | Code::NotFound => {
                Err(self.find(k).await.err().unwrap_or(Error::Conflict))
            }
            _ => Err(Error::storage(s)),
        }
    }
    async fn find(&self, k: &Key) -> Result<Option<Document>> {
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
                Some(Lookup::Found(document)) => return Ok(Some(document)),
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
        let Some(mut document) = self.find(k).await? else {
            return Ok(None);
        };
        let body = document.fields.remove("payload").and_then(|v| v.value_type);
        let Some(ValueType::StringValue(body)) = body else {
            return Err(Error::Corrupt);
        };
        let v = document.update_time.ok_or(Error::Corrupt)?;
        Ok(Some((serde_json::from_str(&body)?, v)))
    }
    async fn write(&self, k: &Key, t: &T, expected: Option<&Timestamp>) -> Result<Timestamp> {
        let document = Operation::Update(Document {
            name: self.name(k),
            fields: HashMap::from([
                ("payload".into(), text(serde_json::to_string(t)?)),
                // update_time stays the same when a write changes nothing, which would leave the
                // old token valid. A new rev makes every write a change.
                ("rev".into(), text(nonce())),
            ]),
            ..Default::default()
        });
        let t = match expected {
            None => self
                .commit(document, ConditionType::Exists(false))
                .await
                .map_err(|s| match s.code() {
                    Code::AlreadyExists => Error::Conflict,
                    _ => Error::storage(s),
                })?,
            Some(v) => self.commit_at(k, document, v).await?,
        };
        t.ok_or_else(|| Error::storage(std::io::Error::other("stored, no version in the response")))
    }
    async fn remove(&self, k: &Key, v: &Timestamp) -> Result<()> {
        self.commit_at(k, Operation::Delete(self.name(k)), v)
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
