//! One row per value: a name, the value, and what JSON text, Cosmos DB and MongoDB do with it.
//!
//! JSON text stands for Memory, DynamoDB, Firestore, Bigtable and Oracle NoSQL. Where a row depends
//! on `precise`, the design accepts the change, or serde_json parses another value in that build.
use super::*;
use serde::{Deserializer, Serializer, de};
use serde_json::value::RawValue;
use std::result::Result;

const SAME: [Expect<'static>; 3] = [Same; 3];
/// Refused because the record as a whole does not read back.
const RECORD: Expect<'static> = No("the record");
type Map<V> = BTreeMap<String, V>;
fn map<V>(name: &str, v: V) -> Map<V> {
    [(name.to_owned(), v)].into()
}
fn text(s: &str) -> String {
    s.into()
}

macro_rules! types {
    ($($item:item)*) => { $( #[derive(Debug, Serialize, Deserialize)] $item )* };
}
macro_rules! rows {
    ($run:ident: $($name:expr => $v:expr, $columns:expr;)*) => {
        $( $run.row(&$name, $v, $columns).await; )*
    };
}

pub async fn every_row<S: Store>(run: &mut Run<S>) {
    floats(run).await;
    integers(run).await;
    numbers_in_a_value(run).await;
    names(run).await;
    names_of_cosmos(run).await;
    repeated_names(run).await;
    shapes(run).await;
    unreadable(run).await;
    records(run).await;
    #[cfg(feature = "mongo")]
    bson(run).await;
}

/// Accepts a float and no integer.
#[derive(Debug, Serialize)]
struct FloatOnly(f64);
impl<'de> Deserialize<'de> for FloatOnly {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl de::Visitor<'_> for Visitor {
            type Value = FloatOnly;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a float")
            }
            fn visit_f64<E>(self, v: f64) -> Result<FloatOnly, E> {
                Ok(FloatOnly(v))
            }
        }
        d.deserialize_f64(Visitor)
    }
}
types! {
    #[serde(untagged)]
    enum F32OrAny { F(f32), Any(Value) }
}

async fn floats<S: Store>(run: &mut Run<S>) {
    types! {
        struct Group { name: String, scores: Vec<Option<f64>> }
        #[serde(tag = "t")]
        enum Event { Goal { f: f32 } }
        #[serde(untagged)]
        enum Number { I(i64), F(f64) }
    }
    let nan = [None, Some(f64::NAN)].into();
    let nan = Group {
        name: text("hunter2"),
        scores: nan,
    };
    let (v, item) = (No("v"), No("v.scores[1]"));
    // serde_json writes this f32 as 1.5e14 and an f64 as 150000000000000.0.
    let long = 1.5e14f32;
    // Cosmos DB returns 1.0 as 1. Only `arbitrary_precision` lets a type like this read it.
    let strict = if precise() { Same } else { RECORD };
    rows! { run:
        "Some(NaN)" => nan, [item, item, Same];
        "an infinite f32" => f32::NEG_INFINITY, [v, v, Same];
        "-0.0" => -0.0f64, [Same, Reads("0.0"), Same];
        "f64" => [f64::MAX, f64::MIN_POSITIVE, 5e-324, 3.9285714285714293, 1.0], SAME;
        "whole f64" => [1e17, 1e21, 9223372036854775808.0], SAME;
        "f32" => [f32::MAX, 1e-45, 0.1], SAME;
        "f32 in a tagged enum" => [long, 0.1, 1.0].map(|f| Event::Goal { f }), SAME;
        "f32 in an untagged enum" => [long, 0.1].map(F32OrAny::F), SAME;
        "1.5 in a type without integers" => FloatOnly(1.5), SAME;
        "1.0 in a type without integers" => FloatOnly(1.0), [Same, strict, Same];
        "1.0 in an enum with an integer" => Number::F(1.0), [Same, Reads("I(1)"), Same];
        "2^60 in an enum with an integer" => Number::F((1u64 << 60) as f64), SAME;
        // Serde takes the first variant that matches.
        "1.5 behind another variant" => F32OrAny::Any(json!(1.5)), [Reads("F(1.5)"); 3];
        // The f32 would be infinite.
        "1e300 behind an f32" => F32OrAny::Any(json!(1e300)), [RECORD; 3];
    }
}

