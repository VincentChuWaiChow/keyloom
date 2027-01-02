//! What each service can hold. A value is refused here, before any request, or it can be read back.
use crate::{Entity, Error};
use serde::{
    Serialize, Serializer,
    de::DeserializeOwned,
    ser::{self, Error as _},
};
use serde_json::Value;
use std::{
    collections::HashSet,
    fmt::{self, Write},
    hash::{DefaultHasher, Hash, Hasher},
    sync::LazyLock,
};

type Result<T, E = Error> = std::result::Result<T, E>;

/// MongoDB documents 100 levels and serde_json reads 127. Four are left for the row around the entity.
const MAX_DEPTH: usize = 96;

/// serde_json writes a number as a struct with this name when any crate in the build turns on its
/// `arbitrary_precision` feature. The Oracle SDK does.
pub(crate) const NUMBER: &str = "$serde_json::private::Number";
const RAW: &str = "$serde_json::private::RawValue";
/// bson 2.15 turns a map with one of these names into another type, on write or on read.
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
/// Cosmos adds a field to an object that holds one of these. A struct ignores it, a map does not.
const COSMOS_SYSTEM: [&str; 4] = ["_etag", "_rid", "_self", "_ts"];
const COSMOS_ADDS: &str = "_attachments";

/// What one service can hold.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The smallest and the largest integer. None means that text holds every integer.
    integers: Option<(i128, i128)>,
    /// Whether NaN and infinity survive. JSON turns them into null.
    non_finite: bool,
    /// Whether the values become BSON: string map keys, no 128-bit integers, no Extended JSON.
    bson: bool,
    /// Whether the service parses the value instead of keeping its text.
    parsed: bool,
    /// Whether Cosmos DB adds a field to an object that has one of its own names.
    cosmos_system: bool,
    /// Whether DynamoDB keeps each field as an attribute of its own. Its numbers are decimals.
    typed: bool,
    /// Containers inside each other, with the entity itself as level 1.
    depth: usize,
    /// The largest record in bytes.
    bytes: usize,
    /// The most bytes that both parts of the key take together.
    key_bytes: usize,
}
const EXACT_DOUBLE: i128 = (1 << 53) - 1;
impl Limits {
    /// JSON text of any size. For a service whose size limit depends on an edition or a quota.
    pub const TEXT: Self = Self {
        integers: None,
        non_finite: false,
        bson: false,
        parsed: false,
        cosmos_system: false,
        typed: false,
        depth: MAX_DEPTH,
        bytes: usize::MAX,
        key_bytes: usize::MAX,
    };
    pub(crate) const DYNAMODB: Self = Self {
        bytes: 400 << 10,
        ..Self::TEXT
    };
    /// DynamoDB documents 38 digits and 32 levels, of which the last one can only be a scalar. A
    /// parsed number has 64 bits, so an integer beyond that would become a float.
    pub(crate) const DYNAMODB_TYPED: Self = Self {
        integers: Some((i64::MIN as i128, u64::MAX as i128)),
        parsed: true,
        typed: true,
        depth: 31,
        ..Self::DYNAMODB
    };
    /// Microsoft documents every number as an IEEE 754 double. The emulator keeps more than that.
    pub(crate) const COSMOS: Self = Self {
        integers: Some((-EXACT_DOUBLE, EXACT_DOUBLE)),
        parsed: true,
        cosmos_system: true,
        bytes: 2 << 20,
        ..Self::TEXT
    };
    pub(crate) const MONGODB: Self = Self {
        integers: Some((i64::MIN as i128, i64::MAX as i128)),
        non_finite: true,
        bson: true,
        parsed: true,
        bytes: 16 << 20,
        ..Self::TEXT
    };
    /// The strictest rule of every service, apart from typed attributes on DynamoDB. An entity that
    /// passes can move to any of them. One KiB of the DynamoDB item is left for the key and the
    /// fields beside the payload.
    pub const PORTABLE: Self = Self {
        non_finite: false,
        integers: Self::COSMOS.integers,
        cosmos_system: true,
        bytes: Self::DYNAMODB.bytes - 1024,
        key_bytes: 64,
        ..Self::MONGODB
    };
    /// The most bytes of JSON text for the entity. The key and the other fields of a row come on top.
    /// The limits of `aws::DynamoDbTyped` count the size as typed attributes, and the text can be longer.
    pub const fn with_max_bytes(self, bytes: usize) -> Self {
        Self { bytes, ..self }
    }
    /// The most bytes of partition and id together, without a separator.
    pub const fn with_max_key_bytes(self, key_bytes: usize) -> Self {
        Self { key_bytes, ..self }
    }
    /// The smallest and the largest integer, also inside a `serde_json::Value`.
    pub const fn with_integers(self, min: i64, max: i64) -> Self {
        let integers = Some((min as i128, max as i128));
        Self { integers, ..self }
    }
    /// Runs every step of a write of JSON text except the request: values, size, decoding, key and
    /// comparison. It does not know the index attributes. Typed attributes have to pass as JSON text
    /// too, because the in-memory store keeps that, so it can refuse one that DynamoDB would store.
    pub fn check<T: Entity>(&self, entity: &T) -> Result<()> {
        JsonText(*self).marshal(entity).map(drop)
    }
}

