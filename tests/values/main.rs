//! KL-14. Difficult values are stored so that they read back unchanged, or they are refused.
//!
//! `table.rs` has one row per value. The default build runs it in memory. The ignored tests in
//! `databases.rs` run the same table on the local databases.
use keyloom::{
    Backend, Entity, Error, Key, Limits, Memory, Repository, Result,
    marshal::{JsonText, Marshaler},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fmt::Debug};

#[cfg(feature = "mongo")]
mod bson;
mod compare;
mod databases;
mod table;
mod typed;

/// What a service does with a value.
#[derive(Clone, Copy)]
enum Expect<'a> {
    Same,
    /// An accepted change of the design. The text is what `Debug` prints for the value that is read.
    Reads(&'a str),
    /// Refused at this path.
    No(&'a str),
}
use Expect::{No, Reads, Same};

/// One database. The defaults are those of a service that keeps JSON text.
trait Store {
    const NAME: &'static str;
    /// The column of the table: 0 for JSON text, 1 for Cosmos DB, 2 for MongoDB.
    const COLUMN: usize = 0;
    /// The longest text that `v` can hold in a `Row` with the id `large`.
    const LONGEST_TEXT: Option<usize> = None;
    /// Bytes that the database adds to its own count of the largest record.
    const UNCOUNTED: usize = 0;
    /// What a key of 65 bytes does.
    const KEY_OF_65: Expect<'static> = Same;
    /// What `Limits::PORTABLE` cannot know: keys that the Cosmos SDK does not send in its binary
    /// form, and types that the bson crate does not read.
    const OPTIONAL_KEYS: Expect<'static> = Same;
    const NOT_FROM_BSON: Expect<'static> = Same;
    /// Whether each field is an attribute of its own.
    const TYPED: bool = false;
    /// What this database does with a row of the table.
    fn expected<'a>(_name: &str, columns: [Expect<'a>; 3]) -> Expect<'a> {
        columns[Self::COLUMN]
    }
    /// Every call returns the same table.
    fn backend<T: Entity + 'static>(&self) -> impl Backend<T>;
    async fn drop_table(self) -> Result<()>;
}

/// An entity around any value.
#[derive(Serialize, Deserialize)]
struct Row<V> {
    id: String,
    v: V,
}
impl<V: Serialize + DeserializeOwned + Send + Sync> Entity for Row<V> {
    fn key(&self) -> Result<Key> {
        Key::new("P", &self.id)
    }
}
impl<V: Debug> Debug for Row<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        self.v.fmt(f)
    }
}
fn row<V>(id: &str, v: V) -> Row<V> {
    Row { id: id.into(), v }
}

/// Refused rows hold one of these where they can. Neither may appear in an error.
const SECRETS: [&str; 2] = ["hunter2", "8675309"];

