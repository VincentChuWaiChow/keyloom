# Keyloom · Implementation specification

**Version 0.1.0 · 18 December 2026 · Rust edition 2024 · Experimental**

This document defines the repository contract, the reference DynamoDB access path and the checks required to qualify an adapter. ADR-0001 explains the architecture. The verification record reports which checks ran for this build.

## 1. Scope and ownership

Applications use one typed interface to create, retrieve, replace and delete a single entity. KL-13 combines these operations. An adapter executes the operation against one configured database. A successful call applies to that database alone.

| Layer | Responsibility |
|---|---|
| Application | Authorization, tenant isolation, immutable identity, query design, retries other than those of KL-13, deadlines and reconciliation |
| `keyloom` | Key validation, the check that a database can store a value (KL-14), the table name of a mapped entity (KL-15), snapshot identity checks, typed repository, the bounded retry after a conflict in KL-13, deterministic key helpers |
| Backend | Encoding, atomic conditional mutations, read options and error translation |
| Deployment | Credentials, network access, tables, indexes, capacity, backups and migrations |

An installation must use one authoritative writer region for the tested contract. Concurrent clients within that region are supported. The host must configure acknowledged writes and read-your-writes behavior when running the contract tests.

The crate has no query language, cross-cloud transaction, automatic index provisioning, background migration, live repartitioning or failover controller. Derive macros, a `Keyloom::builder()` facade and separately published provider crates are future design options. Version 0.1.0 uses an explicit trait implementation and a single crate.

## 2. Public Rust contract

**KL-01 · Packaging.** Both the Cargo package and Rust import are `keyloom`. The default feature set includes the memory backend, the key helpers, the marshalling rules of KL-14 and the mapping of KL-15 with a marker type for every service, but no cloud SDK. Adapters live in `keyloom::<provider>::<database>` and are enabled one at a time with `dynamodb`, `cosmos`, `firestore`, `bigtable`, `oracle-nosql` or `mongo`. The features `aws`, `azure`, `gcp` and `oracle` enable every adapter of that provider. `mongo` is a protocol, not a provider, and stays at the crate root. The `cosmos-emulator` and `bigtable-emulator` features add test support. The `managed` feature builds all adapters for the opt-in verification example. Publishing is disabled.

**KL-02 · Identity.** An entity implements `Serialize + DeserializeOwned + Send + Sync` and returns `Result<Key>` from `key(&self)`. The key is the ordered pair `(partition, id)`. Each component must contain 1–128 bytes from `A-Z a-z 0-9 . _ -`. A service can hold less: Oracle NoSQL takes 64 bytes for both together by default, see KL-14. Values are case-sensitive. Empty values, spaces, delimiter characters and non-ASCII bytes fail with `InvalidKey`. Display names belong in the payload. Tenant-local identifiers must include an unambiguous scope or use separately authorized storage.

**KL-03 · Repository.** Construct `Repository::<T, _>::new(backend)`, or open a mapped entity through a `Database` (KL-15). All operations are asynchronous. A snapshot exposes its value for editing and keeps the source key and version private. KL-13 defines the methods that combine these four.

| Method | Input and precondition | Success | Rejection |
|---|---|---|---|
| `create(&value)` | Valid key, record absent | `Ok(())` | Duplicate insert returns `Conflict` |
| `get(&key)` | Valid key | `Ok(None)` when absent, otherwise `Ok(Some(snapshot))` | A valid but different decoded key returns `KeyMismatch` |
| `replace(&snapshot)` | Same key, record exists and version matches | Full replacement with a new version | Changed identity fails locally. Stale or missing record returns `Conflict` |
| `delete(&snapshot)` | Same key, record exists and version matches | Removes exactly that version | Changed identity fails locally. Stale or missing record returns `Conflict` |

When an SDK resends a request, the rejection can be `Storage` instead of `Conflict`. KL-06 explains when. Passing an unsaved snapshot of KL-13 to `replace` or `delete` returns `Conflict` without a request.

**KL-04 · Concurrency.** `Backend<T>` provides `read`, `write` and `remove`. A write with no expected version means insert only. A write with an expected version means compare and replace. Removal always requires a version. A successful write returns the version of the record it stored. The adapter must take it from the write itself, not from a read. An adapter must check and mutate in a single atomic operation. It must never implement this contract with an existence check followed by an unconditional write.

