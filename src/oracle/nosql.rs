//! Oracle NoSQL Database. The table uses PRIMARY KEY (SHARD(pk), id).
use crate::{
    Backend, Entity, Error, Key, Limits, Result,
    marshal::{JsonText, Marshaler},
};
use oracle_nosql_rust_sdk::{
    DeleteRequest, GetRequest, Handle, PutRequest, Version,
    types::{Consistency, MapValue},
};

/// The cloud service limits the primary key. The size of a row depends on the server.
/// <https://docs.oracle.com/en/cloud/paas/nosql-cloud/dtddt/oracle-nosql-database-cloud-service-limits.html>
const CLOUD: Limits = Limits::TEXT.with_max_key_bytes(64);
pub struct OracleNosql {
    handle: Handle,
    table: String,
    codec: JsonText,
}
impl OracleNosql {
    /// Refuses to write a key of more than 64 bytes, because Oracle documents that limit for its
    /// cloud service.
    pub fn new(handle: Handle, table: impl Into<String>) -> Self {
        Self {
            handle,
            table: table.into(),
            codec: JsonText(CLOUD),
        }
    }
    /// [`Limits::TEXT`] fits a server of your own, which has no such limit. If Oracle raised yours,
    /// add [`Limits::with_max_key_bytes`].
    pub fn with_limits(self, limits: Limits) -> Self {
        let codec = JsonText(limits);
        Self { codec, ..self }
    }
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
        let (data, version) = match (r.row(), r.version()) {
            (None, None) => return Ok(None),
            // With an empty version the SDK would send an unconditional put or delete.
            (Some(data), Some(version)) if !version.is_empty() => (data, version),
            _ => return Err(Error::Corrupt),
        };
        let body = data.get_string("payload").ok_or(Error::Corrupt)?;
        Ok(Some((self.codec.unmarshal(body)?, version.clone())))
    }
    async fn write(&self, k: &Key, t: &T, expected: Option<&Version>) -> Result<Version> {
        let body = self.codec.marshal(t)?;
        let req = PutRequest::new(&self.table).value(row(k).string("payload", body));
        let req = match expected {
            Some(v) => req.if_version(v),
            None => req.if_absent(),
        };
        let res = req.execute(&self.handle).await.map_err(Error::storage)?;
        match res.version() {
            // The row is stored, but see `read` for what the SDK does with an empty version.
            Some(v) if v.is_empty() => Err(Error::storage(std::io::Error::other(
                "stored, no version in the response",
            ))),
            Some(v) => Ok(v.clone()),
            None => Err(Error::Conflict),
        }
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