/// A refusal that concerns no single field.
pub(crate) fn whole(reason: impl fmt::Display) -> Error {
    at(String::new(), reason.to_string())
}
fn at(mut path: String, reason: String) -> Error {
    if path.is_empty() {
        path = "the record".into();
    }
    Error::Unstorable { path, reason }
}
impl Limits {
    pub(crate) fn fits(&self, bytes: usize) -> Result<()> {
        if bytes <= self.bytes {
            return Ok(());
        }
        let max = self.bytes;
        Err(whole(format!("it takes {bytes} bytes, more than {max}")))
    }
    /// The entity as JSON text, checked and measured, but not decoded yet.
    pub(crate) fn text(&self, value: &impl Serialize) -> Result<String> {
        self.walk(value)?;
        let text = serde_json::to_string(value).map_err(encoding)?;
        if !self.typed {
            self.fits(text.len())?;
        }
        Ok(text)
    }
    /// The entity as typed attributes, still as JSON, with its text and its size.
    pub(crate) fn typed(&self, value: &impl Serialize) -> Result<(String, Value, usize)> {
        let text = self.text(value)?;
        let mut typed = serde_json::from_str(&text).map_err(encoding)?;
        if !matches!(typed, Value::Object(_)) {
            return Err(whole("typed attributes need a struct or a map"));
        }
        each_number(&mut typed, &decimal);
        let bytes = typed_size(&typed);
        self.fits(bytes)?;
        Ok((text, typed, bytes))
    }
    /// Fails at the first part of the value that the service cannot hold. Stores nothing.
    pub(crate) fn walk(&self, value: &impl Serialize) -> Result<()> {
        let mut check = Check {
            limits: self,
            path: String::new(),
            level: 0,
        };
        let checked = value.serialize(&mut check);
        checked.map_err(|Refusal(reason)| at(check.path, reason))
    }
}

/// Turns an entity into what an adapter stores, and back.
pub trait Marshaler {
    type Stored;
    /// Fails with `Unstorable` unless `unmarshal` gives the entity back. Call `Limits::check` first,
    /// because decoding alone does not notice that `Some(NaN)` became `None`. Then decode the stored
    /// form, compare the key, and check that the decoded entity writes the same JSON.
    fn marshal<T: Entity>(&self, value: &T) -> Result<Self::Stored>;
    fn unmarshal<T: Entity>(&self, stored: Self::Stored) -> Result<T>;
}
impl Limits {
    /// The last check of a write. A skipped field without a default would otherwise become a record
    /// that nobody can read, replace or delete. `text` is the entity as JSON, whatever is stored.
    /// `read` decodes the stored form.
    pub(crate) fn prove<T: Entity, E: fmt::Display>(
        &self,
        value: &T,
        text: &str,
        read: impl FnOnce() -> Result<T, E>,
    ) -> Result<()> {
        let key = value.key()?;
        let bytes = key.partition().len() + key.id().len();
        if bytes > self.key_bytes {
            let max = self.key_bytes;
            let reason = format!("it takes {bytes} bytes, more than {max}");
            return Err(at("the key".into(), reason));
        }
        let decoded = read().map_err(|e| {
            // Errors are often logged, and most messages of Serde quote a value. These two do not.
            let e = e.to_string();
            let names = ["missing field `", "duplicate field `"];
            let known = names.iter().any(|start| e.starts_with(start));
            let detail = if known {
                &e
            } else {
                "a type does not accept what it wrote"
            };
            whole(format!("it could not be read back: {detail}"))
        })?;
        if decoded.key().ok() != Some(key) {
            return Err(whole("it would be read back with another key"));
        }
        // Two flattened maps both take every entry, and then no longer pass as they are.
        self.walk(&decoded).map_err(|e| match e {
            Error::Unstorable { path, reason } => at(
                path,
                format!("it would be read back as a value that is refused: {reason}"),
            ),
            e => e,
        })?;
        // `Entity` does not require `PartialEq`, but what both write can be compared.
        let encode = |t: &T| serde_json::to_string(t).map_err(encoding);
        let again = encode(&decoded)?;
        if again == text {
            return Ok(());
        }
        let parse = |text: &str| {
            let mut value = serde_json::from_str(text).map_err(encoding)?;
            if self.cosmos_system {
                with_cosmos_fields(&mut value);
            }
            Ok::<Value, Error>(value)
        };
        let mut path = String::new();
        // A type that encrypts with a random nonce never writes the same text twice.
        if !differs(&parse(text)?, &parse(&again)?, &mut path) || encode(value)? != text {
            return Ok(());
        }
        Err(at(path, "it would be read back as another value".into()))
    }
}

