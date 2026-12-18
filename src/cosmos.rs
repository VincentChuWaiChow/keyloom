//! Cosmos DB for NoSQL, with a single string partition key at /pk.
use crate::{Backend, Entity, Error, Key, Result};
use azure_core::http::{Etag, StatusCode};
use azure_data_cosmos::{
    CosmosError,
    clients::ContainerClient,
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
fn guard(v: &Etag) -> ItemWriteOptions {
    ItemWriteOptions::default().with_precondition(Precondition::IfMatch(v.clone()))
}
fn failure(err: CosmosError) -> Error {
    match err.status().status_code() {
        StatusCode::Conflict | StatusCode::PreconditionFailed | StatusCode::NotFound => {
            Error::Conflict
        }
        _ => Error::storage(err),
    }
}

impl<T: Entity> Backend<T> for Cosmos {
    type Version = Etag;
    async fn read(&self, k: &Key) -> Result<Option<(T, Etag)>> {
        let r = match self
            .0
            .read_item(k.partition().to_owned(), k.id(), None)
            .await
        {
            Ok(r) => r,
            Err(e) if e.status().status_code() == StatusCode::NotFound => return Ok(None),
            Err(e) => return Err(Error::storage(e)),
        };
        let v = r.headers().etag().ok_or(Error::Corrupt)?.clone();
        let row = r.into_model::<Row<T>>().map_err(Error::storage)?;
        Ok(Some((row.payload, v)))
    }
    async fn write(&self, k: &Key, t: &T, expected: Option<&Etag>) -> Result<()> {
        let data = Row {
            pk: k.partition().into(),
            id: k.id().into(),
            payload: t,
        };
        match expected {
            Some(v) => {
                self.0
                    .replace_item(k.partition().to_owned(), k.id(), data, Some(guard(v)))
                    .await
            }
            None => {
                self.0
                    .create_item(k.partition().to_owned(), k.id(), data, None)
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
        Ok(())
    }
    async fn remove(&self, k: &Key, v: &Etag) -> Result<()> {
        self.0
            .delete_item(k.partition().to_owned(), k.id(), Some(guard(v)))
            .await
            .map_err(failure)?;
        Ok(())
    }
}