After a successful `create` or `replace`, reload before mutating again. `save` keeps the version in the snapshot current. A deleted and recreated record must reject the old snapshot even if its payload is identical. One snapshot must stay with its originating collection and account. The type system does not bind it to a particular client instance. A `DynRepository` returns `ForeignSnapshot` for a snapshot from another adapter, before any request. Two connections of one adapter cannot be told apart, so a snapshot that crosses between them returns `Conflict`, unless both hold the same version.

### Minimal use

```rust
use keyloom::{Entity, Key, Memory, Repository, Result};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Match {
    match_id: String,
    score: u32,
}

impl Entity for Match {
    fn key(&self) -> Result<Key> {
        Key::new(&self.match_id, "MATCH")
    }
}

async fn demonstrate() -> Result<()> {
    let repo = Repository::<Match, _>::new(Memory::default());
    let game = Match { match_id: "M-1042".into(), score: 0 };
    let key = game.key()?;
    repo.create(&game).await?;
    let mut row = repo.get(&key).await?.expect("fixture exists");
    row.value.score = 1;
    repo.replace(&row).await?;
    let current = repo.get(&key).await?.expect("updated fixture exists");
    assert_eq!(current.value.score, 1);
    repo.delete(&current).await?;
    assert!(repo.get(&key).await?.is_none());
    Ok(())
}
```

The example uses assertions for an isolated fixture. Application code must decide how to handle an absent record, a conflict or a failed request.

**KL-13 · Combined operations.** Five methods combine the operations of KL-03. They need nothing from an entity but `key()` and nothing from a backend but `read` and `write`.

| Method | Record exists | Record is missing |
|---|---|---|
| `first_or_fail(&key)` | Returns it | Returns `NotFound` |
| `first_or_new(new)` | Returns it | Returns `new` as an unsaved snapshot, and writes nothing |
| `save(&mut snapshot)` | Replaces the version that the snapshot holds. An unsaved snapshot returns `Conflict` | Inserts an unsaved snapshot. A stored one returns `Conflict` |
| `first_or_create(new)` | Returns it unchanged | Inserts `new` |
| `update_or_create(new, change)` | Applies `change` to the stored record and replaces it | Applies `change` to `new` and inserts it |

`save` puts the new version into the snapshot, so the caller can edit and save again without a read. If it fails, the snapshot stays as it was. `exists` reports whether a snapshot holds a version. `was_recently_created` reports whether a call on this snapshot inserted the record. It is a hint, because the answer to an insert can be lost.

`first_or_create` and `update_or_create` work in rounds of one read and at most one conditional write. Only a `Conflict` from the write starts another round. After eight rounds they return `Conflict`. Any other error ends the call at once. They do not wait between rounds. SDK retries and the resends of the Firestore adapter come on top of this limit.

`change` runs on every stored record that the call reads, and at most once on `new`. A call that loses no race runs it once. It must only edit the entity it gets. If it changes the key, the call returns the error of KL-02 or KL-06 and writes nothing.

| Limit | Consequence |
|---|---|
| A database reports a conflict for a write that it stored. Known for the Cosmos driver (KL-06), and for services with the MongoDB protocol that offer retryable writes but do not recognise the repeat. | `update_or_create` applies the change twice. Use a change that recognises its own earlier run. Set `retryWrites=false` for such a MongoDB service. |
| The call returns `Storage` after its write, or the caller drops it | The write may be stored. A later read that does not show it settles nothing, because the write can still arrive. |
| Another client deletes the record between the read and the write | `update_or_create` inserts it again. The DynamoDB and Cosmos SDKs can also repeat an insert whose answer was lost, and so restore a record that was deleted in the meantime. |
| Reads are stale | Rounds are lost until the call returns `Conflict`. No update is lost. |
| A Cosmos container or a Bigtable column family is missing | `first_or_fail` can return `NotFound`. |
| The MongoDB driver advises against dropping its futures | Spawn the call and put the timeout on the task. The call then keeps running after the timeout. |

[ADR-0004](Keyloom-ADR-0004.md) explains the retries. The spec in [.kiro/specs/eloquent-style-methods](../.kiro/specs/eloquent-style-methods/design.md) has the design and the list of other Eloquent features.

## 3. Storage and failure semantics