/// Whether the decoded entity writes something else. The path then leads to the first such part.
fn differs(a: &Value, b: &Value, path: &mut String) -> bool {
    let back = path.len();
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            fields(a).any(|(name, a)| {
                path.truncate(back);
                push(path, name);
                b.get(name).is_none_or(|b| differs(a, b, path))
            }) || fields(b).any(|(name, b)| {
                path.truncate(back);
                push(path, name);
                // A flattened `Option` that was `None` comes back with empty fields.
                !b.is_null() && !a.contains_key(name)
            })
        }
        _ if a == b || same(a, b) => false,
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            a.iter().zip(b).enumerate().any(|(i, (a, b))| {
                path.truncate(back);
                let _ = write!(path, "[{i}]");
                differs(a, b, path)
            })
        }
        _ => true,
    }
}
/// The entry that Cosmos adds comes last, so that the path leads to the field that causes it.
fn fields(o: &serde_json::Map<String, Value>) -> impl Iterator<Item = (&String, &Value)> {
    let own = o.iter().filter(|(name, _)| *name != COSMOS_ADDS);
    own.chain(o.get_key_value(COSMOS_ADDS))
}
/// Whether two values differ only in the notation of numbers, the order of lists and of the words in
/// a text, and new nulls.
fn same(a: &Value, b: &Value) -> bool {
    let ((a, mut before), (b, mut after)) = (normal(a, true), normal(b, true));
    before.sort_unstable();
    after.sort_unstable();
    let mut after = after.into_iter();
    a == b && before.iter().all(|null| after.any(|other| other == *null))
}
/// The value as text, without what does not count, and one number for each field that is null. This
/// number stands for the name of the field and for everything around it, because the parts of a
/// `HashSet` have no other place. JSON in a text is parsed only once, because texts in texts could be
/// nested deeper than the stack allows.
fn normal(v: &Value, parse: bool) -> (String, Vec<u64>) {
    let (mut parts, mut nulls) = (Vec::new(), Vec::new());
    let mut part = |name: &str, v: &Value, parse: bool| {
        let (text, below) = normal(v, parse);
        if !below.is_empty() {
            // A long name above many nulls must not be hashed for each of them.
            let name = digest(name);
            nulls.extend(below.into_iter().map(|null| digest((name, null))));
        }
        text
    };
    let text = match v {
        Value::Array(a) => {
            parts.extend(a.iter().map(|v| part("", v, parse)));
            parts.sort_unstable();
            format!("[{}]", parts.join(","))
        }
        Value::Object(o) => {
            let fields = o.iter().filter(|(_, v)| !v.is_null());
            parts.extend(fields.map(|(name, v)| format!("{name:?}:{}", part(name, v, parse))));
            parts.sort_unstable();
            nulls.extend(
                o.iter()
                    .filter(|(_, v)| v.is_null())
                    .map(|(name, _)| digest(name)),
            );
            format!("{{{}}}", parts.join(","))
        }
        Value::Number(n) => number(n),
        // A `HashMap` that is stored as one text writes its entries in another order after each read.
        Value::String(text) => match serde_json::from_str(text) {
            Ok(v @ (Value::Array(_) | Value::Object(_))) if parse => {
                format!("text {}", part("", &v, false))
            }
            _ => format!("{:?}", words(text)),
        },
        v => v.to_string(),
    };
    if !nulls.is_empty() {
        let around = digest(&text);
        nulls
            .iter_mut()
            .for_each(|null| *null = digest((around, *null)));
    }
    (text, nulls)
}
fn digest(v: impl Hash) -> u64 {
    let mut hash = DefaultHasher::new();
    v.hash(&mut hash);
    hash.finish()
}
/// The words of a text and what separates them, in a fixed order.
fn words(text: &str) -> Vec<&str> {
    let between = |c: char| c.is_whitespace() || ",;:=|&\"'\\()[]{}".contains(c);
    let mut words: Vec<_> = text.split(between).chain(text.matches(between)).collect();
    words.sort_unstable();
    words
}
/// The number as text, without its notation.
fn number(n: &serde_json::Number) -> String {
    // JSON has the shortest digits of a float. An integer with these digits can be another number.
    // No integer type goes beyond 2^128.
    let whole = as_float(n).and_then(|f| f.as_f64());
    let whole = whole.filter(|f| f.fract() == 0.0 && f.abs() < u128::MAX as f64);
    let text = whole.map_or_else(|| n.to_string(), |f| format!("{f:.0}"));
    let (digits, exponent) = digits(&text);
    let minus = text.starts_with('-') && !digits.is_empty();
    format!("{}{digits}e{exponent}", if minus { "-" } else { "" })
}
pub(crate) fn encoding(_: impl fmt::Display) -> Error {
    whole("its own `Serialize` failed")
}

