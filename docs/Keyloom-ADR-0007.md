# ADR-0007 · Offer typed attributes on DynamoDB as a service of their own

**26 December 2026 · Implemented · No managed service tested**

## Context

Keyloom stores an entity on DynamoDB as one string with JSON. The AWS console shows that string as it is, and another program has to parse it. The `Marshaler` of the AWS SDK for PHP writes one typed attribute for each field instead. Vince decided that JSON text stays the default and that a table can opt in to typed attributes.

## Decision

**A second marker for the same database.** An entity that declares `aws::DynamoDbTyped` is written as a map of typed attributes in `payload`. The declaration is the right place, because the form belongs to the table and not to the program that opens it. The marker has limits of its own, so the in-memory store finds a value that does not fit. For an adapter built by hand there is `Dynamo::with_typed_attributes`.

**`payload` stays one attribute.** The fields do not become attributes of the item itself. They could then collide with `pk`, `id`, `rev` and the index attributes.

**Both markers read both forms.** An entity can change its declaration while the table is in use, in either direction. The next `replace` of a record converts it, if the value fits the new form. Otherwise it returns `Unstorable`, and the record can still be read and deleted. That can happen in both directions, because the JSON text of a typed record can be larger than 400 KiB.

**The limits are those of the service, and stricter than for text.** DynamoDB holds numbers from 1e-130 to below 1e126 and 32 levels. This is an exception to the one nesting limit of [ADR-0005](Keyloom-ADR-0005.md). A value outside is refused and never rounded. Integers end at 64 bits, although DynamoDB keeps 38 digits, because `serde_json::Value` cannot hold a larger one in every build.

**Sets and bytes are not read.** Keyloom writes a Rust set and bytes as lists. If it read a DynamoDB set that another program wrote, the next `replace` would turn it into a list. Such a record returns `Corrupt`.

**The conversion is our own.** It is about 30 lines. `serde_dynamo` offers it as well, but it does not check numbers, nesting or size, so the check would still be needed, and it would be another dependency.

[KL-14](Keyloom-Specification.md#3-storage-and-failure-semantics) has the exact rules.

## Alternatives

| Alternative | Why not |
|---|---|
| Typed attributes for everyone | Existing programs could not read the new records, and some values would no longer fit. |
| A setting on the client or the `Database` | Two programs could then write different forms to one table without anyone having decided it. |
| Store large integers as strings | Nobody who looks at the table could tell them from text. |
| Convert a whole table at once | Keyloom has no migrations. Reading and replacing each record does the same. |

## Consequences

- Every program that uses a table has to run a version that reads both forms before one of them writes typed attributes. An older version returns `Corrupt` for such a record.
- A typed record can be larger or smaller than its text. Names and strings cost less, and long lists of one-digit numbers or empty lists cost more.
- DynamoDB does not keep the order of a map, so the entries are always read in the order of their names.
- Whole floats lose their decimal point, as on Cosmos DB. A `1.0` in an untyped value comes back as `1`.
- An entity that passes `Limits::PORTABLE.check` can still be refused. Check it with `aws::DynamoDbTyped::LIMITS`.
- Conditions and updates on single fields are possible now, but Keyloom has no method for them. A program that changes a field on its own has to write a new `rev` as well. Otherwise Keyloom does not notice the change and overwrites it.
