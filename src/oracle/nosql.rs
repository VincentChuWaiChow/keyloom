//! Oracle NoSQL Database. The table uses PRIMARY KEY (SHARD(pk), id).
use crate::{Backend, Entity, Error, Key, Result};
use oracle_nosql_rust_sdk::{
    DeleteRequest, GetRequest, Handle, PutRequest, Version,
    types::{Consistency, MapValue},
};

pub struct OracleNosql {
    pub handle: Handle,
    pub table: String,
}
fn row(k: &Key) -> MapValue {
    MapValue::new().str("pk", k.partition()).str("id", k.id())
}

impl<T: Entity> Backend<T> for OracleNosql {
    type Version = Version;
    async fn read(&self, k: &Key) -> Result<Option<(T, Version)>> {
        let r = GetRequest::new(&self.table)
            .key(row(k))
            .consistency(Consistency::Absolute)
            .execute(&self.handle)
            .await
            .map_err(Error::storage)?;
        let Some(data) = r.row() else { return Ok(None) };
        let body = data.get_string("payload").ok_or(Error::Corrupt)?;
        Ok(Some((
            serde_json::from_str(&body)?,
            r.version().ok_or(Error::Corrupt)?.clone(),
        )))
    }
    async fn write(&self, k: &Key, t: &T, expected: Option<&Version>) -> Result<Version> {
        let req =
            PutRequest::new(&self.table).value(row(k).string("payload", serde_json::to_string(t)?));
        let req = match expected {
            Some(v) => req.if_version(v),
            None => req.if_absent(),
        };
        let res = req.execute(&self.handle).await.map_err(Error::storage)?;
        res.version().cloned().ok_or(Error::Conflict)
    }
    async fn remove(&self, k: &Key, v: &Version) -> Result<()> {
        let result = DeleteRequest::new(&self.table, row(k))
            .if_version(v)
            .execute(&self.handle)
            .await
            .map_err(Error::storage)?;
        result.success().then_some(()).ok_or(Error::Conflict)
    }
}