/// Runs rows on one database and collects what went wrong.
struct Run<S> {
    store: S,
    rows: usize,
    failures: Vec<String>,
}
type Checked = std::result::Result<(), String>;
impl<S: Store> Run<S> {
    async fn row<V>(&mut self, name: &str, v: V, columns: [Expect<'_>; 3])
    where
        V: Serialize + DeserializeOwned + Debug + Send + Sync + 'static,
    {
        let refused_at = columns.iter().filter_map(|c| match c {
            No(path) => Some(*path),
            _ => None,
        });
        let refused_at: Vec<_> = refused_at.collect();
        let row = row(&format!("row-{}", self.rows), v);
        let expected = S::expected(name, columns);
        self.entity(name, row, expected, &refused_at).await;
    }
    /// `refused_at` has the paths at which other databases refuse the entity. If it is empty, the
    /// entity is portable.
    async fn entity<T>(&mut self, name: &str, t: T, expected: Expect<'_>, refused_at: &[&str])
    where
        T: Entity + Debug + 'static,
    {
        self.rows += 1;
        let portable = match Limits::PORTABLE.check(&t) {
            Ok(()) if refused_at.is_empty() => Ok(()),
            result => refused(result, refused_at),
        };
        let stored = self.store_and_read(&t, expected).await;
        for (place, result) in [(S::NAME, stored), ("Limits::PORTABLE", portable)] {
            if let Err(e) = result {
                let e: String = e.chars().take(500).collect();
                self.failures.push(format!("{name} on {place}: {e}"));
            }
        }
    }
    async fn store_and_read<T>(&self, t: &T, expected: Expect<'_>) -> Checked
    where
        T: Entity + Debug + 'static,
    {
        let text = |e: Error| format!("{e:?}");
        let repo = Repository::<T, _>::new(self.store.backend());
        let key = t.key().map_err(text)?;
        let created = repo.create(t).await;
        let want = match expected {
            Same => format!("{t:?}"),
            Reads(other) => other.into(),
            No(path) => {
                refused(created, &[path])?;
                return match repo.get(&key).await.map_err(text)? {
                    None => Ok(()),
                    Some(row) => Err(format!("refused, but stored as {:?}", row.value)),
                };
            }
        };
        created.map_err(text)?;
        // The second read finds what the unchanged replace stored.
        for last in [false, true] {
            let row = repo.get(&key).await.map_err(text)?.ok_or("not stored")?;
            let found = format!("{:?}", row.value);
            if found != want {
                return Err(format!("reads back as {found}, not as {want}"));
            }
            let write = if last {
                repo.delete(&row).await
            } else {
                repo.replace(&row).await
            };
            write.map_err(text)?;
        }
        match repo.get(&key).await.map_err(text)? {
            None => Ok(()),
            Some(_) => Err("still there after the delete".into()),
        }
    }
}
fn refused(result: Result<()>, at: &[&str]) -> Checked {
    let Err(e @ Error::Unstorable { .. }) = &result else {
        return Err(format!("expected a refusal at {at:?}, got {result:?}"));
    };
    let text = format!("{e} {e:?}");
    if SECRETS.iter().any(|secret| text.contains(secret)) {
        return Err(format!("the error shows a value: {text}"));
    }
    match e {
        Error::Unstorable { path, .. } if at.contains(&&**path) => Ok(()),
        _ => Err(format!("expected a refusal at {at:?}, got {text}")),
    }
}

async fn every_value<S: Store>(store: S) -> Result<()> {
    let mut run = Run {
        store,
        rows: 0,
        failures: Vec::new(),
    };
    table::every_row(&mut run).await;
    if S::TYPED {
        typed::more_values(&mut run).await;
    }
    // The table goes first, because the assertion ends the test.
    run.store.drop_table().await?;
    let (rows, failures) = (run.rows, run.failures);
    println!("{rows} rows on {}", S::NAME);
    assert!(
        failures.is_empty(),
        "{} failures in {rows} rows\n{}",
        failures.len(),
        failures.join("\n")
    );
    Ok(())
}

struct InMemory;
impl Store for InMemory {
    const NAME: &'static str = "Memory";
    /// A new store for every row, because `Memory` cannot be shared.
    fn backend<T: Entity + 'static>(&self) -> impl Backend<T> {
        Memory::default()
    }
    async fn drop_table(self) -> Result<()> {
        Ok(())
    }
}
#[tokio::test]
async fn values_in_memory() -> Result<()> {
    every_value(InMemory).await
}

/// Whether serde_json keeps the digits of a number as text. The Oracle SDK turns that on.
fn precise() -> bool {
    json("1.50").to_string().ends_with('0')
}
fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "t")]
enum Tagged {
    F { f: f64, g: f32 },
}
#[derive(Serialize, Deserialize)]
struct Flattened {
    x: f64,
    y: f32,
}
#[derive(Serialize, Deserialize)]
struct Floats {
    f: f64,
    g: f32,
    tagged: Tagged,
    any: Value,
    #[serde(flatten)]
    flattened: Flattened,
}
impl Entity for Floats {
    fn key(&self) -> Result<Key> {
        Key::new("P", "floats")
    }
}
type Bits = ([u64; 4], [u32; 3]);
fn bits(v: &Floats) -> Bits {
    let (Tagged::F { f, g }, flat) = (&v.tagged, &v.flattened);
    let any = v.any["n"].as_f64().unwrap();
    (
        [v.f, *f, flat.x, any].map(f64::to_bits),
        [v.g, *g, flat.y].map(f32::to_bits),
    )
}
fn read_back<M: Marshaler>(codec: &M, v: &Floats) -> Result<Bits> {
    Ok(bits(&codec.unmarshal(codec.marshal(v)?)?))
}

/// The table has only the floats that somebody thought of.
#[test]
fn forty_thousand_floats_keep_every_bit() -> Result<()> {
    let (mut checked, mut f32s) = (0, 0);
    for i in 0u32..40_000 {
        let seed = Sha256::digest(i.to_be_bytes());
        let mut f = f64::from_be_bytes(seed[..8].try_into().unwrap());
        // Random bits are hardly ever a whole float or one with few decimals.
        if i % 2 == 1 {
            f = (f.to_bits() >> (i % 64)) as f64 / 4.0;
        }
        let mut g = f32::from_be_bytes(seed[8..12].try_into().unwrap());
        if !f.is_finite() {
            continue;
        }
        if g.is_finite() {
            f32s += 1;
        } else {
            g = 0.0;
        }
        let v = Floats {
            f,
            g,
            tagged: Tagged::F { f, g },
            any: json!({ "n": f }),
            flattened: Flattened { x: f, y: g },
        };
        let want = bits(&v);
        // This includes the form in which Cosmos DB returns the text.
        assert_eq!(read_back(&JsonText(Limits::PORTABLE), &v)?, want, "{f:e}");
        #[cfg(feature = "mongo")]
        assert_eq!(read_back(&keyloom::mongo::BsonValue, &v)?, want, "{f:e}");
        checked += 1;
    }
    println!("{checked} f64 and {f32s} f32");
    assert!(checked > 39_000 && f32s > 39_000);
    Ok(())
}

fn refusal(result: Result<()>) -> (String, String) {
    match result {
        Err(Error::Unstorable { path, reason }) => (path, reason),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn limits_of_an_application_replace_those_of_keyloom() -> Result<()> {
    let narrow = Limits::TEXT.with_integers(-1, 9);
    for ok in [-1, 9] {
        narrow.check(&row("a", ok))?;
    }
    for bad in [-2, 10] {
        let (path, reason) = refusal(narrow.check(&row("a", bad)));
        assert_eq!((&*path, &*reason), ("v", "an integer must be from -1 to 9"));
    }

    // The text is {"id":"a","v":"xxx"}, and the size counts bytes, not characters.
    let small = Limits::TEXT.with_max_bytes(20);
    small.check(&row("a", "xxx".to_owned()))?;
    let (path, reason) = refusal(small.check(&row("a", "xx\u{e9}".to_owned())));
    assert_eq!(path, "the record");
    assert_eq!(reason, "it takes 21 bytes, more than 20");

    let short = Limits::PORTABLE.with_max_key_bytes(4);
    short.check(&row("abc", 0))?;
    let (path, reason) = refusal(short.check(&row("abcd", 0)));
    assert_eq!(path, "the key");
    assert_eq!(reason, "it takes 5 bytes, more than 4");

    // One limit leaves the others as they are.
    let all = short.with_max_bytes(20).with_integers(0, 9);
    assert_eq!(refusal(all.check(&row("abcd", 0))).0, "the key");
    assert_eq!(refusal(all.check(&row("a", 10))).0, "v");
    assert_eq!(refusal(all.check(&row("a", f64::NAN))).0, "v");
    let long = row("a", "x".repeat(9));
    assert_eq!(refusal(all.check(&long)).0, "the record");
    Ok(())
}

/// A write refuses these now, but an older version can have stored them.
#[test]
fn old_records_can_be_read() -> Result<()> {
    fn read<V: Serialize + DeserializeOwned + Send + Sync>(v: &str) -> Result<()> {
        let text = format!(r#"{{"id":"a","v":{v}}}"#);
        let old: Row<V> = JsonText(Limits::TEXT).unmarshal(text)?;
        refusal(Limits::TEXT.check(&old));
        Ok(())
    }
    let lists = |n| "[".repeat(n) + &"]".repeat(n);
    read::<Value>(&lists(126))?;
    read::<Box<serde_json::value::RawValue>>(&lists(300))?;
    for name in ["Number", "RawValue"] {
        let map = format!(r#"{{"$serde_json::private::{name}":"x"}}"#);
        read::<BTreeMap<String, String>>(&map)?;
    }
    Ok(())
}

/// The table compares only the path of a refusal.
#[test]
fn the_reason_names_the_cause() {
    #[derive(Serialize, Deserialize)]
    struct Skipped {
        #[serde(skip_serializing)]
        #[allow(dead_code)]
        secret: String,
    }
    #[derive(Serialize, Deserialize)]
    struct Two {
        #[serde(flatten)]
        a: BTreeMap<String, u8>,
        #[serde(flatten)]
        b: BTreeMap<String, u8>,
    }
    let secret = SECRETS[0].into();
    let (_, reason) = refusal(Limits::TEXT.check(&row("a", Skipped { secret })));
    assert!(reason.contains("missing field `secret`"), "{reason}");
    let (a, b) = ([("n".into(), 1)].into(), BTreeMap::new());
    let (path, reason) = refusal(Limits::TEXT.check(&row("a", Two { a, b })));
    assert_eq!(path, "v");
    assert!(reason.contains(r#"the name "n" occurs twice"#), "{reason}");
}

/// Serde code that is not the same twice cannot be compared, for example one that encrypts.
#[test]
fn a_type_that_never_writes_the_same_text_is_stored() -> Result<()> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NONCE: AtomicU32 = AtomicU32::new(0);
    #[derive(Debug, PartialEq)]
    struct Sealed(String);
    impl Serialize for Sealed {
        fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
            (NONCE.fetch_add(1, Ordering::Relaxed), &self.0).serialize(s)
        }
    }
    impl<'de> Deserialize<'de> for Sealed {
        fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
            <(u32, String)>::deserialize(d).map(|(_, text)| Self(text))
        }
    }
    let sealed = row("a", Sealed("x".into()));
    let text = JsonText(Limits::PORTABLE).marshal(&sealed)?;
    let read: Row<Sealed> = JsonText(Limits::PORTABLE).unmarshal(text)?;
    assert_eq!(read.v, sealed.v);
    #[cfg(feature = "mongo")]
    keyloom::mongo::BsonValue.marshal(&sealed)?;
    Ok(())
}

/// The sizes at which the table cannot look, because no database has exactly this limit.
#[test]
fn a_portable_record_leaves_room_for_the_row_around_it() -> Result<()> {
    let envelope = r#"{"id":"a","v":""}"#.len();
    let longest = (400 << 10) - 1024 - envelope;
    Limits::PORTABLE.check(&row("a", "x".repeat(longest)))?;
    let (path, _) = refusal(Limits::PORTABLE.check(&row("a", "x".repeat(longest + 1))));
    assert_eq!(path, "the record");
    Ok(())
}
