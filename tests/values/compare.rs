//! The last step of a write compares what the original and the decoded entity write. The table has
//! types that change a value. Here the change itself is given, so that each part of the rule counts.
use super::*;
use std::cell::RefCell;

thread_local! { static READ: RefCell<Value> = const { RefCell::new(Value::Null) }; }
/// Reads back as whatever `READ` holds.
#[derive(Serialize)]
struct Other(Value);
impl<'de> Deserialize<'de> for Other {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        serde::de::IgnoredAny::deserialize(d)?;
        Ok(Self(READ.with_borrow(Value::clone)))
    }
}
fn change(written: &str, read: &str) -> Result<()> {
    READ.set(json(read));
    Limits::TEXT.check(&row("a", Other(json(written))))
}

#[test]
fn a_change_is_refused_where_it_is() {
    let mut changes = vec![
        ("null", "0", "v"),
        ("[1, null]", "[1]", "v"),
        ("[]", "{}", "v"),
        ("[10, 5]", "[1000000000000000, 0]", "v[0]"),
        (r#"[{"a": 1, "b": 2}]"#, r#"[{"a:1e0,b": 2}]"#, "v[0].a"),
        // Both have the digits 9223372036854776, but the float is 2^63.
        ("9223372036854776000", "9223372036854775808.0", "v"),
        // The number of nulls counts, and the names around them.
        (
            r#"[{"a": null}, {"a": null}]"#,
            r#"[{"a": null}, {}]"#,
            "v[1].a",
        ),
        (
            r#"[{"p": {"x": null}, "q": {}}]"#,
            r#"[{"p": {}, "q": {"x": null}}]"#,
            "v[0].p.x",
        ),
        // Words of a text.
        (r#""a a b""#, r#""a b""#, "v"),
        (r#"" a""#, r#""a""#, "v"),
        (r#""a,bc""#, r#""ab,c""#, "v"),
        (r#""a-b""#, r#""b-a""#, "v"),
        (r#""a/b""#, r#""b/a""#, "v"),
        (r#""a.b""#, r#""b.a""#, "v"),
        (r#""true""#, "true", "v"),
        (r#""true""#, "[true]", "v"),
        // JSON in a text.
        (r#""[1]""#, "[1]", "v"),
        (r#""1.10""#, r#""1.1""#, "v"),
        (r#""[[1],[2,3]]""#, r#""[[1,2],[3]]""#, "v"),
        (r#""{\"a\":null}""#, r#""{}""#, "v"),
        (
            r#"["{\"a\":[1],\"b\":[]}"]"#,
            r#"["{\"a\":[],\"b\":[1]}"]"#,
            "v[0]",
        ),
        (
            r#"[{"s":"{\"a\":[1],\"b\":[]}"}]"#,
            r#"[{"s":"{\"a\":[],\"b\":[1]}"}]"#,
            "v[0].s",
        ),
        // Only Cosmos DB adds this field.
        (
            r#"{"_ts": 1}"#,
            r#"{"_ts": 1, "_attachments": "attachments/"}"#,
            "v._attachments",
        ),
    ];
    if precise() {
        changes.push(("100000000000000000000000", "1e23", "v"));
    }
    for (written, read, path) in changes {
        let result = change(written, read);
        assert!(result.is_err(), "{written} was read as {read}");
        assert_eq!(refusal(result).0, path, "{written}");
    }
}

#[test]
fn a_change_that_does_not_count_is_accepted() -> Result<()> {
    for c in " \n\t,;:=|&\"'\\()[]{}".chars() {
        let text = |a, b| json!(format!("{a}{c}{b}")).to_string();
        change(&text("b", "a"), &text("a", "b"))?;
    }
    for (written, read) in [
        ("5", "5.0"),
        ("[1, 2, 2]", "[2, 1, 2.0]"),
        (r#"{"a": 1}"#, r#"{"a": 1, "b": null}"#),
        (r#"[{"a": 1}, {}]"#, r#"[{"b": null}, {"a": 1, "b": null}]"#),
        (r#""{\"a\":[1,2]}""#, r#""{\"b\":null,\"a\":[2,1]}""#),
        // No integer type is that large, so it can only be a float.
        ("1000000000000000000000000000000000000000", "1e39"),
    ] {
        change(written, read)?;
    }
    Ok(())
}
