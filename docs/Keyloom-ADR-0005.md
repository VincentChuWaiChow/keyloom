# ADR-0005 · Refuse a value that would not read back unchanged

**26 December 2026 · Implemented · No managed service tested**

## Context

Keyloom used to send whatever Serde produced. Tests with difficult values on the six local databases showed three problems.

- A NaN, or a value nested too deeply, was stored as JSON text that nobody could read. The record could then not be replaced or deleted through a repository either.
- Some values changed without an error. `Some(NaN)` came back as `None`, and MongoDB stored a map with the key `$numberLong` as another type.
- A local test could not find some limits of a cloud service. Oracle documents 64 bytes for a primary key, and its Community Edition has no such limit.

## Decision

**A value is refused, never adjusted.** `Unstorable` names the field where Keyloom knows it, and nothing is sent. The AWS SDK for PHP offers options that drop an invalid value or store null in its place. That loses data, and nobody notices. Only the application knows whether a NaN should become null, zero or an error.

**A record is proven by decoding it.** Before each write, the adapter decodes what it has encoded, compares the key and checks the decoded entity again. A list of rules cannot know the `Serialize` and `Deserialize` of every application. Decoding finds a skipped field without a default, or a type that does not accept what it wrote.

**Both entities must write the same JSON.** The decoded entity is encoded once more, and the two texts are compared without the notation of numbers, additional fields that are null, the order of lists and the order of the words in a text. This finds a field that got lost on the way, for example in a field with `skip_deserializing`, or in an untagged enum whose first variant hides a longer one. It does not need `PartialEq`. The two orders do not count because a `HashSet`, or a `HashMap` that is stored as one text, has another one after each read.

The check in front is still needed. JSON text writes `Some(NaN)` and `None` in the same way, so the comparison cannot tell them apart.

**One trait, two stored forms.** `Marshaler` has one method for each direction. `JsonText` implements it for the databases that keep the payload as text, and `BsonValue` for MongoDB. The five adapters for JSON text share one implementation and differ only in their `Limits`. An adapter outside Keyloom can use `JsonText` or implement the trait. Cosmos DB does not implement it, because its SDK encodes the record itself. Its adapter runs the same steps.

**One nesting limit for all services.** An entity can have 96 levels everywhere. MongoDB documents 100 levels, and `serde_json` reads 127. The four levels below 100 leave room for the record around the entity. With one number, an entity does not become too deep when it moves to another database. [ADR-0007](Keyloom-ADR-0007.md) later added an exception: typed attributes on DynamoDB hold 31 levels.

**Documented limits count, even if a local server accepts more.** This is why Cosmos DB takes integers only up to 2<sup>53</sup> − 1 and Oracle NoSQL takes 64 bytes of key by default. A size that depends on an edition or a quota is left to the service.

[KL-14](Keyloom-Specification.md#3-storage-and-failure-semantics) has the exact rules.

## Alternatives

| Alternative | Why not |
|---|---|
| Only the decoding and the comparison | They miss a value that JSON text writes like another one, such as `Some(NaN)`. |
| Only the check | It cannot know the serde code of the application. |
| Compare the entities with `==` instead of what they write | It needs `PartialEq` on every entity, and NaN is not equal to itself. |
| Put the check into the encoder | It saves one pass over the value. A prototype took 1,085 lines instead of about 700 and gave no better results. |
| A nesting limit per service | An entity that works on one database could then fail on another. |

## Consequences

- A write costs more CPU time. In a release build on one machine, a JSON record of 6.5 KB took about 90 µs to prepare instead of 9 µs, and one of 260 KB about 3.5 ms instead of 0.35 ms. A `HashSet` has another order after decoding, so the texts have to be parsed. The same records with a set took about 280 µs and 12 ms. Next to a network request, only the large ones matter.
- Some writes that worked before are refused, such as 97 levels of nesting. The [design](../.kiro/specs/entity-mapping/design.md#newly-refused-values) lists them all. An old record with such a value can still be read and deleted, if it could be read before, apart from [known limits 14 and 15](../.kiro/specs/entity-mapping/design.md#known-limits).
- A record that could not be read before stays that way. Repair it with the database's own SDK.
- Code that looked for `Json` or `Storage` after a value could not be encoded gets `Unstorable`.
- `OracleNosql` has a constructor and private fields, so code that built the struct by hand has to change.
- An entity is serialized more than once per write. If its `Serialize` writes something else each time, for example because it encrypts with a random nonce, the comparison does not apply.
