//! MongoDB protocol. Use an acknowledged write concern and shard on _id if sharded.
use crate::{Backend, Entity, Error, Key, Result, nonce};
use mongodb::{
    Collection,
    bson::{Document, doc, from_bson, to_bson},
    error::{ErrorKind, WriteFailure},
};

pub struct Mongo(pub Collection<Document>);
fn id(k: &Key) -> String {
    format!("{}#{}", k.partition(), k.id())
}
fn failure(e: mongodb::error::Error) -> Error {
    match &*e.kind {
        ErrorKind::Write(WriteFailure::WriteError(w)) if w.code == 11000 => Error::Conflict,
        ErrorKind::Command(c) if c.code == 11000 => Error::Conflict,
        _ => Error::storage(e),
    }
}
impl<T: Entity> Backend<T> for Mongo {
    type Version = String;
    async fn read(&self, k: &Key) -> Result<Option<(T, String)>> {
        let Some(mut row) = self
            .0
            .find_one(doc! {"_id":id(k)})
            .await
            .map_err(Error::storage)?
        else {
            return Ok(None);
        };
        let data = row.remove("payload").ok_or(Error::Corrupt)?;
        let v = row.get_str("rev").map_err(|_| Error::Corrupt)?.to_owned();
        Ok(Some((from_bson(data).map_err(Error::storage)?, v)))
    }
    async fn write(&self, k: &Key, t: &T, expected: Option<&String>) -> Result<String> {
        let rev = nonce();
        let row = doc! {"_id":id(k),"payload":to_bson(t).map_err(Error::storage)?,"rev":&rev};
        if let Some(v) = expected {
            let r = self
                .0
                .replace_one(doc! {"_id":id(k),"rev":v}, row)
                .await
                .map_err(failure)?;
            if r.matched_count != 1 {
                return Err(Error::Conflict);
            }
        } else {
            self.0.insert_one(row).await.map_err(failure)?;
        }
        Ok(rev)
    }
    async fn remove(&self, k: &Key, v: &String) -> Result<()> {
        let r = self
            .0
            .delete_one(doc! {"_id":id(k),"rev":v})
            .await
            .map_err(Error::storage)?;
        (r.deleted_count == 1).then_some(()).ok_or(Error::Conflict)
    }
}