**KL-05 · Adapter mapping.** Preserve both key components and the entity payload. Applications own schema evolution. An old reader performing a full replacement can drop newer fields. Use dedicated collections and test compatibility before deploying mixed versions. KL-14 says which values each backend can store.

| Backend | Physical representation | Version guard | Read behavior |
|---|---|---|---|
| Memory | Key pair, JSON string | Fresh UUID under one mutex | Process-local |
| DynamoDB | String `pk` and `id`, `payload` as a JSON string or as a map of typed attributes, optional index attributes | Absence check on create, UUID `rev` equality on replace and delete | Strong point read, eventual GSI |
| Azure Cosmos DB for NoSQL | `/pk` partition path, string `id`, nested `payload`. The ids `.` and `..` are stored as `~.` and `~..`. A record that an earlier version stored under the plain id reads as absent | Create item, then ETag with If-Match | Client and account policy |
| Firestore in Native mode | One document per record, named by a hash prefix and both key parts, with JSON string `payload` and UUID `rev` | Precondition `exists = false` on create, then `update_time` equality. The new `rev` makes every write change `update_time` | Strong |
| Bigtable | Row key `partition#id`, cells `payload` (JSON) and `rev` (UUID) in one column family | `CheckAndMutateRow`: no cell in the family on create, then equality with the newest `rev` | Strong when all traffic uses one cluster |
| Oracle NoSQL | String columns `pk`, `id`, `payload`. Primary key `(SHARD(pk), id)` | `if_absent` then native row version | Absolute consistency requested |
| MongoDB protocol | `_id = partition#id`, BSON `payload`, UUID `rev` | Insert, then filter on both `_id` and `rev` | Client and deployment policy |

A candidate TencentDB deployment uses the MongoDB adapter. Check its server version, topology, TLS, shard key, unique constraints and write concern against the real endpoint. Matching a local MongoDB test is insufficient evidence for TencentDB. The driver can resend a write. After a lost response it does so only when the server advertises retryable writes. Set `retryWrites=false` unless the server is known to recognize the repeat. Otherwise a committed write can be reported as `Conflict`.

**KL-06 · Failures.** A valid changed key returns `KeyMismatch` before mutation. Invalid components return `InvalidKey`. Missing required metadata can return `Corrupt`. A value that cannot be encoded, or that the database could not give back unchanged, returns `Unstorable` on every backend, and nothing is sent. The value has to change first. KL-14 has the rules and one exception, a set or map that is stored as text. A stored payload that cannot be decoded returns `Json` where it is JSON text or typed attributes, and `Storage` on Cosmos DB and MongoDB. The underlying error of both can quote a stored value. `InvalidTable` and `ForeignSnapshot` come only from KL-15. They point to a mistake in the code or the configuration, and nothing is sent. Other provider failures can surface as `Storage` with an underlying error. A conflict only establishes that a condition or uniqueness constraint failed, that an unsaved snapshot was passed to `replace` or `delete`, or that a method of KL-13 lost eight rounds. `NotFound` comes only from `first_or_fail`. A stored write whose response has no version returns `Storage`. `Error` is `non_exhaustive`. The DynamoDB and Cosmos SDKs can resend a mutation after an attempt without a definite answer. When a later attempt is then rejected, both adapters return `Storage`, because the earlier attempt may have committed. The Cosmos driver 1.0.0 hides the earlier attempt if a partition split, merge or migration interrupts its retries. A `Conflict` can then still be the caller's own write. The Oracle, Firestore and Bigtable clients send a mutation once. After `ABORTED`, the Firestore adapter can send it again, see [ADR-0004](Keyloom-ADR-0004.md). The MongoDB adapter cannot see a resend and relies on the server recognizing the repeat.

If the caller drops a call, for example through a timeout around it, the outcome is unknown too.

Do not retry a business mutation blindly after a timeout. Read back using a stable operation ID where the domain supplies one. Reconcile before applying another change. For Cosmos, check container existence and permissions independently because the adapter maps point-read HTTP 404 to absence. The host must redact provider diagnostics, tokens, credentials and sensitive keys.

**KL-14 · Marshalling.** Marshalling turns an entity into its stored form, and back. A write is either stored so that it reads back as the same value, apart from the changes listed below, or it returns `Unstorable` and sends nothing. Keyloom never drops, rounds or replaces a value to make it fit. Every `create`, `replace` and `save`, and every write inside the other methods of KL-13, does the following before the request.