/// The entity as JSON text. Five of the seven stores keep this text as it is.
#[derive(Clone, Copy, Debug)]
pub struct JsonText(pub Limits);
impl Marshaler for JsonText {
    type Stored = String;
    fn marshal<T: Entity>(&self, value: &T) -> Result<String> {
        // MongoDB stores NaN, but JSON text turns it into null.
        let limits = Limits {
            non_finite: false,
            ..self.0
        };
        let text = if limits.typed {
            let (text, typed, _) = limits.typed(value)?;
            limits.prove(value, &text, || from_typed(typed))?;
            text
        } else {
            limits.text(value)?
        };
        limits.prove(value, &text, || from_text(&text))?;
        if limits.cosmos_system {
            limits.prove(value, &text, || from_cosmos(&text))?;
        }
        Ok(text)
    }
    fn unmarshal<T: Entity>(&self, stored: String) -> Result<T> {
        Ok(from_text(&stored)?)
    }
}

/// With `arbitrary_precision`, the parser of serde_json hands out numbers as a map, and a tagged,
/// untagged or flattened f64 fails on that. A parsed `Value` hands out numbers in every build.
static ARBITRARY_PRECISION: LazyLock<bool> = LazyLock::new(|| {
    let number = serde_json::from_str::<Value>("1.50").map(|v| v.to_string());
    number.is_ok_and(|text| text == "1.50")
});
fn from_text<T: DeserializeOwned>(text: &str) -> serde_json::Result<T> {
    if !*ARBITRARY_PRECISION {
        return serde_json::from_str(text);
    }
    // A `Value` takes neither more than 127 levels, even in a `RawValue`, nor a private name.
    let Ok(mut value) = serde_json::from_str::<Value>(text) else {
        return serde_json::from_str(text);
    };
    // An f32 is written as 1.5e14 and an f64 as 150000000000000.0. Only the second form is handed
    // out as a number, so the notation changes here, and never the number.
    // An integer beyond 64 bits stays one, because a u128 does not accept a float.
    each_number(&mut value, &as_float);
    // The buffer behind tagged, untagged and flattened types takes no integer beyond 64 bits. The
    // parser hands such a number out as a map, and a `Value` accepts that.
    T::deserialize(&value).or_else(|_| serde_json::from_str(text))
}
/// A number that is written as a float, in the notation of an f64, if that has the same digits.
fn as_float(n: &serde_json::Number) -> Option<serde_json::Number> {
    // Other builds parse -0 as a float too.
    let text = n.to_string();
    if text != "-0" && !text.contains(['.', 'e', 'E']) {
        return None;
    }
    let f = serde_json::Number::from_f64(n.as_f64()?)?;
    (digits(&f.to_string()) == digits(&text)).then_some(f)
}
fn each_number(v: &mut Value, change: &impl Fn(&serde_json::Number) -> Option<serde_json::Number>) {
    match v {
        Value::Array(a) => a.iter_mut().for_each(|v| each_number(v, change)),
        Value::Object(o) => o.values_mut().for_each(|v| each_number(v, change)),
        Value::Number(n) => {
            if let Some(m) = change(n) {
                *n = m;
            }
        }
        _ => {}
    }
}
/// The number as an f64, unless it is an integer already.
fn float(n: &serde_json::Number) -> Option<serde_json::Number> {
    let integer = n.is_i64() || n.is_u64();
    (!integer).then(|| serde_json::Number::from_f64(n.as_f64()?))?
}
/// For Cosmos DB, which writes numbers its own way: 1E2 for 100.0 and 100000000000000000 for 1e17.
pub(crate) fn from_parsed<T: DeserializeOwned>(mut value: Value) -> serde_json::Result<T> {
    // A write refuses integers beyond an exact double, so one that comes back was a float. The
    // emulator sends its exact value in the binary form, and its shortest digits with zeros as text.
    // Records of older versions can still hold such integers in integer fields.
    let beyond = std::cell::Cell::new(false);
    let float_again = |n: &serde_json::Number| {
        let i = n.as_i64().map(i128::from).or(n.as_u64().map(i128::from))?;
        let f = n.as_f64()?;
        let number = serde_json::Number::from_f64(f)?;
        let same = f as i128 == i || digits(&number.to_string()) == digits(&n.to_string());
        (same && i.abs() > EXACT_DOUBLE).then_some(number)
    };
    each_number(&mut value, &|n| {
        beyond.set(beyond.get() || float_again(n).is_some());
        float(n)
    });
    if beyond.get() {
        let mut floats = value.clone();
        each_number(&mut floats, &float_again);
        if let Ok(t) = T::deserialize(&floats) {
            return Ok(t);
        }
    }
    T::deserialize(&value)
}
/// The number as DynamoDB can return it, without the point of 1.0 and the sign of -0.0. A whole `f64`
/// gets its exact value, because JSON has only its shortest digits, and those can be another integer.
/// An `f32` cannot be told apart here, so its shortest digits count.
fn decimal(n: &serde_json::Number) -> Option<serde_json::Number> {
    if let Some(i) = n.as_i64() {
        return Some(i.into());
    }
    if let Some(i) = n.as_u64() {
        return Some(i.into());
    }
    let f = n.as_f64()?;
    match f {
        _ if f.fract() != 0.0 => serde_json::Number::from_f64(f),
        ..0.0 if f >= i64::MIN as f64 => Some((f as i64).into()),
        0.0.. if f < u64::MAX as f64 => Some((f as u64).into()),
        _ => serde_json::Number::from_f64(f),
    }
}
/// Decodes typed attributes that were turned into JSON.
pub(crate) fn from_typed<T: DeserializeOwned>(mut value: Value) -> serde_json::Result<T> {
    // The SDK returns the entries of a map in a random order, and `serde_json/preserve_order` would
    // keep it. Some types can only be read in one order.
    value.sort_all_objects();
    each_number(&mut value, &decimal);
    T::deserialize(&value)
}
/// The bytes that DynamoDB counts for a value. The documentation calls the size of a number
/// approximate. DynamoDB Local counts one byte, one for each pair of digits around the decimal point,
/// and one for a minus.
/// <https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/CapacityUnitCalculations.html>
fn typed_size(v: &Value) -> usize {
    match v {
        Value::Null | Value::Bool(_) => 1,
        Value::Number(n) => {
            let text = n.to_string();
            let (digits, exponent) = digits(&text);
            let odd = exponent.rem_euclid(2) as usize;
            1 + (digits.len() + odd).div_ceil(2) + usize::from(text.starts_with('-'))
        }
        Value::String(s) => s.len(),
        Value::Array(a) => 3 + a.iter().map(|v| 1 + typed_size(v)).sum::<usize>(),
        Value::Object(o) => {
            let entries = o.iter().map(|(name, v)| 1 + name.len() + typed_size(v));
            3 + entries.sum::<usize>()
        }
    }
}
/// Decodes the text in the form in which Cosmos DB returns it.
pub(crate) fn from_cosmos<T: DeserializeOwned>(text: &str) -> serde_json::Result<T> {
    let mut value = serde_json::from_str(text)?;
    each_number(&mut value, &|n| {
        let whole = float(n)?.as_f64().filter(|f| f.fract() == 0.0)?;
        (whole.abs() < i64::MAX as f64).then(|| (whole as i64).into())
    });
    with_cosmos_fields(&mut value);
    from_parsed(value)
}
/// Cosmos DB adds a field to every nested object that has one of its own names, unless it is there.
/// A struct with `deny_unknown_fields` could not be read after that.
fn with_cosmos_fields(v: &mut Value) {
    match v {
        Value::Array(a) => a.iter_mut().for_each(with_cosmos_fields),
        Value::Object(o) => {
            o.values_mut().for_each(with_cosmos_fields);
            if COSMOS_SYSTEM.iter().any(|name| o.contains_key(*name)) {
                o.entry(COSMOS_ADDS).or_insert("attachments/".into());
            }
        }
        _ => {}
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct Refusal(String);
impl ser::Error for Refusal {
    /// The message is from a `Serialize` outside Keyloom and can quote the value.
    fn custom<T: fmt::Display>(_: T) -> Self {
        Refusal("its own `Serialize` failed".into())
    }
}
type Checked = Result<(), Refusal>;
fn refuse<T>(reason: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal(reason.into()))
}

fn twice(name: &str) -> Checked {
    refuse(format!("the name {name:?} occurs twice in one object"))
}

/// Adds a name to a path: `group.name`, or `group["other name"]`.
fn push(path: &mut String, name: &str) {
    let word = !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    let _ = match (word, path.len()) {
        (false, _) => write!(path, "[{name:?}]"),
        (true, 0) => write!(path, "{name}"),
        (true, _) => write!(path, ".{name}"),
    };
}

/// Walks a value the way an encoder does, and keeps nothing but the position.
struct Check<'l> {
    limits: &'l Limits,
    /// After a refusal this stays at the part that was refused.
    path: String,
    level: usize,
}
impl Check<'_> {
    fn integer(&self, v: impl TryInto<i128>) -> Checked {
        let Some((min, max)) = self.limits.integers else {
            return Ok(());
        };
        if v.try_into().is_ok_and(|v| (min..=max).contains(&v)) {
            return Ok(());
        }
        refuse(format!("an integer must be from {min} to {max}"))
    }
    fn wide(&self) -> Checked {
        if self.limits.bson {
            return refuse("BSON has no 128-bit integers");
        }
        Ok(())
    }
    fn float(&self, v: f64) -> Checked {
        if !v.is_finite() && !self.limits.non_finite {
            return refuse("NaN and infinity cannot be stored");
        }
        if self.limits.typed && v != 0.0 && !(1e-130..1e126).contains(&v.abs()) {
            return refuse("a number on DynamoDB must be 0, or from 1e-130 to below 1e126");
        }
        Ok(())
    }
    /// A number from a `serde_json::Value`, as text.
    fn number(&self, text: &str) -> Checked {
        let v: f64 = text.parse().map_err(Refusal::custom)?;
        if v.is_infinite() {
            return refuse("the number is beyond the range of an f64");
        }
        self.float(v)?;
        if !text.contains(['.', 'e', 'E']) {
            return self.integer(text.parse().unwrap_or(i128::MAX));
        }
        // The number that comes back has the digits that serde_json gives this f64. Rust itself can
        // choose others: 562949953421312.25 is ...12.2 in one and ...12.3 in the other.
        let stored = serde_json::Number::from_f64(v).map(|n| digits(&n.to_string()));
        if self.limits.parsed && stored.is_some_and(|stored| digits(text) != stored) {
            return refuse("it has more digits than an f64 holds");
        }
        Ok(())
    }
    fn name(&self, name: &str) -> Checked {
        let l = self.limits;
        if name == NUMBER {
            return refuse("the name is reserved by serde_json");
        }
        if l.bson && name.contains('\0') {
            return refuse("a BSON name cannot contain NUL");
        }
        if l.bson && EXTENDED_JSON.contains(&name) {
            return refuse("bson reads this name as another type");
        }
        if l.typed && !(1..=u16::MAX as usize).contains(&name.len()) {
            return refuse("the name of an attribute needs 1 to 65535 bytes");
        }
        Ok(())
    }
    fn named(&mut self, name: &str, value: &(impl Serialize + ?Sized)) -> Checked {
        let back = self.path.len();
        push(&mut self.path, name);
        self.name(name)?;
        value.serialize(&mut *self)?;
        self.path.truncate(back);
        Ok(())
    }
}
/// The significant digits and the exponent, so that 1.50 equals 1.5 and 100.0 equals 1e2.
fn digits(text: &str) -> (String, i64) {
    let (mantissa, exponent) = text.split_once(['e', 'E']).unwrap_or((text, "0"));
    let (whole, part) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all = format!("{}{part}", whole.trim_start_matches('-'));
    let significant = all.trim_end_matches('0');
    let zeros = (all.len() - significant.len()) as i64;
    let digits = significant.trim_start_matches('0').to_owned();
    if digits.is_empty() {
        return (digits, 0);
    }
    // An exponent that does not fit belongs to 0 or to a number beyond an f64.
    let exponent = exponent.parse::<i32>().map_or(i64::MAX / 2, i64::from);
    (digits, exponent - part.len() as i64 + zeros)
}