async fn integers<S: Store>(run: &mut Run<S>) {
    let v = No("v");
    let exact = (1i64 << 53) - 1;
    rows! { run:
        "2^53 - 1" => [-exact, exact], SAME;
        "2^53" => [exact, exact + 1], [Same, No("v[1]"), Same];
        "-2^53" => -exact - 1, [Same, v, Same];
        "i64::MIN" => i64::MIN, [Same, v, Same];
        "a secret i64" => 8_675_309_000_000_000_000i64, [Same, v, Same];
        "a secret u64" => 18_086_753_090_000_000_000u64, [Same, v, v];
        "a small u128" => 5u128, [Same, Same, v];
        "10^20 as a u128" => 10u128.pow(20), [Same, v, v];
        "u128::MAX" => u128::MAX, [Same, v, v];
        "i128::MIN" => i128::MIN, [Same, v, v];
    }
}

async fn numbers_in_a_value<S: Store>(run: &mut Run<S>) {
    types! {
        struct Flat { n: u8, #[serde(flatten)] rest: Map<Value> }
        #[serde(tag = "t")]
        enum Tagged { One { x: Value }, Two { f: f64, x: Value } }
        #[serde(untagged)]
        enum Untagged { Named { n: u8 }, Any(Value) }
    }
    let floats = [
        (1u64 << 60) as f64,
        3.460447456121841e16,
        (1u64 << 49) as f64 + 0.25,
    ];
    let whole = Reads(r#"Object {"f": Number(1), "g": Number(1.5)}"#);
    let i = No("v.i[1]");
    rows! { run:
        // The last one is 562949953421312.25. Rust and serde_json write it with other last digits.
        "floats beyond 2^53 in a Value" => json!(floats), SAME;
        "1.0 in a Value" => json!({"f": 1.0, "g": 1.5}), [Same, whole, Same];
        "i64::MIN in a Value" => json!({"i": [7, i64::MIN]}), [Same, i, Same];
        "u64::MAX in a Value" => json!({"i": [7, u64::MAX]}), [Same, i, i];
    }
    // Without `arbitrary_precision`, serde_json parses 10^20 as a float and drops digits.
    let precise = precise();
    let wide = |path| {
        if precise {
            [Same, No(path), No(path)]
        } else {
            SAME
        }
    };
    let n = || json("100000000000000000000");
    let flat = Flat {
        n: 1,
        rest: map("x", n()),
    };
    let [_, cosmos, mongo] = wide("v.x");
    let beside = if precise { RECORD } else { Same };
    // With it, a number keeps its notation until it is stored.
    let kept = Reads("Array [Number(1.5), Number(100.0), Number(-0.0)]");
    let whole = Reads("Array [Number(1.5), Number(100), Number(0)]");
    // Every build reads -0 as a float, or it would fit the integer in front.
    let zero = Untagged::Any(json(r#"{"a": 1, "n": -0}"#));
    let any = Reads(r#"Any(Object {"a": Number(1), "n": Number(-0.0)})"#);
    let first = Reads("Named { n: 0 }");
    rows! { run:
        "10^20 in a Value" => n(), wide("v");
        "10^20 in a flattened map" => flat, wide("v.x");
        "10^20 in a tagged enum" => Tagged::One { x: n() }, wide("v.x");
        "10^20 in an untagged enum" => Untagged::Any(n()), wide("v");
        "10^20 beside a tagged float" => Tagged::Two { f: 1.5, x: n() }, [beside, cosmos, mongo];
        "more digits than an f64" => json("0.12345678901234567890123"), wide("v");
        "other notations" => json("[1.50, 1E2, -0]"), [kept, whole, kept];
        "-0 in an untagged enum" => zero, [any, first, any];
    }
    // Only `arbitrary_precision` parses this number.
    if let Ok(huge) = serde_json::from_str::<Value>("[1e400]") {
        rows! { run: "1e400" => huge, [No("v[0]"); 3]; }
    }
}

/// bson 2.15 stores or reads a map with one of these names as another type.
const EXTENDED_JSON: [&str; 18] = [
    "$binary",
    "$code",
    "$date",
    "$dbPointer",
    "$maxKey",
    "$minKey",
    "$numberDecimal",
    "$numberDecimalBytes",
    "$numberDouble",
    "$numberInt",
    "$numberLong",
    "$oid",
    "$regularExpression",
    "$scope",
    "$symbol",
    "$timestamp",
    "$undefined",
    "$uuid",
];

async fn names<S: Store>(run: &mut Run<S>) {
    types! {
        struct Renamed { #[serde(rename = "$oid")] id: String }
    }
    for name in [
        "",
        "a.b",
        "$set",
        "$ref",
        "\"é\u{ffff}",
        "__proto__",
        "_id",
        "id",
    ] {
        rows! { run: format!("the name {name:?}") => json!({name: {name: 1}}), SAME; }
    }
    for name in EXTENDED_JSON {
        let path = format!("v[{name:?}]");
        rows! { run: name => map(name, text("hunter2")), [Same, Same, No(&path)]; }
    }
    let (v, oid) = (No("v"), No(r#"v["$oid"]"#));
    let nul = No(r#"v["a\0b"]"#);
    let private = |name| map(&format!("$serde_json::private::{name}"), text("8675309"));
    rows! { run:
        "$oid as a field" => Renamed { id: text("hunter2") }, [Same, Same, oid];
        "NUL in a name" => map("a\0b", 1), [Same, Same, nul];
        // A build with `arbitrary_precision` would read the first one as a number.
        "a private name for numbers" => private("Number"), [v; 3];
        "a private name for raw JSON" => private("RawValue"), [v; 3];
        "integers as keys" => BTreeMap::from([(-7, 1), (i64::MAX, 2)]), [Same, Same, v];
        "u128::MAX as a key" => BTreeMap::from([(u128::MAX, 1)]), [Same, Same, v];
        "a boolean as a key" => BTreeMap::from([(true, 1)]), [Same, v, v];
        "a list as a key" => BTreeMap::from([([1, 2], 3)]), [v; 3];
    }
    let keys = row("keys", BTreeMap::from([(Some(text("a")), 1)]));
    run.entity("an Option as a key", keys, S::OPTIONAL_KEYS, &[])
        .await;
}

async fn names_of_cosmos<S: Store>(run: &mut Run<S>) {
    types! {
        struct Own<A> { _etag: String, _rid: u8, _self: u8, _ts: u8, _attachments: A }
        struct LeftOut {
            _ts: u8,
            #[serde(skip_serializing_if = "Option::is_none")]
            _attachments: Option<String>,
        }
        #[serde(deny_unknown_fields)]
        struct Strict { _etag: String }
        enum Event { #[serde(rename = "_ts")] Time(u8) }
        struct Flat { _ts: u8, #[serde(flatten)] rest: Map<u8> }
    }
    fn own<A>(_attachments: A) -> Own<A> {
        Own {
            _etag: text("e"),
            _rid: 1,
            _self: 2,
            _ts: 3,
            _attachments,
        }
    }
    let as_key = [Same, No("v"), Same];
    for name in ["_etag", "_rid", "_self", "_ts"] {
        rows! { run: name => map(name, 1), as_key; }
    }
    let added = Reads(r#"LeftOut { _ts: 1, _attachments: Some("attachments/") }"#);
    rows! { run:
        "_attachments with a value" => own(7), SAME;
        "_attachments with null" => own(None::<u8>), SAME;
        "_attachments left out" => LeftOut { _ts: 1, _attachments: None }, [Same, added, Same];
        "_etag in a strict struct" => Strict { _etag: text("hunter2") }, [Same, RECORD, Same];
        "_ts as a variant" => Event::Time(1), [Same, RECORD, Same];
        "_ts beside a flattened map" => Flat { _ts: 1, rest: map("a", 2) }, as_key;
    }
}

async fn repeated_names<S: Store>(run: &mut Run<S>) {
    types! {
        struct Info { #[serde(rename = "type")] kind: Option<String> }
        #[serde(tag = "type")]
        enum Event { Created(Info), Deleted(Info) }
        struct Field { n: u8, #[serde(flatten)] rest: Map<u8> }
        struct Two { #[serde(flatten)] a: Map<u8>, #[serde(flatten)] b: Map<u8> }
        struct Author { by: u8 }
        struct MapFirst { #[serde(flatten)] rest: Map<u8>, #[serde(flatten)] author: Author }
        struct MapLast { #[serde(flatten)] author: Author, #[serde(flatten)] rest: Map<u8> }
        #[serde(tag = "kind")]
        enum Shape { Circle { r: u8 } }
        struct Beside { #[serde(flatten)] shape: Shape, #[serde(flatten)] rest: Map<Value> }
    }
    let info = Info {
        kind: Some(text("Deleted")),
    };
    let (author, rest) = (|| Author { by: 1 }, || map("n", 2));
    let beside = Beside {
        shape: Shape::Circle { r: 1 },
        rest: Map::new(),
    };
    rows! { run:
        "a repeated tag" => Event::Created(info), [No("v"); 3];
        "a map that repeats a field" => Field { n: 1, rest: rest() }, [No("v"); 3];
        // Serde gives a flattened map the entries of its neighbours too.
        "two flattened maps" => Two { a: rest(), b: map("m", 1) }, [RECORD; 3];
        "a map before a struct" => MapFirst { rest: rest(), author: author() }, [RECORD; 3];
        "a map after a struct" => MapLast { author: author(), rest: rest() }, SAME;
        "an empty map beside a tagged enum" => beside, [RECORD; 3];
    }
}

async fn shapes<S: Store>(run: &mut Run<S>) {
    types! {
        enum Plain { Unit, One(String), Two(u8, char), Named { a: Option<u8> } }
        #[serde(tag = "t", content = "c")]
        enum Adjacent { Unit, One(Option<u8>), Two(f32, char) }
        #[serde(tag = "t")]
        enum Tagged { Wide { n: u128 }, Keys { m: BTreeMap<u8, u8> } }
        struct Default { #[serde(skip)] #[allow(dead_code)] n: u8 }
    }
    let plain = Plain::Named { a: None };
    let plain = [
        Plain::Unit,
        Plain::One(text("")),
        Plain::Two(1, '\0'),
        plain,
    ];
    let adjacent = [Adjacent::Unit, Adjacent::One(None), Adjacent::Two(0.1, 'é')];
    let texts = [
        "\u{ffff}\u{2028}\0😀",
        "null",
        "1e5",
        "2026-12-25T18:00:00Z",
    ]
    .map(text);
    let bytes = std::ffi::CString::new([1, 255]).unwrap();
    let keys = Tagged::Keys { m: [(1, 2)].into() };
    let raw = |s: &str| RawValue::from_string(s.into()).unwrap();
    let parsed = Reads(r#"RawValue({"a":[2.5],"b":1})"#);
    let json_text = if precise() { parsed } else { Same };
    rows! { run:
        "an enum" => plain, SAME;
        "an adjacently tagged enum" => adjacent, SAME;
        "texts" => texts, SAME;
        "bytes" => bytes, SAME;
        "Some(None)" => Some(None::<u8>), [Reads("None"); 3];
        "a skipped field with a default" => Default { n: 5 }, [Reads("Default { n: 0 }"); 3];
        // Serde cannot read these two through the buffer behind a tagged type.
        "a u128 in a tagged enum" => Tagged::Wide { n: 5 }, [RECORD, RECORD, No("v.n")];
        "integers as keys in a tagged enum" => keys, [RECORD, RECORD, No("v.m")];
        "raw JSON" => raw(r#"{"a": [2.50], "b": 1}"#), [json_text, No("v"), No("v")];
        "raw 1e999" => raw("1e999"), [No("v"); 3];
    }
}

/// Writes a text and reads a number. The message of Serde would quote the text.
#[derive(Debug, Deserialize)]
struct Pin(#[allow(dead_code)] u32);
impl Serialize for Pin {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str("hunter2")
    }
}
#[derive(Debug, Deserialize)]
struct Fails;
impl Serialize for Fails {
    fn serialize<S: Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
        Err(serde::ser::Error::custom("cannot write hunter2"))
    }
}
fn borrowed<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    <&str>::deserialize(d).map(Into::into)
}
types! {
    struct SkippedKey { #[serde(skip_serializing, default = "other")] id: String }
}
fn other() -> String {
    text("other")
}
impl Entity for SkippedKey {
    fn key(&self) -> keyloom::Result<Key> {
        Key::new("P", &self.id)
    }
}

async fn unreadable<S: Store>(run: &mut Run<S>) {
    types! {
        struct Skipped { #[serde(skip_serializing)] #[allow(dead_code)] secret: String }
        struct Borrowed { #[serde(deserialize_with = "borrowed")] s: String }
        #[serde(rename = "$oid")]
        struct Disguised { #[serde(rename = "$oid")] id: String }
        #[serde(rename = "$date")]
        struct Dated { f: Option<f64> }
    }
    rows! { run:
        "NaN in a struct named like a date" => Dated { f: Some(f64::NAN) }, [No("v.f"), No("v.f"), Same];
        "a skipped field" => Skipped { secret: text("hunter2") }, [RECORD; 3];
        "a secret that does not decode" => Pin(1), [RECORD; 3];
        "a failing Serialize" => Fails, [No("v"); 3];
    }
    let key = SkippedKey { id: text("mine") };
    run.entity("a skipped key", key, RECORD, &["the record"])
        .await;
    let s = text("a");
    let borrowed = row("borrowed", Borrowed { s });
    run.entity("a borrowed text", borrowed, S::NOT_FROM_BSON, &[])
        .await;
    // The driver reads the names from the bytes and expects a valid id.
    let id = text("hunter2");
    let disguised = row("disguised", Disguised { id });
    run.entity(
        "a struct like an ObjectId",
        disguised,
        S::NOT_FROM_BSON,
        &[],
    )
    .await;
}

/// The depth, the key and the size of a whole record.
async fn records<S: Store>(run: &mut Run<S>) {
    types! {
        enum Steps { End, Next { step: Box<Steps> } }
    }
    // The entity is level 1. A variant with fields takes two levels.
    let lists = |n| (1..n).fold(json!([]), |inner, _| json!([inner]));
    let next = |step| Steps::Next {
        step: Box::new(step),
    };
    let steps = |n| (0..n).fold(Steps::End, |step, _| next(step));
    let raw = RawValue::from_string("[".repeat(96) + &"]".repeat(96)).unwrap();
    let in_lists = "v".to_owned() + &"[0]".repeat(95);
    let in_steps = "v".to_owned() + &".Next.step".repeat(47);
    let deep = No(&in_lists);
    rows! { run:
        "96 levels" => lists(95), SAME;
        "97 levels" => lists(96), [deep; 3];
        "96 levels with variants" => [steps(47)], SAME;
        "97 levels with variants" => steps(48), [No(&in_steps); 3];
        "97 levels of raw JSON" => raw, [deep, No("v"), No("v")];
    }

    // The other part of the key is `P`.
    let key = |n: usize| row(&"k".repeat(n - 1), 0);
    run.entity("a key of 64 bytes", key(64), Same, &[]).await;
    let too_long = &["the key"];
    run.entity("a key of 65 bytes", key(65), S::KEY_OF_65, too_long)
        .await;

    if let Some(n) = S::LONGEST_TEXT {
        let large = |n| row("large", "x".repeat(n));
        let (largest, larger) = (large(n - S::UNCOUNTED), large(n + 1));
        let not_portable = &["the record"];
        run.entity("the largest record", largest, Same, not_portable)
            .await;
        run.entity("a larger record", larger, RECORD, not_portable)
            .await;
    }
}

/// Types of the bson crate as fields. JSON text holds them as Extended JSON.
#[cfg(feature = "mongo")]
async fn bson<S: Store>(run: &mut Run<S>) {
    use mongodb::bson::{Bson, DateTime, Decimal128, JavaScriptCodeWithScope, doc, oid::ObjectId};
    let id = ObjectId::from_bytes([1; 12]);
    let price: Decimal128 = "1.50".parse().unwrap();
    let types = (id, DateTime::from_millis(-5), price);
    let small = Reads("Int32(5)");
    let read = format!("{:?}", doc! {"d": id});
    let read = Reads(&read);
    let scope = doc! {"f": f64::NAN};
    let code = JavaScriptCodeWithScope {
        code: text("hunter2"),
        scope,
    };
    let (oid, f) = (No(r#"v.d["$oid"]"#), No("v.f"));
    rows! { run:
        "types of bson" => types, SAME;
        "a small Int64" => Bson::Int64(5), [small, small, Same];
        "a document like an ObjectId" => doc! {"d": {"$oid": id.to_hex()}}, [read, read, oid];
        "NaN in the scope of code" => code, [f, f, Same];
    }
}
