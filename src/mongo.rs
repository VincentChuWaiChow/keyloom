//! MongoDB protocol. Use an acknowledged write concern and shard on _id if sharded.
use crate::{
    Backend, Connect, Entity, Error, Key, Limits, Mapped, MongoDb, Result, Service,
    mapping::{checked, invalid, rule},
    marshal::{Marshaler, NUMBER, encoding},
    nonce,
};
use mongodb::{
    Collection, Database,
    bson::{Bson, Document, doc, from_bson, from_slice, to_bson, to_vec},
    error::{ErrorKind, WriteFailure},
};

const LIMITS: Limits = MongoDb::LIMITS;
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
/// With `arbitrary_precision`, serde_json writes a number as a struct. BSON gets a plain number.
fn plain(b: &mut Bson) {
    match b {
        Bson::Array(a) => a.iter_mut().for_each(plain),
        Bson::Document(d) => {
            let number = d.get_str(NUMBER).ok().and_then(|n| {
                // Other builds parse -0 as a float.
                let integer = n.parse().ok().filter(|_| n != "-0").map(Bson::Int64);
                integer.or_else(|| n.parse().ok().map(Bson::Double))
            });
            match number {
                Some(n) => *b = n,
                None => d.iter_mut().for_each(|(_, v)| plain(v)),
            }
        }
        _ => {}
    }
}

/// The entity as nested BSON. The adapter checks the size, because the limit counts the whole
/// document.
#[derive(Clone, Copy, Debug)]
pub struct BsonValue;
impl Marshaler for BsonValue {
    type Stored = Bson;
    fn marshal<T: Entity>(&self, t: &T) -> Result<Bson> {
        LIMITS.walk(t)?;
        let mut payload = to_bson(t).map_err(encoding)?;
        plain(&mut payload);
        // The driver reads names like `$oid` from the bytes, so the proof has to start there too.
        let bytes = to_vec(&doc! {"payload":&payload}).map_err(encoding)?;
        let read = || {
            let mut row = from_slice::<Document>(&bytes)?;
            from_bson(row.remove("payload").unwrap_or(Bson::Null))
        };
        LIMITS.prove(t, &serde_json::to_string(t).map_err(encoding)?, read)?;
        Ok(payload)
    }
    fn unmarshal<T: Entity>(&self, stored: Bson) -> Result<T> {
        from_bson(stored).map_err(Error::storage)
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
        Ok(Some((BsonValue.unmarshal(data)?, v)))
    }
    async fn write(&self, k: &Key, t: &T, expected: Option<&String>) -> Result<String> {
        let rev = nonce();
        let row = doc! {"_id":id(k),"payload":BsonValue.marshal(t)?,"rev":&rev};
        LIMITS.fits(to_vec(&row).map_err(encoding)?.len())?;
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

impl Connect for MongoDb {
    type Connection = Database;
    type Adapter<T: Mapped> = Mongo;
    fn accept_table<T: Mapped>(database: &Database, name: &str) -> Result<()> {
        checked::<Self>(name)?;
        // The limit counts `database.collection`, so the rule for the name alone cannot decide it.
        let fits = database.name().len() + 1 + name.len() <= 255;
        rule(fits, "at most 255 bytes together with the database name")
            .map_err(|rule| invalid::<Self>(name, rule))
    }
    async fn open<T: Mapped>(database: &Database, table: &str) -> Result<Mongo> {
        Ok(Mongo(database.collection(table)))
    }
}
