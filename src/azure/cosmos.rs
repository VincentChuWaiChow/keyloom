//! Cosmos DB for NoSQL, with a single string partition key at /pk.
use crate::{Backend, Entity, Error, Key, Result};
use azure_core::http::{Etag, StatusCode};
use azure_data_cosmos::{
    CosmosError,
    clients::ContainerClient,
    models::ResponseHeaders,
    options::{ItemWriteOptions, Precondition},
};
use serde::{Deserialize, Serialize};

pub struct Cosmos(pub ContainerClient);
#[derive(Serialize, Deserialize)]
struct Row<T> {
    pk: String,
    id: String,
    payload: T,
}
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
        let row = r.into_model::<Row<T>>().map_err(Error::storage)?;
        Ok(Some((row.payload, v)))
    }
    async fn write(&self, k: &Key, t: &T, expected: Option<&Etag>) -> Result<Etag> {
        let id = item_id(k);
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
