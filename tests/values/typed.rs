//! Typed attributes on DynamoDB. `Memory` applies their rules for an entity that declares them.
use super::*;
use keyloom::{Service, aws::DynamoDbTyped};

/// What typed attributes do with a row of the table, if that is not what Cosmos DB does. The numbers
/// in memory keep their notation, because it stores text.
pub fn expected<'a>(name: &str, columns: [Expect<'a>; 3], in_memory: bool) -> Expect<'a> {
    let deep = |path: String| No(Box::leak(path.into_boxed_str()));
    let text = columns[0];
    match name {
        // The number is outside the range of DynamoDB.
        "f64" => No("v[0]"),
        "the name \"\"" => No(r#"v[""]"#),
        // 31 levels instead of 96.
        "96 levels" | "97 levels" => deep(format!("v{}", "[0]".repeat(30))),
        "96 levels with variants" => deep(format!("v[0]{}", ".Next.step".repeat(14))),
        "97 levels with variants" => deep(format!("v{}", ".Next.step".repeat(15))),
        "97 levels with newtype variants" => deep(format!("v{}", ".Next".repeat(30))),
        "97 levels with tuple structs" => deep(format!("v{}", "[1]".repeat(30))),
        "sets at 40 levels" => deep(format!("v{}.set", ".inner".repeat(29))),
        // Every integer of 64 bits.
        "2^60 behind a float" | "2^53" | "-2^53" | "i64::MIN" => text,
        "a secret i64" | "a secret u64" | "i64::MIN in a Value" | "u64::MAX in a Value" => text,
        // The rules of Cosmos DB for names.
        "a boolean as a key" | "a float as a key" => text,
        "_etag" | "_rid" | "_self" | "_ts" | "_ts as a variant" => text,
        "_attachments left out" | "_etag in a strict struct" | "_ts beside a flattened map" => text,
        // A whole float comes back as an integer.
        "-0.0" | "1.0 in an enum with an integer" | "1.0 in a Value" if in_memory => text,
        "other notations" | "a map as a list, with whole floats" if in_memory => text,
        "2^60 in an enum with an integer" if !in_memory => Reads("I(1152921504606846976)"),
        "floats beyond 2^53 in a Value" if !in_memory => Reads(
            "Array [Number(1152921504606846976), Number(34604474561218408), Number(562949953421312.2)]",
        ),
        _ => columns[1],
    }
}
/// Rows that the table does not have, with what typed attributes do.
pub async fn more_values<S: Store>(run: &mut Run<S>) {
    let v = No("v");
    macro_rules! rows {
        ($($name:expr => $v:expr, $expected:expr;)*) => {$(
            let one = row(&format!("typed-{}", run.rows), $v);
            let stored = run.store_and_read(&one, $expected).await;
            run.rows += 1;
            if let Err(e) = stored {
                run.failures.push(format!("{} on {}: {e}", $name, S::NAME));
            }
        )*};
    }
    let below = f64::from_bits(1e-130f64.to_bits() - 1);
    let largest = f64::from_bits(1e126f64.to_bits() - 1);
    let wide = [
        f64::from(f32::MAX),
        f64::from(f32::from_bits(1)),
        1e25,
        1e-7,
    ];
    let beyond = 1u128 << 64;
    let odd = [-(1i64 << 53) - 1, (1 << 53) + 1, i64::MIN + 1, i64::MAX];
    #[derive(Debug, Serialize, Deserialize)]
    #[serde(tag = "kind", content = "value")]
    enum TagFirst {
        Balance(i128),
        Seats(BTreeMap<u32, u8>),
    }
    #[derive(Debug, Serialize, Deserialize)]
    #[serde(tag = "type", content = "content")]
    enum ContentFirst {
        Balance(i128),
        Seats(BTreeMap<u32, u8>),
    }
    #[derive(Debug, Serialize, Deserialize)]
    #[serde(untagged)]
    enum Number {
        I(i64),
        F(f32),
    }
    let seats = || [(1, 2), (10, 3)].into();
    let tag_first = [TagFirst::Balance(5), TagFirst::Seats(seats())];
    // The integer that the shortest digits of the f32 give.
    let digits = if S::NAME == InMemory::NAME {
        Reads("F(1700000100.0)")
    } else {
        Reads("I(1700000100)")
    };
    rows! {
        "the smallest numbers" => [1e-130, -1e-130, 0.0], Same;
        "a smaller number" => below, v;
        "a smaller negative number" => -below, v;
        "the largest numbers" => [largest, -largest], Same;
        "a larger number" => 1e126, v;
        "a larger negative number" => -1e126, v;
        "a larger number in a Value" => json!({"n": [1e126]}), No("v.n[0]");
        "other floats" => wide, Same;
        "whole floats around 64 bits" => [(1u64 << 63) as f64, -((1u64 << 63) as f64), beyond as f64], Same;
        "u64::MAX in wider types" => (u128::from(u64::MAX), i128::from(i64::MIN)), Same;
        "odd integers beyond 2^53" => odd, Same;
        "2^64" => beyond, v;
        "-2^63 - 1" => i128::from(i64::MIN) - 1, v;
        "booleans" => [false, true], Same;
        // The entries of a map are read in the order of their names, in every build.
        "a tag before its content" => tag_first, Same;
        "content before its tag" => ContentFirst::Balance(5), No("the record");
        "integers as keys before their tag" => ContentFirst::Seats(seats()), No("the record");
        "a whole f32 behind an integer" => Number::F(1700000128.0), digits;
        "empty things" => (String::new(), Vec::<u8>::new(), BTreeMap::<String, u8>::new()), Same;
        "names with a dot" => json!({"a.b": {"a b": null, "size": true}}), Same;
    }
    let lists = |n| (1..n).fold(json!([]), |inner, _| json!([inner]));
    let path = format!("v{}", "[0]".repeat(30));
    rows! {
        "31 levels" => lists(30), Same;
        "32 levels" => lists(31), No(&path);
    }
}