1. **Check.** Every part of the entity is compared with the limits of the service.
2. **Encode and measure.** The record and its key must not be larger than the service allows.
3. **Decode.** The encoded form must decode into the entity type. The result must have the same key and pass the check again. This finds a skipped field without a default, for example.
4. **Compare.** The decoded entity must write the same JSON as the original. The notation of numbers, additional fields that are null, the order of lists and the order of the words in a text do not count. This finds a field that got lost on the way.

`Unstorable` has a `path`, such as `group.scores[3]`, `the record` or `the key`, and a `reason`. Neither contains a field value. Both can contain a map key, so do not use secrets or personal data as map keys.

| Rule | JSON text: Memory, DynamoDB, Firestore, Bigtable, Oracle NoSQL | Cosmos DB | MongoDB |
|---|---|---|---|
| NaN and infinity | Refused | Refused | Stored |
| Integers | Every size | −(2<sup>53</sup> − 1) to 2<sup>53</sup> − 1, because Microsoft documents every number as an IEEE 754 double | The range of `i64`. The types `i128` and `u128` are refused |
| Numbers inside a `serde_json::Value` | Within the range of an `f64` | The rule for integers, and no more digits than an `f64` holds | As on Cosmos DB, with integers in the range of `i64` |
| Map keys | Strings, integers, floats and booleans | Strings and integers | Strings without NUL |
| A name that occurs twice in one object | Refused | Refused | Refused |
| Reserved names | Map keys that start with `$serde_json::private::` | The same. Also the map keys `_etag`, `_rid`, `_self` and `_ts`. Struct fields may have these four names, with the exceptions in the [design](../.kiro/specs/entity-mapping/design.md#newly-refused-values) | The same as for JSON text. Also the names of MongoDB Extended JSON, such as `$oid`, in maps and as fields. Field types of the `bson` crate, such as `ObjectId`, still work |
| `serde_json::value::RawValue` | Stored | Refused | Refused |
| Levels of objects and lists, with the entity as level 1 | 96 | 96 | 96 |
| Largest record | DynamoDB: 409,600 bytes for the item, [counted with its attribute names](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/CapacityUnitCalculations.html). Bigtable: 104,857,600 bytes for the payload, the [limit of one cell](https://docs.cloud.google.com/bigtable/quotas#limits-data-size). Firestore and Oracle NoSQL: the service decides. Memory: no limit | 2,097,152 bytes for the row, [counted as JSON text](https://learn.microsoft.com/en-us/azure/cosmos-db/concepts-limits) | 16,777,216 bytes for the document |
| Longest key, both parts together | Oracle NoSQL: 64 bytes, the [limit of the cloud service](https://docs.oracle.com/en/cloud/paas/nosql-cloud/dtddt/oracle-nosql-database-cloud-service-limits.html). `OracleNosql::with_limits` changes it. The others: KL-02 | KL-02 | KL-02 |

`Limits::PORTABLE` combines the strictest rules, with 408,576 bytes for the payload and 64 bytes for the key. It does not cover typed attributes on DynamoDB. `Limits::PORTABLE.check(&entity)` runs all steps without a database. The in-memory backend applies only the rules for JSON text.

**Typed attributes on DynamoDB.** An entity that declares `aws::DynamoDbTyped` is stored as a map in `payload`, with one attribute for each field: `S`, `N`, `BOOL`, `NULL`, `L` and `M`. Sets and bytes are stored as lists. `Dynamo::with_typed_attributes` does the same for an adapter built by hand. These rules differ from those for JSON text.

| Rule | With typed attributes |
|---|---|
| Entity | It has to be a struct, a map or anything else that JSON writes as an object |
| Integers | From −2<sup>63</sup> to 2<sup>64</sup> − 1 |
| Floats | 0, or [from 1e-130 to below 1e126](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/HowItWorks.NamingRulesDataTypes.html#HowItWorks.DataTypes.Number) in both directions |
| Numbers inside a `serde_json::Value` | The rules for integers and floats. A number that is no integer has no more digits than an `f64` holds |
| Names of fields and map keys | 1 to 65,535 bytes |
| `serde_json::value::RawValue` | Refused |
| Levels of objects and lists, with the entity as level 1 | 31 |
| Size of a value | A string its bytes. A number one byte, one for each pair of digits around the decimal point, and one for a minus. `true`, `false` and null one byte. A list or map three bytes, and one more for each entry. An entry of a map also counts the bytes of its name |

The adapter reads both forms, whichever it writes, and a `replace` converts the record if the value fits the new form. Otherwise it returns `Unstorable`, and the record can still be read and deleted. This can happen in both directions, because the JSON text of a typed record can be larger than 400 KiB. The entries of a map are read in the order of their names, because DynamoDB does not keep another one. First update every program that uses the table to a version that reads both forms, because an older one returns `Corrupt`. A map that has a set or bytes from another program returns `Corrupt` too. A number from another program that is neither an integer of 64 bits nor exact in an `f64` is rounded when it is read, and an integer type cannot read it.

These values are accepted and read back changed. What the table says about Cosmos DB also applies to typed attributes on DynamoDB.

| Value | Reads back as | Where |
|---|---|---|
| Two values that a type writes in the same way, such as `Some(None)` and `None`, or a field with `skip` and its default | The one that its `Deserialize` picks | Everywhere |
| A flattened `Option` that is `None`, if all fields inside are optional | `Some` with every field `None` | Everywhere |
| A variant of an untagged enum behind one that only has more optional fields | The earlier variant, with these fields `None` | Everywhere |
| `-0.0` | `0.0` | Cosmos DB |
| A whole float such as `1.0` inside a `serde_json::Value`, a `bson::Bson` or an untagged enum with an integer variant | `1`. For an `f32` in the text form of Cosmos DB and in typed attributes on DynamoDB, the digits that it writes count, so 1700000128 comes back as 1700000100. | Cosmos DB |
| `Bson::Int64` that fits 32 bits | `Bson::Int32` | Cosmos DB and JSON text |

The [design](../.kiro/specs/entity-mapping/design.md#accepted-changes) lists the remaining cases. They concern a number in an untagged enum, a field named `_attachments` on Cosmos DB, map types that keep an order, integers that an older version stored on Cosmos DB, and builds that enable `serde_json/arbitrary_precision`. The Oracle SDK enables that feature for the whole program.

**Old records.** A record that an older version stored and could read can still be read and deleted, apart from [known limits 14 and 15](../.kiro/specs/entity-mapping/design.md#known-limits) of the design. If it holds a value that is now refused, `replace` returns `Unstorable` until the application changes that value. If the key is too long for the limits of `OracleNosql`, raise the limit. The design lists the [newly refused values](../.kiro/specs/entity-mapping/design.md#newly-refused-values).

**Not checked.** These cases can still fail or change.

- `Entity` does not require `PartialEq`, so step 4 compares what the entities write. A change that `Serialize` hides goes unnoticed, and so does a list, or the words of a text, that come back in another order. JSON in a text is not checked for a name that occurs twice, so an entry can get lost there. In a build without `serde_json/arbitrary_precision`, so does an integer beyond 64 bits that a type reads through an `f64` and rounds.
- The entity is serialized more than once. If it writes something else each time, step 4 does not apply, and the write can still fail later.
- A field with `skip_deserializing` and the current time as its default passes if the entity was created just before the write. Each read then gives another time.
- A `HashMap` or `HashSet` that is stored as one text comes back in another order. Step 4 accepts that if the text is JSON, or if only spaces, quotes, `\` and the characters `, ; : = | & ( ) [ ] { }` stand around its entries. Otherwise it can refuse the write, for example if the text is also compressed, encrypted or encoded as Base64. Use a `BTreeMap` or `BTreeSet` there.
- `Limits::check` does not know the index attributes of DynamoDB. It also misses some rules of the SDKs. In its default form, the Cosmos DB SDK cannot encode a map whose keys have an `Option` type. The MongoDB driver cannot decode a type that asks for a borrowed `&str`, or a struct that has the name and the field of a `bson` type but other content. The adapters return `Unstorable` for these.
- The limits come from vendor documentation and local databases. Microsoft writes 2 MB for a Cosmos DB record. Keyloom reads it as 2 MiB, so the service can refuse a record just below the limit. The Cosmos DB emulator counts the form that the SDK sends, which can be larger than the JSON text. The write then returns `Storage`. No managed service has been tested.

[ADR-0005](Keyloom-ADR-0005.md) explains the decisions, and [ADR-0007](Keyloom-ADR-0007.md) those about typed attributes.

**KL-15 · Mapping.** An entity can implement `Mapped`. It then declares one logical table and one service, which is a type such as `aws::DynamoDb`. The declaration needs no Cargo feature and has no place for credentials, clients or endpoints. An entity without it works with `Repository::new` as before.

A `Database<S>` holds one connection to the service `S` and the table names of one environment.

| Method | Opens | Otherwise |
|---|---|---|
| `repository::<T>()` | `T` on the service that it declares, as `Repository<T>` | Another service does not compile. |
| `repository_here::<T>()` | `T` on this service, whatever it declares | |
| `repository_dyn::<T>()` | The same as a `DynRepository<T>`, which is one type for every service | |
| `table_name::<T>()` | Nothing. It returns the checked physical name. | |

A service without its Cargo feature, or a client of another service, does not compile either.

**Table names.** `TableNames` turns the logical name into the physical one with a prefix, a suffix, or an exact name for that table. There is no default, so an environment without a prefix has to say `as_declared()`. Two entities with the same logical name share one physical table in one `Database`. They then need different ids in their keys, because the type is not stored. A name that breaks the rule of the service returns `InvalidTable` with the name, the rule, and the service or the named connection. That happens before anything is sent. In memory, the length together with a MongoDB database name is not checked, because there is no database name.

| Service | `ID` | Connection | Table name |
|---|---|---|---|
| `aws::DynamoDb` | `aws/dynamodb` | `Client` | 3 to 255 of letters, digits, `_`, `-`, `.` |
| `aws::DynamoDbTyped` | `aws/dynamodb-typed` | `Client` | The same |
| `azure::CosmosNoSql` | `azure/cosmos-nosql` | `DatabaseClient` | 1 to 255 characters without `/`, `\`, `?`, `#` or control characters, not `.` or `..`, no space at the end |
| `gcp::FirestoreNative` | `gcp/firestore` | `FirestoreDatabase` | 1 to 1500 bytes without `/`, and not `.`, `..` or `__x__` |
| `gcp::CloudBigtable` | `gcp/bigtable` | `BigtableInstance` | 1 to 50 of letters, digits, `_`, `-`, `.`, not starting with `-` or `.` |
| `oracle::NosqlDatabase` | `oracle/nosql` | `OracleConnection` | A letter, then up to 255 letters, digits or `_` |
| `MongoDb` | `mongodb` | `mongodb::Database` | Not empty, no `$` or NUL, no `.` at the start, no `system.` part, at most 255 bytes together with the database name |
| `Memory` | `memory` | `MemoryTables` | The rule of the service that the entity declares |

Letters are ASCII letters where a rule names them. A name that starts with a letter, has only letters, digits and `_`, and is 3 to 50 bytes long works everywhere. Oracle ignores case, so do not let two names differ only in case. The service still decides about reserved words and other limits, such as 235 bytes for a sharded MongoDB collection.

**Missing tables.** Cosmos DB looks up the container when an entity is opened, and returns `Storage` if it cannot. The other services report a missing table on the first request, and MongoDB and Firestore create it with the first record.

**In memory.** `Database<Memory>` applies the table rule and the limits of the service that the entity declares, together with the limits of JSON text. A unit test then refuses the key of 65 bytes that Oracle NoSQL would refuse. Two repositories with one physical name on one `MemoryTables` see the same records.

**Index attributes.** A repository from a `Database` writes `Mapped::index_attributes` on DynamoDB with every create and replace. The other services ignore them. An adapter that is built by hand does not know them, so its `replace` removes the record from the index. Pass `T::index_attributes` to `with_projection` there.

**More connections.** An application can declare a type that implements `NamedConnection`, for example for a second AWS account or for TencentDB. An entity that declares it does not open on the plain service through `repository`. Two `Database` values of the same type are not told apart. Every service and named connection needs an `ID` of its own, which Keyloom does not check.

**Choice at program start.** Keyloom has no registry. The application compares a configured text with `Service::ID` and calls `repository_dyn` on the matching `Database`. The [README](../README.md#map-an-entity-to-a-table-and-a-provider) shows it.

[ADR-0006](Keyloom-ADR-0006.md) explains the decisions.

## 4. Tournament reference access path

**KL-07 · Primary and secondary identities.** The sample assumes a globally unique match ID. Read the current score by base key. Find the upper semifinals with a separate `ByTournament` KEYS_ONLY GSI. Changing a bracket must leave the base key unchanged. A GSI response identifies records and may lag current state.

| Layout | Partition fields in order | Sort fields in order |
|---|---|---|
| Base table | `pk = M-1042` | `id = MATCH` |
| Native | `tournamentId`, `region`, optional `bucket` | `round`, `bracket`, `pk` |
| Synthetic | `gsi1pk` | `gsi1sk` |

For the native index, the request constrains every partition field plus round and bracket. The trailing `pk` orders tied matches. The sample uses equality on both synthetic attributes. Synthetic ties have no guaranteed order. Round names carry no chronological ordering guarantee.

**KL-08 · Key encoding.** `keys::composite` accepts a nonempty ordered list of validated label/value pairs. Join the fields with literal `#`. Reject a composite over 1,024 bytes. `Shards::partition` separately validates a nonempty base of at most 1,024 bytes before appending an optional suffix. Pass a canonical base from `composite`. The suffix is outside the base length limit.

| Golden vector for M-1042 | Expected value |
|---|---|
| One bucket | `TOURNAMENT#WINTER2024#REGION#NA-EAST` |
| Eight buckets | `TOURNAMENT#WINTER2024#REGION#NA-EAST#SHARD#05` |
| Sort key for both | `ROUND#SEMIFINALS#BRACKET#UPPER` |
| Native bucket at eight | String `05` |

**KL-09 · Routing.** `Shards::new(N)` must reject counts outside 1–64. Hash the original immutable ID bytes with SHA-256, interpret digest bytes 0 through 3 as a big-endian unsigned 32-bit integer and reduce modulo N. Use two decimal digits for a bucket. Omit the bucket field or suffix when N equals one. Readers and writers must use the same count, encoding, ID and schema version. Each write must match exactly one of the N group queries.

**KL-10 · Queries.** The application supplies the projection via `Dynamo::with_projection`. For a repository from a `Database`, `Mapped::index_attributes` supplies it. Projected names and values must be nonempty. Reject duplicate names and collisions with `pk`, `id`, `rev` or `payload`. The example generates one SDK query builder per bucket. Callers must exhaust each cursor to claim a complete result. A failed shard must surface an error or an explicitly incomplete response. The example provides no global cursor, sorted merge or snapshot across pages.

## 5. Hot partitions and change control

**KL-11 · Distinguish group skew from item contention.** Begin with N equal to one. Measure table and index throttling separately. Use actual event frequencies, item sizes, conflict rates, read cost and tail latency. Compare increasing bucket counts under the same trace and choose the smallest that meets the application's cost and latency limits. The count is a persistent schema choice. No background process alters it.

For 100,000 IDs `M-0` through `M-99999` at N equal to eight, the deterministic regression test requires every bucket to contain 11,875–13,125 IDs. For 100,000 repetitions of `M-1042`, all route to bucket 05. This verifies routing only. Logical buckets can share physical partitions.

The optional `ScoreEvent` example partitions by unique event ID and projects a match index bucket based on that event ID. Producers must reuse the ID on retry and resolve duplicate payloads. Aggregation, ordering and reconciliation remain application responsibilities. Never treat an asynchronous total as instantly authoritative.

For a layout or shard-count migration, follow the parallel index and rollback procedure in ADR-0001. The Keyloom rename alone requires no stored-data changes.

## 6. Acceptance and extension

| Requirement | Evidence or acceptance check |
|---|---|
| KL-01 | Build with no features and with all features. Compile the managed example and run the tournament example. |
| KL-02 | `reject_ambiguous_or_unbounded_keys` and `corrupted_identity_does_not_escape_repository`. The shared contract also stores records with the ids `.` and `..`. |
| KL-03–05 | Shared test in `tests/support/mod.rs` against each selected adapter. Exactly one writer wins each race. Stale snapshots fail after deletion and recreation. |
| KL-06 | `tests/failures/` scripts denied access, invalid payloads, unreachable endpoints and lost responses for every adapter without a database. Run it with `--all-features`, because the Cosmos and Bigtable cases need their emulator features. Its ignored tests repeat the lost responses against the local DynamoDB, Cosmos, Oracle and MongoDB engines, and delete a Cosmos container. The contract tests repeat them against the Firestore and Bigtable emulators. `scripts/test-local.sh` runs all of these. Denied access and ambiguous timeouts on a managed service remain deployment checks. |
| KL-13 | `tests/eloquent.rs` runs every sequence of five events, such as another client's write or a lost answer, on the in-memory store. The shared test calls all five methods on each selected adapter. On local databases, eight clients at once must all succeed. |
| KL-14 | `tests/values/` has a table of difficult values with the expected result for each backend. It runs in memory by default and on each local database through `scripts/test-local.sh`. The table runs with both encodings of the Cosmos DB SDK and with both forms on DynamoDB. `aws::typed_contract` reads each form through the other marker and fills an item to the last byte. The failure tests check that a value that cannot be encoded causes no request. |
| KL-15 | `tests/mapping.rs` checks names, limits, foreign snapshots, a choice at run time and a service defined in the test, all in memory. The contract test of each database runs the shared contract through its `Database`, typed and as a `DynRepository`, and `aws::mapped_contract` checks that a record stays in its index. The documentation tests of `src/mapping.rs` hold what must not compile, each with a twin that does. `bigtable_request_has_the_settings_of_the_database` in `tests/failures/gcp.rs` checks the app profile. CI checks that a build without features has no cloud SDK, and that the compiler names a missing feature. |
| KL-07–08 | `tournament_golden_keys` and `aws::cannot_overwrite_metadata` |
| KL-09 | `every_write_belongs_to_exactly_one_read_partition` for N equal to 1, 3, 8 and 64 |
| KL-10 | `aws::native_contract` and `aws::synthetic_contract` query 21 matches after one moves to another bracket. Expect exactly 20 distinct matches with two results per page. |
| KL-11 | `skew_and_single_item_control` and `independent_events_spread_even_for_one_match`. Replay real traffic separately before selecting a production count. |

To add a database, create `src/<provider>/<database>.rs`, declare it in the provider's `mod.rs`, add its SDK and feature to `Cargo.toml`, list the feature under its provider's feature, add a marker type with its `Service` rules to the provider's `mod.rs` and `impl Connect` for it beside the adapter, call the shared contract and `mapped` from a test, and add the database to `tests/values/`. CI finds the feature by itself and fails if no file under `tests/` is gated on it. A new provider also needs a folder, one line in `src/lib.rs`, and a provider feature that `managed` includes. A local emulator needs an entry in `compose.yaml`, or `compose.floci.yaml` for Floci, and in `scripts/test-local.sh` and `docker-acceptance.yml`. Add an arm to `examples/verify_managed.rs` and a row to the README table. To remove a database, delete the same entries. The source of the other adapters stays the same in either case. [ADR-0003](Keyloom-ADR-0003.md) explains the layout.

A new backend must specify its physical key mapping, limits, version lifecycle, error mapping and consistency assumptions. It must follow the steps of KL-14. A backend that stores JSON text can use `JsonText` with its own `Limits`. For another stored form, implement `Marshaler`. The backend must return the version from the write itself, and `Conflict` only for a write that was not stored. Run the shared contract locally and separately against the intended managed service. Record the engine, region, topology, configuration, date and source digest. A failed, unavailable or skipped test supplies no positive evidence. Production approval also requires workload-specific security, recovery, cost and performance evidence.

## 7. Local development contract

**KL-12 · Reproducible service setup.** The project must support each database separately and all six together using the Compose file in the repository root. Every service must have a digest-pinned image, a readiness check and exactly one published loopback port. The local runner must use only the selected database features and must return a failing exit status on invalid arguments, a readiness timeout or a failed test. It must never invoke the managed verification example or use cloud credentials.

| Acceptance case | Expected result |
|---|---|
| `docker compose config --quiet` | Compose parses the file without starting a service. |
| Run the helper with `dynamodb` on a clean stack | Only DynamoDB starts. Both GSI layout tests execute. |
| Run with `cosmos`, `firestore`, `bigtable`, `oracle` or `mongo` individually | The selected adapter's integration test runs alongside its in-process checks. |
| Run without arguments | Six healthy services. Every in-process check and service test passes, and none is ignored. |
| Select `managed` or pass two arguments | Exit with status 2 before contacting Docker or Cargo. |
| Fail startup | Display the service status and exit before testing. |

The [local development guide](Local-Development.md) defines the endpoints and operating commands. [ADR-0002](Keyloom-ADR-0002.md) explains the deployment choice. The [verification record](../VERIFICATION.md) distinguishes expected behavior from completed checks.