/// The parts of one container.
struct Parts<'c, 'l> {
    check: &'c mut Check<'l>,
    kind: Kind,
    back: (usize, usize),
    next: usize,
    name: String,
    /// The names so far. A flattened map can repeat a field, and a tagged enum can repeat its tag.
    /// Only one of the two would be kept.
    fields: Vec<&'static str>,
    keys: HashSet<String>,
}
#[derive(PartialEq)]
enum Kind {
    Plain,
    Number,
    /// JSON that somebody else wrote, as text.
    Raw,
    /// A type of the bson crate, which names its struct and its field `$date`.
    Bson,
}
impl<'c, 'l> Parts<'c, 'l> {
    fn new(check: &'c mut Check<'l>, kind: Kind, variant: Option<&str>) -> Result<Self, Refusal> {
        let back = (check.path.len(), check.level);
        // The name of a variant is an object around its values. A number is no container.
        let container = !matches!(kind, Kind::Number | Kind::Raw);
        check.level += usize::from(container) + usize::from(variant.is_some());
        let depth = check.limits.depth;
        if check.level > depth {
            return refuse(format!("it is nested deeper than {depth} levels"));
        }
        if let Some(name) = variant {
            check.name(name)?;
            push(&mut check.path, name);
        }
        Ok(Self {
            check,
            kind,
            back,
            next: 0,
            name: String::new(),
            fields: Vec::new(),
            keys: HashSet::new(),
        })
    }
    fn element(&mut self, value: &(impl Serialize + ?Sized)) -> Checked {
        let back = self.check.path.len();
        let _ = write!(self.check.path, "[{}]", self.next);
        self.next += 1;
        value.serialize(&mut *self.check)?;
        self.check.path.truncate(back);
        Ok(())
    }
    fn field(&mut self, name: &str, value: &(impl Serialize + ?Sized)) -> Checked {
        match self.kind {
            Kind::Plain => self.check.named(name, value),
            Kind::Bson if name == "$scope" => value.serialize(&mut *self.check),
            Kind::Bson if name.starts_with('$') => Ok(()),
            Kind::Bson => self.check.named(name, value),
            Kind::Number => self.check.number(&key(value)?.0),
            Kind::Raw if self.check.limits.parsed => {
                refuse("`RawValue` is text, and the service stores no text")
            }
            Kind::Raw => {
                let text = key(value)?.0;
                // With `arbitrary_precision`, a `Value` takes such a map as a number.
                if text.contains("\"$serde_json::private::") {
                    return refuse("serde_json reads a private name in it as another type");
                }
                let Ok(inner) = serde_json::from_str::<Value>(&text) else {
                    return refuse("serde_json cannot read this `RawValue`");
                };
                inner.serialize(&mut *self.check)
            }
        }
    }
    fn done(self) -> Checked {
        self.check.path.truncate(self.back.0);
        self.check.level = self.back.1;
        Ok(())
    }
}
/// The text of a map key, and whether it was a string. The same types as in serde_json.
fn key(value: &(impl Serialize + ?Sized)) -> Result<(String, bool), Refusal> {
    let text = serde_json::to_string(value).map_err(Refusal::custom)?;
    match text.as_bytes().first() {
        Some(b'"') => Ok((serde_json::from_str(&text).map_err(Refusal::custom)?, true)),
        Some(b'[' | b'{' | b'n') | None => refuse("a map key of this type cannot be stored"),
        _ => Ok((text, false)),
    }
}