struct Checked(Memory);
impl<T: Entity> Backend<T> for Checked {
    type Version = String;
    async fn read(&self, k: &Key) -> Result<Option<(T, String)>> {
        self.0.read(k).await
    }
    async fn write(&self, k: &Key, t: &T, v: Option<&String>) -> Result<String> {
        DynamoDbTyped::LIMITS.check(t)?;
        self.0.write(k, t, v).await
    }
    async fn remove(&self, k: &Key, v: &String) -> Result<()> {
        Backend::<T>::remove(&self.0, k, v).await
    }
}
struct InMemory;
impl Store for InMemory {
    const NAME: &'static str = "Memory for typed attributes";
    /// 400 KiB without the attributes around the text.
    const LONGEST_TEXT: Option<usize> = Some((400 << 10) - 13);
    const TYPED: bool = true;
    fn expected<'a>(name: &str, columns: [Expect<'a>; 3]) -> Expect<'a> {
        expected(name, columns, true)
    }
    fn backend<T: Entity + 'static>(&self) -> impl Backend<T> {
        Checked(Memory::default())
    }
    async fn drop_table(self) -> Result<()> {
        Ok(())
    }
}
#[tokio::test]
async fn typed_values_in_memory() -> Result<()> {
    every_value(InMemory).await
}

/// The number that DynamoDB returns has to be the one that was sent.
#[test]
fn typed_floats_keep_their_value() {
    let mut checked = 0;
    for i in 0u32..20_000 {
        let seed = Sha256::digest(i.to_be_bytes());
        let bits = u64::from_be_bytes(seed[..8].try_into().unwrap());
        // Random bits, whole floats, and floats with few binary digits.
        for f in [
            f64::from_bits(bits),
            bits as f64,
            (bits >> (i % 64)) as f64 / 4.0,
        ] {
            let fits = f == 0.0 || (1e-130..1e126).contains(&f.abs());
            let any = json!({ "n": f });
            let result = DynamoDbTyped::LIMITS.check(&row("a", (f, any)));
            assert_eq!(result.is_ok(), fits, "{f:e}: {result:?}");
            checked += usize::from(fits);
        }
    }
    assert!(checked > 40_000, "{checked}");
}

#[test]
fn an_entity_that_is_no_map_has_no_attributes() {
    #[derive(Serialize, Deserialize)]
    struct Text(String);
    impl Entity for Text {
        fn key(&self) -> Result<Key> {
            Key::new("P", "text")
        }
    }
    #[derive(Serialize, Deserialize)]
    struct Pair(String, u8);
    impl Entity for Pair {
        fn key(&self) -> Result<Key> {
            Key::new("P", "pair")
        }
    }
    let (text, pair) = (Text(SECRETS[0].into()), Pair(SECRETS[0].into(), 1));
    Limits::TEXT.check(&text).unwrap();
    Limits::TEXT.check(&pair).unwrap();
    for refused in [
        DynamoDbTyped::LIMITS.check(&text),
        DynamoDbTyped::LIMITS.check(&pair),
    ] {
        let (path, reason) = refusal(refused);
        assert_eq!(path, "the record");
        assert_eq!(reason, "typed attributes need a struct or a map");
    }
}

/// The in-memory store keeps the text of an entity that declares typed attributes.
#[test]
fn the_text_keeps_its_notation() -> Result<()> {
    let numbers = row("a", json!([1.0, -0.0]));
    let text = JsonText(DynamoDbTyped::LIMITS).marshal(&numbers)?;
    assert_eq!(text, r#"{"id":"a","v":[1.0,-0.0]}"#);
    Ok(())
}

/// Typed attributes give 5 for 5.0, which a `u32` accepts. The text in memory does not.
#[test]
fn the_text_can_be_read_too() {
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Total {
        id: String,
        #[serde(serialize_with = "as_float")]
        n: u32,
    }
    fn as_float<S: serde::Serializer>(n: &u32, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_f64((*n).into())
    }
    impl Entity for Total {
        fn key(&self) -> Result<Key> {
            Key::new(&self.id, "v")
        }
    }
    let total = Total {
        id: "a".to_owned(),
        n: 5,
    };
    let (_, reason) = refusal(DynamoDbTyped::LIMITS.check(&total));
    assert!(reason.contains("could not be read back"), "{reason}");
}

#[test]
fn a_name_has_at_most_65535_bytes() {
    let named = |n: usize| row("a", json!({"\u{e9}".repeat(n): 1}));
    DynamoDbTyped::LIMITS.check(&named(32_767)).unwrap();
    let longest = row("a", json!({"x".repeat(65_535): 1}));
    DynamoDbTyped::LIMITS.check(&longest).unwrap();
    let (_, reason) = refusal(DynamoDbTyped::LIMITS.check(&named(32_768)));
    assert_eq!(reason, "the name of an attribute needs 1 to 65535 bytes");
}
