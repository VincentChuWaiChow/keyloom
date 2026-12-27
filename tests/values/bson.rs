//! A type of the bson crate as a field is stored as that BSON type, not as the document that
//! Serde writes for it.
use super::*;
use keyloom::mongo::BsonValue;
use mongodb::bson::{
    Binary, Bson, DateTime, Decimal128, Document, Timestamp, Uuid, doc,
    oid::ObjectId,
    spec::{BinarySubtype, ElementType},
};

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Native {
    id: ObjectId,
    at: DateTime,
    maybe: Option<DateTime>,
    price: Decimal128,
    uuid: Uuid,
    bytes: Binary,
    time: Timestamp,
    any: Bson,
    list: Vec<ObjectId>,
    doc: Document,
    json: Value,
}
impl Entity for Native {
    fn key(&self) -> Result<Key> {
        Key::new("P", &self.id.to_hex())
    }
}

#[test]
fn types_of_bson_keep_their_stored_type() -> Result<()> {
    let id = ObjectId::from_bytes([1; 12]);
    let at = DateTime::from_millis(1_700_000_000_123);
    let v = Native {
        id,
        at,
        maybe: Some(DateTime::from_millis(-5)),
        price: "1.50".parse().unwrap(),
        uuid: Uuid::from_bytes([2; 16]),
        bytes: Binary {
            subtype: BinarySubtype::Generic,
            bytes: vec![0, 255],
        },
        time: Timestamp {
            time: 1,
            increment: 2,
        },
        any: Bson::DateTime(at),
        list: vec![id],
        doc: doc! {"id": id, "n": 5i64},
        json: json!([7, i64::MIN, 1.0]),
    };
    let stored = BsonValue.marshal(&v)?;
    let fields = stored.as_document().unwrap();
    let kind = |b: &Bson| b.element_type();
    for (name, expected) in [
        ("id", ElementType::ObjectId),
        ("at", ElementType::DateTime),
        ("maybe", ElementType::DateTime),
        ("price", ElementType::Decimal128),
        ("uuid", ElementType::Binary),
        ("bytes", ElementType::Binary),
        ("time", ElementType::Timestamp),
        ("any", ElementType::DateTime),
    ] {
        assert_eq!(kind(&fields[name]), expected, "{name}");
    }
    assert_eq!(
        kind(&fields.get_array("list").unwrap()[0]),
        ElementType::ObjectId
    );
    assert_eq!(fields.get_document("doc").unwrap(), &v.doc);
    // Numbers of a `Value` are plain numbers, also with `arbitrary_precision`.
    let numbers = fields.get_array("json").unwrap();
    let plain = [Bson::Int64(7), Bson::Int64(i64::MIN), Bson::Double(1.0)];
    assert_eq!(numbers[..], plain);
    assert_eq!(BsonValue.unmarshal::<Native>(stored)?, v);
    Ok(())
}
