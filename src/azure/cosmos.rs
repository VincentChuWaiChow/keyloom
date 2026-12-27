//! Cosmos DB for NoSQL, with a single string partition key at /pk.
use crate::{
    Backend, Connect, Entity, Error, Key, Limits, Mapped, Result, Service,
    azure::CosmosNoSql,
    marshal::{from_cosmos, from_parsed, whole},
};
use azure_core::http::{Etag, StatusCode};
use azure_data_cosmos::{
    CosmosError,
    clients::{ContainerClient, DatabaseClient},
    models::ResponseHeaders,
    options::{ItemWriteOptions, Precondition},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const LIMITS: Limits = CosmosNoSql::LIMITS;
pub struct Cosmos(pub ContainerClient);
#[derive(Serialize, Deserialize)]
struct Row<T> {
    pk: String,
    id: String,
    payload: T,
}
/// The bytes of `{"pk":"","id":"","payload":}`.
const ENVELOPE: usize = 28;
/// The SDK puts the id into a URL path, which drops `.` and `..`. The request would then miss the
/// item, and with `..` a delete would remove the container. `~` cannot occur in a key.
fn item_id(k: &Key) -> String {
    match k.id() {
        id @ ("." | "..") => format!("~{id}"),
        id => id.into(),
    }
}
/// Over Gateway 2.0 the driver sends a write with an empty ETag without a condition.
fn version(headers: &ResponseHeaders) -> Option<Etag> {
    headers.etag().filter(|v| !v.as_ref().is_empty()).cloned()
}
fn guard(v: &Etag) -> ItemWriteOptions {
    ItemWriteOptions::default().with_precondition(Precondition::IfMatch(v.clone()))
}
/// The sub-status that the SDK gives an error of its own encoder, before it sends anything.
const NOT_ENCODED: u16 = 20021;
/// The driver repeats a write after a lost response, a timeout or a server error. If the earlier
/// attempt committed, the repeat is rejected because of the caller's own write.
///
/// The driver's "not sent" label is no proof. It also covers an HTTP/2 stream that the server resets
/// after the commit. A genuine conflict after a refused connection is therefore `Storage` too.
///
/// Driver 1.0.0 forgets the earlier attempts when a partition split, merge or migration (410 with
/// sub-status 1002, 1007 or 1008) interrupts the repeats. That case still ends in `Conflict`.
fn earlier_attempts_were_refused(err: &CosmosError) -> bool {
    err.diagnostics().is_some_and(|d| {
        d.requests().iter().rev().skip(1).all(|attempt| {
            let status = attempt.status();
            status.status_code().is_client_error() && !status.is_timeout()
        })
    })
}
fn failure(err: CosmosError) -> Error {
    let status = err.status();
    if !err.is_from_wire() && status.sub_status().map(|s| s.value()) == Some(NOT_ENCODED) {
        return whole("the SDK of Cosmos DB cannot encode it");
    }
    // `is_not_found` excludes sub-statuses such as 1003, which report a missing container.
    let rejected = status.is_conflict() || status.is_precondition_failed() || status.is_not_found();
    if rejected && earlier_attempts_were_refused(&err) {
        Error::Conflict
    } else {
        Error::storage(err)
    }
}

impl<T: Entity> Backend<T> for Cosmos {
    type Version = Etag;
    async fn read(&self, k: &Key) -> Result<Option<(T, Etag)>> {
        let r = match self
            .0
            .read_item(k.partition().to_owned(), &item_id(k), None)
            .await
        {
            Ok(r) => r,
            Err(e) if e.status().status_code() == StatusCode::NotFound => return Ok(None),
            Err(e) => return Err(Error::storage(e)),
        };
        let v = version(r.headers()).ok_or(Error::Corrupt)?;
        let row = r.into_model::<Row<Value>>().map_err(Error::storage)?;
        let value = from_parsed(row.payload).map_err(Error::storage)?;
        Ok(Some((value, v)))
    }
    async fn write(&self, k: &Key, t: &T, expected: Option<&Etag>) -> Result<Etag> {
        let id = item_id(k);
        // The SDK encodes the row itself, by default to a binary form. So the text only proves that
        // the value can be stored, and its length stands for the size that Cosmos DB counts.
        let text = LIMITS.text(t)?;
        LIMITS.fits(text.len() + k.partition().len() + id.len() + ENVELOPE)?;
        LIMITS.prove(t, &text, || from_cosmos(&text))?;
        let data = Row {
            pk: k.partition().into(),
            id: id.clone(),
            payload: t,
        };
        let r = match expected {
            Some(v) => {
                self.0
                    .replace_item(k.partition().to_owned(), &id, data, Some(guard(v)))
                    .await
            }
            None => {
                self.0
                    .create_item(k.partition().to_owned(), &id, data, None)
                    .await
            }
        }
        .map_err(|e| {
            if expected.is_none() && e.status().status_code() == StatusCode::NotFound {
                Error::storage(e)
            } else {
                failure(e)
            }
        })?;
        version(r.headers()).ok_or_else(|| {
            Error::storage(std::io::Error::other("stored, no version in the response"))
        })
    }
    async fn remove(&self, k: &Key, v: &Etag) -> Result<()> {
        self.0
            .delete_item(k.partition().to_owned(), &item_id(k), Some(guard(v)))
            .await
            .map_err(failure)?;
        Ok(())
    }
}

/// The SDK asks the service for the container, so a missing one is found here.
impl Connect for CosmosNoSql {
    type Connection = DatabaseClient;
    type Adapter<T: Mapped> = Cosmos;
    async fn open<T: Mapped>(database: &DatabaseClient, table: &str) -> Result<Cosmos> {
        let container = database.container_client(table.to_owned(), None).await;
        container.map(Cosmos).map_err(Error::storage)
    }
}