macro_rules! scalars {
    ($($f:ident($t:ty) $(: $($rule:ident)+)?;)*) => { $(
        fn $f(self, _v: $t) -> Checked { $( $( scalars!(self _v $rule); )+ )? Ok(()) }
    )* };
    ($s:ident $v:ident wide) => { $s.wide()? };
    ($s:ident $v:ident integer) => { $s.integer($v)? };
    ($s:ident $v:ident float) => { $s.float(f64::from($v))? };
}
type Open<'c, 'l> = Result<Parts<'c, 'l>, Refusal>;
impl<'c, 'l> Serializer for &'c mut Check<'l> {
    type Ok = ();
    type Error = Refusal;
    type SerializeSeq = Parts<'c, 'l>;
    type SerializeTuple = Parts<'c, 'l>;
    type SerializeTupleStruct = Parts<'c, 'l>;
    type SerializeTupleVariant = Parts<'c, 'l>;
    type SerializeMap = Parts<'c, 'l>;
    type SerializeStruct = Parts<'c, 'l>;
    type SerializeStructVariant = Parts<'c, 'l>;
    scalars! {
        serialize_bool(bool); serialize_char(char); serialize_str(&str);
        serialize_i8(i8): integer; serialize_i16(i16): integer; serialize_i32(i32): integer;
        serialize_u8(u8): integer; serialize_u16(u16): integer; serialize_u32(u32): integer;
        serialize_i64(i64): integer; serialize_u64(u64): integer;
        serialize_i128(i128): wide integer; serialize_u128(u128): wide integer;
        serialize_f32(f32): float; serialize_f64(f64): float;
    }
    /// JSON stores bytes as an array of numbers.
    fn serialize_bytes(self, _: &[u8]) -> Checked {
        Parts::new(self, Kind::Plain, None)?.done()
    }
    fn serialize_none(self) -> Checked {
        Ok(())
    }
    fn serialize_some<T: Serialize + ?Sized>(self, v: &T) -> Checked {
        v.serialize(self)
    }
    fn serialize_unit(self) -> Checked {
        Ok(())
    }
    fn serialize_unit_struct(self, _: &'static str) -> Checked {
        Ok(())
    }
    fn serialize_unit_variant(self, _: &'static str, _: u32, _: &'static str) -> Checked {
        Ok(())
    }
    fn serialize_newtype_struct<T: Serialize + ?Sized>(self, _: &'static str, v: &T) -> Checked {
        v.serialize(self)
    }
    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        v: &T,
    ) -> Checked {
        let mut parts = Parts::new(self, Kind::Plain, None)?;
        parts.field(variant, v)?;
        parts.done()
    }
    fn serialize_seq(self, _: Option<usize>) -> Open<'c, 'l> {
        Parts::new(self, Kind::Plain, None)
    }
    fn serialize_tuple(self, _: usize) -> Open<'c, 'l> {
        Parts::new(self, Kind::Plain, None)
    }
    fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Open<'c, 'l> {
        Parts::new(self, Kind::Plain, None)
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Open<'c, 'l> {
        Parts::new(self, Kind::Plain, Some(variant))
    }
    fn serialize_map(self, _: Option<usize>) -> Open<'c, 'l> {
        Parts::new(self, Kind::Plain, None)
    }
    fn serialize_struct(self, name: &'static str, _: usize) -> Open<'c, 'l> {
        let kind = match name {
            NUMBER => Kind::Number,
            RAW => Kind::Raw,
            "$codeWithScope" => Kind::Bson,
            _ if EXTENDED_JSON.contains(&name) => Kind::Bson,
            _ => Kind::Plain,
        };
        Parts::new(self, kind, None)
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Open<'c, 'l> {
        Parts::new(self, Kind::Plain, Some(variant))
    }
}
macro_rules! elements {
    ($($trait:ident::$f:ident),*) => { $(
        impl ser::$trait for Parts<'_, '_> {
            type Ok = ();
            type Error = Refusal;
            fn $f<T: Serialize + ?Sized>(&mut self, v: &T) -> Checked { self.element(v) }
            fn end(self) -> Checked { self.done() }
        }
    )* };
}
elements!(
    SerializeSeq::serialize_element,
    SerializeTuple::serialize_element,
    SerializeTupleStruct::serialize_field,
    SerializeTupleVariant::serialize_field
);
macro_rules! fields {
    ($($trait:ident),*) => { $(
        impl ser::$trait for Parts<'_, '_> {
            type Ok = ();
            type Error = Refusal;
            fn serialize_field<T: Serialize + ?Sized>(&mut self, name: &'static str, v: &T) -> Checked {
                if self.kind == Kind::Plain {
                    if self.fields.contains(&name) {
                        return twice(name);
                    }
                    self.fields.push(name);
                }
                self.field(name, v)
            }
            fn end(self) -> Checked { self.done() }
        }
    )* };
}
fields!(SerializeStruct, SerializeStructVariant);
impl ser::SerializeMap for Parts<'_, '_> {
    type Ok = ();
    type Error = Refusal;
    fn serialize_key<T: Serialize + ?Sized>(&mut self, name: &T) -> Checked {
        let (name, string) = key(name)?;
        if self.check.limits.bson && !string {
            return refuse("a BSON map needs keys that are strings");
        }
        // A build with `arbitrary_precision` reads such a map as a number.
        if name.starts_with("$serde_json::private::") {
            return refuse(format!(
                "serde_json reads the name {name:?} as another type"
            ));
        }
        // The SDK sends no other key in its default, binary form.
        let integer = name.parse::<i128>().is_ok() || name.parse::<u128>().is_ok();
        if self.check.limits.cosmos_system && !string && !integer {
            return refuse("a map on Cosmos DB needs keys that are strings or integers");
        }
        if self.check.limits.cosmos_system && COSMOS_SYSTEM.contains(&&*name) {
            return refuse(format!(
                "Cosmos DB adds an entry to a map with the key {name:?}"
            ));
        }
        self.name = name;
        Ok(())
    }
    fn serialize_value<T: Serialize + ?Sized>(&mut self, v: &T) -> Checked {
        let name = std::mem::take(&mut self.name);
        if self.keys.contains(&name) {
            return twice(&name);
        }
        self.field(&name, v)?;
        self.keys.insert(name);
        Ok(())
    }
    fn end(self) -> Checked {
        self.done()
    }
}

#[cfg(test)]
mod tests {
    /// Counted on DynamoDB Local 3.3.2, with items that fill the limit exactly.
    #[test]
    fn the_size_of_typed_attributes() {
        let sizes = [
            (r#"null"#, 1),
            ("true", 1),
            (r#""\u00e9""#, 2),
            (r#"{"\u00e9": true}"#, 3 + 4),
            ("[]", 3),
            ("{}", 3),
            (r#"[null, "ab"]"#, 3 + 2 + 3),
            (r#"{"k001": true}"#, 3 + 6),
            ("0", 1),
            ("5", 2),
            ("-5", 3),
            ("99", 2),
            ("123", 3),
            ("120", 3),
            ("1200", 2),
            ("0.12", 2),
            ("1.2", 3),
            ("-1.2", 4),
            ("0.012", 3),
            ("12.34", 3),
            ("1.234", 4),
            ("1e-129", 2),
            ("1.5e-7", 2),
            ("1.5e-8", 3),
            ("12345678901234567", 10),
            ("-1234567890123456.7", 11),
        ];
        for (json, size) in sizes {
            let value = serde_json::from_str(json).unwrap();
            assert_eq!(super::typed_size(&value), size, "{json}");
        }
    }

    /// DynamoDB Local returns the numbers in a map as they were sent. Another server may not.
    #[test]
    fn numbers_of_typed_attributes() {
        let text = |f: f64| serde_json::to_string(&f).unwrap();
        let numbers = [
            ("1.0", "1".to_owned()),
            ("-0.0", "0".into()),
            ("1E2", "100".into()),
            ("1.50", "1.5".into()),
            ("-9007199254740993", "-9007199254740993".into()),
            ("9007199254740993", "9007199254740993".into()),
            ("-9223372036854775808.0", "-9223372036854775808".into()),
            ("18446744073709551615", "18446744073709551615".into()),
            // 2^64 is one more than the largest integer.
            ("18446744073709551616", text(2f64.powi(64))),
            ("1000000000000000000000", text(1e21)),
        ];
        for (sent, read) in numbers {
            let value = serde_json::from_str(sent).unwrap();
            let value: serde_json::Value = super::from_typed(value).unwrap();
            assert_eq!(value.to_string(), read, "{sent}");
        }
    }

    /// An older version stored such an integer on Cosmos DB. A write refuses it, so the table in
    /// `tests/values` cannot have it.
    #[test]
    fn a_large_integer_of_an_old_record_stays_one() {
        let id: i64 = super::from_parsed((1i64 << 60).into()).unwrap();
        assert_eq!(id, 1 << 60);
    }
}
