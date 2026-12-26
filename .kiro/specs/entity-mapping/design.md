# Design Document

## Overview

An entity gets a second, optional trait, `Mapped`. It names a table and a service. A `Database` joins that declaration with a client of the application and returns a `Repository`. The adapters keep their types and stay usable without any of this.

Between the entity and each adapter sits one module, `marshal`. It checks a value against the limits of the service, encodes it, decodes the result again, and only then lets the adapter send it.

The code below was compiled and run in a scratch copy of `main` at 2a122f5 with Rust 1.100.1. That copy passed these checks on the in-memory store and on the local versions of all six databases:

- 148 difficult values, 66 nesting depths and 15 record sizes, with all adapters in one build. The values also ran with one adapter per build, except for Oracle, whose SDK always changes `serde_json`. On Cosmos DB they ran with the text form and with the binary form of the SDK.
- About 90 more values from two independent reviews, on DynamoDB, Cosmos DB, MongoDB and in memory. Every record that was accepted could be read and replaced again.
- Random records of 15 shapes, such as flattened maps and nested enums, without a database: 450,000 in each kind of build. Every record that the current version reads was also read by the new one. A comparison of 150,000 records gave the same result in both kinds of build.
- About 20,000 random writes on DynamoDB, Cosmos DB and MongoDB. Every record that was accepted could be read and replaced again.
- The shared contract, and one mapped entity on every database.
- Records written by the current version were read, replaced and deleted by the new one, and the other way round.
- Eleven wrong programs, such as an entity opened on another service, did not compile.
- A service that was defined outside Keyloom, with limits and an adapter of its own, worked through the same methods.

Then [PR 6](https://github.com/VincentChuWaiChow/keyloom/pull/6) and [PR 8](https://github.com/VincentChuWaiChow/keyloom/pull/8) were merged, and the scratch copy took over `main` at 29829a7. With the change of task 3.3, all tests passed again on the six local databases. They include eight clients that use the combined methods at once, through a `Database` and through a `DynRepository`. The tables of values and the random records were not repeated, because the marshalling code did not change.

No managed cloud service was used. The scratch copy is not part of this pull request.

### The request and where it lands

| Asked for | In this design |
|---|---|
| Table name on the entity | `Mapped::TABLE` |
| Cloud provider type and cloud service type on the entity | `type Service = aws::DynamoDb`. The path is the provider, the type is its service. Together they are one value, so a wrong pair does not compile. |
| Interfaces for the operations | `Backend<T>`, which exists, runs the operations. `Connect` opens it for an entity. |
| Interfaces for the rest | `Service` holds the rules of one database, `Marshaler` turns an entity into its stored form and back. |
| Care with marshalling, as in the AWS SDK for PHP | [Marshalling](#marshalling). See the [comparison](#compared-with-the-php-marshaler). |
| Plug and play | A new database adds one marker type, one adapter and one `impl Connect`, in Keyloom or in another crate. Keyloom keeps no list of services. |

### Decisions

| Decision | Reason |
|---|---|
| `Mapped` is separate from `Entity` | Existing entities compile unchanged, and an entity without a fixed place stays possible. |
| The service is a type, not a string or an enum | The compiler finds a wrong service, a wrong client and a missing Cargo feature. Another crate can add its own. |
| Provider and service are one value | Two fields would allow AWS with Firestore. |
| Marker types need no Cargo feature | A crate that only defines entities pulls in no cloud SDK. |
| The declared service is a default | `repository` enforces it, `repository_here` does not. The name in the code shows the exception. |
| Table names have no default naming | A forgotten prefix would let staging write to production. `TableNames::as_declared()` says it out loud. |
| Check first, then encode, decode and compare | Decoding finds records that cannot be read. Comparing what both entities write finds a field that got lost. Neither finds `Some(NaN)`, which JSON text writes like `None`. The check finds that. |
| The limits belong to the service | One place per database. The in-memory store can apply the limits of another service. |
| Refuse what the service documents that it cannot hold | A size limit that depends on an edition or a quota is left to the service. Some rules are stricter on purpose than what the local servers accept: 96 levels of nesting everywhere except in typed attributes on DynamoDB, integers up to 2<sup>53</sup> − 1 on Cosmos DB, 64 bytes of key on Oracle NoSQL, and integers of 64 bits in typed attributes on DynamoDB. The first lets an entity move. The rules for Cosmos DB and Oracle NoSQL follow the provider's documentation, because a local test cannot find the problem. The last exists because a `serde_json::Value` cannot hold a larger integer in every build. A few other refusals also catch values that work today, because the check cannot tell them apart. The table of [newly refused values](#newly-refused-values) says where. |
| No macro | The declaration is four lines. ADR-0001 defers macros. |
| `Marshaler` is a trait, although nothing in Keyloom is generic over it yet | Vince asked for interfaces, and a host can use it in an adapter of its own. JSON text and BSON implement it. Cosmos DB does not, because its SDK encodes the row itself, and neither do typed attributes on DynamoDB, because the adapter also needs their size. Both adapters run the same steps. |

## Architecture

```mermaid
flowchart TD
    E["Entity + Mapped<br/>TABLE, Service"] --> DB
    C[Client of the application] --> DB["Database&lt;S&gt;<br/>client + TableNames"]
    DB -->|"accept_table, then open"| R["Repository&lt;T&gt;"]
    R --> A["Adapter: Backend&lt;T&gt;"]
    A --> M["marshal<br/>check, encode, decode"]
    M -->|fits| D[(Database service)]
    M -->|does not fit| U["Error::Unstorable<br/>nothing sent"]
    S["Service<br/>ID, LIMITS, check_table"] -.-> DB
    S -.-> M
```

| File | Content |
|---|---|
| `src/mapping.rs`, new | `Service`, `Mapped`, `Connect`, `NamedConnection`, `Database`, `TableNames`, `MemoryTables`, the rules of `Memory`. The type `Attributes` moves here, because `src/aws/dynamodb.rs` is behind its feature. That module exports it again, so the old path keeps working. |
| `src/marshal.rs`, new | `Limits`, `Marshaler`, `JsonText`, the check |
| `src/dynamic.rs`, new | `DynBackend`, `DynVersion`, `DynRepository` |
| `src/<provider>/mod.rs` | The marker type and its rules, always compiled |
| `src/lib.rs` | The marker `MongoDb` and its rules, always compiled, because `src/mongo.rs` is behind its feature. `Memory`, as today |
| `src/<provider>/<database>.rs` | The adapter, and `impl Connect` for the marker, behind the feature |

### Order of work

`main` has all that this design needs: the scripted servers in `tests/failures/`, and a `Backend::write` that returns the version token. There are three pull requests, each useful alone:

1. **Marshalling.** It stops new records from getting stuck or changing silently, and it needs nothing from the mapping.
2. **Mapping.** It needs the limits from the first one.
3. **Typed attributes on DynamoDB**, for the tables that ask for them.

The follow-up of PR 6 changes some of the same functions. Whichever is merged second takes the changes of the other.

## Components and Interfaces

### Interfaces

```rust
/// A provider and one of its databases, as one type.
pub trait Service: Send + Sync + 'static {
    /// Stable, such as `aws/dynamodb`. For configuration and messages.
    const ID: &'static str;
    /// The values, the record size and the key length that it can hold.
    const LIMITS: Limits;
    /// The service's own naming rule. The error is the rule, as a sentence.
    fn check_table(name: &str) -> Result<(), &'static str>;
}

/// Eloquent's `$table` and `$connection`.
pub trait Mapped: Entity + 'static {
    /// Logical name. `TableNames` turns it into the name of one environment.
    const TABLE: &'static str;
    type Service: Service;
    /// Written beside the payload on DynamoDB. The other services ignore them.
    fn index_attributes(&self) -> Result<Attributes> { Ok(Vec::new()) }
}
pub type Attributes = Vec<(&'static str, String)>;

/// Ties a service to its client and its adapter. Behind the Cargo feature of the adapter.
pub trait Connect: Service {
    /// The SDK client plus the deployment settings, such as a database or a column family.
    type Connection: Send + Sync;
    type Adapter<T: Mapped>: Backend<T>;
    /// Refuses a physical table name. The default uses `check_table`. In memory, the rule is
    /// that of the service that `T` declares.
    fn accept_table<T: Mapped>(connection: &Self::Connection, name: &str) -> Result<()> { /* default */ }
    fn open<T: Mapped>(connection: &Self::Connection, table: &str)
        -> impl Future<Output = Result<Self::Adapter<T>>> + Send;
}

/// A second connection to a service, such as another AWS account.
pub trait NamedConnection: Send + Sync + 'static {
    /// Different from every other `Service::ID` in the application. Keyloom cannot check this.
    const ID: &'static str;
    type Service: Service;
}
// Every NamedConnection is a Service, and Connect if its service is.

/// What one service can hold. The fields are private, so a new rule breaks nobody.
#[derive(Clone, Copy, Debug)]
pub struct Limits { /* private */ }
impl Limits {
    /// JSON text of any size.
    pub const TEXT: Self;
    /// The strictest rule of every service, apart from typed attributes on DynamoDB.
    pub const PORTABLE: Self;
    pub const fn with_max_bytes(self, bytes: usize) -> Self;
    pub const fn with_max_key_bytes(self, bytes: usize) -> Self;
    pub const fn with_integers(self, min: i64, max: i64) -> Self;
    /// Runs every step of a write of JSON text except the request: values, size, decoding, key and
    /// comparison.
    pub fn check<T: Entity>(&self, entity: &T) -> Result<()>;
}

/// Turns an entity into what an adapter stores, and back.
pub trait Marshaler {
    type Stored;
    fn marshal<T: Entity>(&self, value: &T) -> Result<Self::Stored>;
    fn unmarshal<T: Entity>(&self, stored: Self::Stored) -> Result<T>;
}
/// JSON text within the limits of one service. An adapter outside Keyloom can use it too.
pub struct JsonText(pub Limits);
```

### Building repositories

```rust
pub struct Database<S: Connect> { /* connection, tables */ }
impl<S: Connect> Database<S> {
    pub fn new(connection: S::Connection, tables: TableNames) -> Self;
    /// The checked physical name, for code that builds an adapter itself.
    pub fn table_name<T: Mapped>(&self) -> Result<String>;
    /// Opens the entity on the service it declares. Any other service is a compile error.
    pub async fn repository<T: Mapped<Service = S>>(&self) -> Result<Repository<T>>;
    /// Opens the entity here, whatever service it declares.
    pub async fn repository_here<T: Mapped>(&self) -> Result<Repository<T, S::Adapter<T>>>;
    /// The same behind one type for every service, for a choice made when the program starts.
    pub async fn repository_dyn<T: Mapped>(&self) -> Result<DynRepository<T>>;
}

impl TableNames {
    pub fn as_declared() -> Self;
    pub fn affixed(prefix: impl Into<String>, suffix: impl Into<String>) -> Self;
    /// Uses `name` as it is, for every entity that shares the table of `T`.
    pub fn exact<T: Mapped>(self, name: impl Into<String>) -> Self;
}

/// `Repository<T>` is `T` on the service it declares. `Repository<T, B>` names the adapter.
pub struct Repository<T, B = <<T as Mapped>::Service as Connect>::Adapter<T>> { /* as today */ }

pub struct DynBackend<T>(/* any Backend<T> */);
impl<T: Entity + 'static> DynBackend<T> {
    pub fn new(backend: impl Backend<T> + 'static) -> Self;
    /// The concrete adapter, for what only one database offers, such as `Dynamo::query_index`.
    pub fn downcast_ref<B: 'static>(&self) -> Option<&B>;
}
pub type DynRepository<T> = Repository<T, DynBackend<T>>;

#[non_exhaustive]
pub enum Error {
    // The existing variants stay.
    #[error("{service} does not accept the table name {name:?}: {rule}")]
    InvalidTable { name: String, service: &'static str, rule: &'static str },
    #[error("cannot store {path}: {reason}")]
    Unstorable { path: String, reason: String },
    #[error("the snapshot came from another adapter")]
    ForeignSnapshot,
}
```

The connection types are new, except for the SDK clients:

```rust
#[derive(Default)]
pub struct MemoryTables { /* private */ }        // keyloom::mapping
impl FirestoreDatabase {                         // keyloom::gcp::firestore
    pub fn new(client: Client, database: impl Into<String>) -> Self;
}
impl BigtableInstance {                          // keyloom::gcp::bigtable
    pub fn new(client: BigTable, family: impl Into<String>, app_profile: impl Into<String>) -> Self;
}
impl OracleConnection {                          // keyloom::oracle::nosql
    pub fn new(handle: Handle) -> Self;
    pub fn with_limits(self, limits: Limits) -> Self;
}
impl OracleNosql {                               // the existing adapter
    pub fn new(handle: Handle, table: impl Into<String>) -> Self;
    pub fn with_limits(self, limits: Limits) -> Self;
}
```

Their fields are private, so a later setting is a new method and breaks nobody. `with_limits` is optional.

### Source-level breaks

1. `OracleNosql` gets a constructor and private fields. Code that builds the struct by hand has to call `OracleNosql::new`. Code that reads `handle` or `table` from it has to keep its own copy.
2. This one still compiles: code that looks for `Json` or `Storage` after a write of a value that cannot be encoded gets `Unstorable` instead.

### Use

```rust
// In the crate that holds the entities. It needs no Keyloom feature and no SDK.
impl Mapped for Match {
    const TABLE: &'static str = "tournament";
    type Service = aws::DynamoDb;
}

// In the application. The client is built with the AWS SDK, as today.
let aws = Database::<aws::DynamoDb>::new(client, TableNames::affixed("staging_", ""));
let matches: Repository<Match> = aws.repository().await?;   // table staging_tournament

// The same entity on another database.
let copy = mongo.repository_here::<Match>().await?;

// A second AWS account. Through `repository`, an entity that declares it does not open on the first one.
pub enum Reporting {}
impl NamedConnection for Reporting {
    const ID: &'static str = "aws/reporting";
    type Service = aws::DynamoDb;
}
```

A choice at program start is a `match` in the application. This is its `config/database.php`:

```rust
match choice.unwrap_or(<T::Service as Service>::ID) {
    aws::DynamoDb::ID => aws.repository_dyn::<T>().await,
    MongoDb::ID => mongo.repository_dyn::<T>().await,
    <Reporting as Service>::ID => reporting.repository_dyn::<T>().await,
    Memory::ID => memory.repository_dyn::<T>().await,
    other => Err(unknown(other)),
}
```

A named connection needs the long form, because both of its traits have a constant `ID`.

Keyloom does not offer this as a registry. A registry needs either a closed list of services, which ends plug and play, or lookups that fail at run time where the compiler could have helped. A prototype of one took 815 lines.

### Services

| Marker | `ID` | Connection | Table rule, from the provider's documentation, its server or its SDK |
|---|---|---|---|
| `aws::DynamoDb` | `aws/dynamodb` | `Client` | 3 to 255 of letters, digits, `_`, `-`, `.` |
| `aws::DynamoDbTyped` | `aws/dynamodb-typed` | `Client` | The same |
| `azure::CosmosNoSql` | `azure/cosmos-nosql` | `DatabaseClient` | 1 to 255 characters without `/`, `\`, `?`, `#` or control characters, not `.` or `..`, no space at the end |
| `gcp::FirestoreNative` | `gcp/firestore` | `FirestoreDatabase` | 1 to 1500 bytes without `/`, and not `.`, `..` or `__x__` |
| `gcp::CloudBigtable` | `gcp/bigtable` | `BigtableInstance` | 1 to 50 of letters, digits, `_`, `-`, `.`, not starting with `-` or `.` |
| `oracle::NosqlDatabase` | `oracle/nosql` | `OracleConnection` | A letter, then up to 255 letters, digits or `_` |
| `MongoDb` | `mongodb` | `mongodb::Database` | Not empty, no `$` or NUL, no `.` at the start, no `system.` part, 255 bytes together with the database name. MongoDB allows only 235 for a sharded collection, which is left to the server. |
| `Memory` | `memory` | `MemoryTables` | The rule of the service that the entity declares. An entity that declares `Memory` itself needs a name that is not empty, and gets `Limits::TEXT`. |

A name that starts with a letter, holds only letters, digits and `_`, and is 3 to 50 bytes long including the prefix works on all of them. Oracle ignores case and keeps a few reserved words, so do not use names that differ only in case.

MongoDB sits outside the providers, as its feature does today, because several providers offer the protocol. TencentDB is a `NamedConnection` with the service `MongoDb`.

### Marshalling

A write goes through these steps. Any failure returns `Error::Unstorable`, and nothing is sent.

1. **Check.** The entity is serialized into a serializer that stores nothing. It keeps the path of the current field and stops at the first part that the service cannot hold.
2. **Encode**, as today.
3. **Size.** The encoded record is compared with the limit.
4. **Decode** the encoded form into the entity type, as a read does. Compare its key, check its length, and run step 1 on the decoded entity. This finds a skipped field without a default, a custom `Deserialize` that does not match, a skipped key field, and an entity that could be read but not written again.
5. **Compare.** The decoded entity is encoded as JSON text again. If the text is another one, both are parsed and compared. Any part that is missing, new or different is refused with its path. Inside a set, the index in the path can point at another element. These differences do not count:
   - The notation of a number, so `5` equals `5.0`.
   - The order of a list, because a `HashSet` has none.
   - A field that only the decoded entity writes, if it is null. Nothing is lost then. A null that only the original writes is refused, also inside a list. There, a null is recognized by its name and by everything around it.
   - The order of the words in a text, because a `HashMap` that is stored as one text has another order after each read. Spaces, quotes, `\` and the characters `, ; : = | & ( ) [ ] { }` separate words. If the text is a JSON object or list, it is parsed and compared by these rules instead. A JSON text inside that text counts as words, so that a text from a user cannot fill the stack.
   - Everything, if the original itself writes another text the second time, for example because it encrypts with a random nonce.

The reviews of the finished code added step 5. Without it, a field could get lost without an error.

Cosmos DB does not return a record exactly as it was sent. For its limits, steps 4 and 5 first bring the text into the form that comes back: whole floats have no decimal point, and an object with one of the service's own names has the extra entry. The in-memory store and `Limits::PORTABLE` do the same, so they find the same problems.

An error message never quotes a value. The text of a Serde error is kept only when it names a missing or repeated field. Any other text is replaced by a fixed sentence. The path, and the message about a repeated name, can contain a map key. An application that logs these errors should not use secrets or personal data, such as an email address, as map keys.

| Rule | JSON text: Memory, DynamoDB, Firestore, Bigtable, Oracle | Cosmos DB | MongoDB |
|---|---|---|---|
| NaN and infinity | Refused | Refused | Stored |
| Integers | Every size | Up to 2<sup>53</sup> − 1 in both directions, because Microsoft documents every number as an IEEE 754 double | `i64`. The types `i128` and `u128` are refused. |
| Numbers inside a `serde_json::Value` | Within the range of an `f64`, with any number of digits | Not more digits than an `f64` holds, and the rule for integers | The same as on Cosmos DB, with integers up to `i64` |
| Map keys | Strings, integers, floats and booleans | Strings and integers. The SDK cannot send the others in its default form. | Strings only, without NUL |
| A name that occurs twice in one object, for example through a flattened map or the tag of an enum | Refused | Refused | Refused |
| `serde_json::value::RawValue` | Checked like any other value | Refused, because the service does not keep text | Refused |
| Names that change the type | The private names of `serde_json` are refused as map keys. | The same | The same, and the names of Extended JSON, such as `$oid` and `$numberLong`. Field types from the `bson` crate, such as `ObjectId`, keep working. |
| Names of the service | None | The map keys `_etag`, `_rid`, `_self` and `_ts` are refused, because the emulator adds an entry to such a map. Struct fields may have these names, unless the struct also has a flattened field or `deny_unknown_fields`. Enum variants that hold a value may not. | None |
| Nesting | 96 levels | 96 levels | 96 levels |
| Record size | DynamoDB: 409,600 bytes, counted as DynamoDB documents it, with index attributes. Bigtable: 100 MiB, the hard limit of one cell. Firestore and Oracle NoSQL depend on an edition or a quota. | 2 MiB. Microsoft writes 2 MB, and the emulator accepts 2 MiB. | 16 MiB |

In memory, an entity that declares MongoDB has to follow the rules for JSON text as well. NaN is refused there, although MongoDB stores it.

`Limits::PORTABLE` is the strictest of all, apart from [typed attributes on DynamoDB](#typed-attributes-on-dynamodb), with a key of 64 bytes and 1 KiB of the DynamoDB item kept free for the fields beside the payload. `Limits::PORTABLE.check(&entity)` tells in a unit test whether an entity fits everywhere.

The nesting limit is one number for all services, so that an entity can move. Only [typed attributes on DynamoDB](#typed-attributes-on-dynamodb) hold fewer levels. MongoDB documents 100 levels and `serde_json` reads 127. The limit of 96 leaves room for the row around the entity.

**The same result in every build.** Cargo turns on a feature of a library for the whole program. The Oracle SDK turns on `serde_json/arbitrary_precision`. The parser then hands out some numbers as a map, and a float inside a tagged, untagged or flattened type cannot be read. In such a build the text is first parsed into a `serde_json::Value`. Every number in it that is written as a float then gets the notation of an `f64`, if that has the same digits, because `serde_json` hands out only that notation as a number. An integer stays as it is, so that a `u128` can be read. If this way fails, the text is read directly, as today. An integer beyond 64 bits in a `serde_json::Value` inside a flattened type needs that. On MongoDB, numbers inside a `serde_json::Value` are turned back into plain BSON numbers before the write.

**Whole floats on Cosmos DB.** The emulator returns a large whole float without a decimal point. In the text form it sends the shortest digits and fills up with zeros, in the binary form the exact value. Since a write refuses integers beyond 2<sup>53</sup> − 1, such a number can only be a float, and it is read as one. Without this rule the record would come back with an integer that the next `replace` refuses.

**Cost.** For every write, the entity is checked, encoded and decoded, and the decoded entity is checked and encoded again. In a release build, a JSON record of 6.5 KB took about 90 µs to marshal, against 9 µs for encoding alone. A record of 260 KB took about 3.5 ms, against 0.35 ms. The same records with a `HashSet` took about 280 µs and 12 ms, because the two texts differ and have to be parsed. MongoDB needs two to four times as long, because the record is also encoded to bytes and decoded from them. With `arbitrary_precision`, the large record took about 8 ms to marshal, and about 5 ms to read against 0.9 ms. This is one machine and one kind of record. Small records do not notice it next to a network request. The largest ones do.

#### Compared with the PHP Marshaler

The class is [`Aws\DynamoDb\Marshaler`](https://docs.aws.amazon.com/aws-sdk-php/v3/api/class-Aws.DynamoDb.Marshaler.html).

| PHP | Keyloom |
|---|---|
| An unsupported value throws, unless an option says otherwise | Refused, always |
| `ignore_invalid` drops the value, `nullify_invalid` stores null | Not offered, because data is lost and nobody notices |
| `wrap_numbers` and `number()` keep large numbers exact | Not needed. The Rust field type keeps the number exact. |
| `binary()` marks a string as bytes | Bytes are stored as Serde writes them, a list of numbers in JSON text |
| `set()` marks a list as a DynamoDB set | A Rust set is stored as a list |

#### Accepted changes

These values are stored and read back slightly differently.

| Value | Reads back as | Where |
|---|---|---|
| Two values that the serde code of a type writes in the same way | The one that this code picks | Everywhere, as today |
| A number in an untagged enum that has another number variant before it, such as `I(5)` behind `F(f64)` | The first variant that matches, `F(5.0)`, if it holds the same number. Behind an `f32`, the digits that it writes count, so 1700000100 comes back as 1700000128. | Everywhere, as today |
| `-0.0` | `0.0` | Cosmos DB, as today |
| A field `_attachments` that is `None` and left out, in a struct with a field `_etag`, `_rid`, `_self` or `_ts` | `Some("attachments/")` | Cosmos DB, as today |
| A whole float such as `1.0`, inside a `serde_json::Value`, a `bson::Bson` or an untagged enum with an integer variant | `1`. For an `f32` in the text form of Cosmos DB and in typed attributes on DynamoDB, the digits that it writes count, so 1700000128 comes back as 1700000100. | Cosmos DB, as today |
| An integer beyond 2<sup>53</sup> that is also the value or the shortest notation of an `f64`, such as 2<sup>60</sup>, in one of those three types and written by an older version | The same number as a float. An untagged enum can come back as another variant, and `replace` stores what was read. If that variant holds an `f32`, the number loses digits. | Cosmos DB, new |
| `Bson::Int64` that fits 32 bits | `Bson::Int32` | The databases without BSON, as today. New on Cosmos DB with the binary form |
| A number with more digits than an `f64` holds, inside a `serde_json::Value`. Only a build with `arbitrary_precision` can have one. | Itself in such a build, rounded in another | JSON text, as today |
| `1.50`, `1E2` or `-0` inside a `serde_json::Value`, or in another type that keeps the text of a number, such as a `rust_decimal::Decimal` with its module `arbitrary_precision`. Only in a build with `arbitrary_precision`. | `1.5`, `100.0` or `-0.0`, which that build does not treat as equal. A decimal keeps its value and loses zeros at the end. With more than 15 digits and such zeros it can be refused. Store it as a string if that matters. On Cosmos DB `1.5`, `100` or `0` | Cosmos DB, as today. New on the others |
| A number in the `serde_json::Value` variant of an untagged enum that has another number variant before it, in a build with `arbitrary_precision` | The first variant that matches, as in every other build. In an old record, a number that this variant cannot hold exactly then loses digits or reads as infinity. A write of it is refused. | Everywhere, new in such a build |
| `serde_json::value::RawValue` | The same JSON, but spaces, the order of names and the notation of numbers can change, and of a repeated name only one is kept | JSON text in a build with `arbitrary_precision`, new |
| The order in a map type that keeps one, such as `IndexMap` | Possibly sorted by name. Typed attributes on DynamoDB are always sorted. | Cosmos DB, typed attributes on DynamoDB, and JSON text in a build with `arbitrary_precision` |

The first row covers many cases, because Keyloom cannot see the intention behind such code. Examples:

- `Some(None)`, `Some(())` and `Some(Value::Null)` are written as null and read back as `None`, unless `skip_serializing_if` then leaves the field out.
- A field with `skip` reads back as its default.
- A flattened `Option` that is `None` reads back as `Some`, if all fields inside are optional.
- The entries of a flattened map move into a flattened `Option` that is declared before it, if they fill all of its fields that are not optional.
- An entry of a flattened map that has the name of another variant of a flattened enum beside it can become the enum, and the enum an entry, if its name sorts first and both values fit. This concerns stores that read entries in the order of their names: always typed attributes on DynamoDB, JSON text in a build with `arbitrary_precision`, and possibly Cosmos DB. The check does not notice it, because both values are written in the same way.
- An untagged enum reads back as the first variant that matches, if that variant writes the same or adds only nulls.
- A `bson::Document` with a name such as `$oid` reads back as an `ObjectId`, if the content fits.
- A `with` module that keeps whole seconds loses the rest.

#### Newly refused values

A write of these values usually succeeds today and returns `Unstorable` in the future. A stored record that can be read today can still be read and deleted. If it holds a refused value, `replace` returns `Unstorable` until the application changes that value. If the key itself is too long, raise the key limit. [Known limits 14 and 15](#known-limits) are exceptions.

| Value | Where | What happens today | Why it is refused |
|---|---|---|---|
| NaN and infinity | All except MongoDB | The record cannot be read. `Some(NaN)` reads back as `None`. | JSON has no such number. |
| Integers beyond 2<sup>53</sup> − 1 | Cosmos DB | The emulator keeps 64-bit integers. Larger ones change or cannot be read. | The documentation promises a double. Store such an id as a string. |
| A number inside a `serde_json::Value` that has more digits than an `f64` holds. Only a build with `arbitrary_precision` can have one. | Cosmos DB and MongoDB | Cosmos DB rounds it. MongoDB stores it as a map with a private name of `serde_json`. | The value changes. |
| A number beyond the range of an `f64`, such as `1e400`, inside a `serde_json::Value`. Only such a build can have one. | Everywhere | On Cosmos DB the write fails. The others keep it, but a program without `arbitrary_precision` reads the record wrongly or not at all. | One result in every build |
| A number in an untagged enum that an earlier variant accepts but cannot hold exactly, such as 0.123456789 or 1e300 behind an `f32`, or 2<sup>60</sup> + 1 behind an `f64` | Everywhere, apart from [known limit 5](#known-limits) and the integers behind an `f32` in the table above | It loses digits or comes back as infinity. With `arbitrary_precision`, one in a `serde_json::Value` comes back unchanged. | The first variant that matches takes it. |
| A variant of an untagged enum that has more fields than an earlier variant that matches too | Everywhere | It comes back as the earlier variant, without the other fields. | The value changes. Declare the longer variant first. |
| A field with `skip_deserializing` whose value is not its default | Everywhere | It is stored, but comes back as the default, and the next `replace` stores that. | The value changes. Leave the field out with `skip`, or let it be read. |
| A field that `Deserialize` changes, for example to lower case | Everywhere | It is stored as it is and comes back changed. | The value changes. Change it before the write. |
| An entry of a flattened map that has an alias of an optional field beside it, or the name of a field in a flattened `Option` beside it, if another field in there is missing that is not optional | Everywhere | The entry is lost, or it moves to the field. | The value changes. |
| Any other value that reads back as one with more, fewer or other fields or elements. Examples are `None` in a field that `skip_serializing_if` leaves out and whose default is a value, `Some(Value::Null)` in such a field, and a list with repeated elements in an untagged enum behind a set | Everywhere | It is stored and comes back changed. | The value changes. |
| A time or a duration that is stored as a float with fractions of a second, such as `TimestampSecondsWithFrac` and `DurationSecondsWithFrac` of `serde_with`, if it writes another number after the read. In one test these were 6 to 7 of 100 timestamps and 2 of 100 durations. | Everywhere | It moves by some nanoseconds. | The value changes. Whether it does depends on the value, so use a format with whole numbers or a string. |
| A `HashMap` or `HashSet` that is stored as one text, if that text is not JSON and has other separators than those of step 5, or if it is compressed, encrypted or encoded as Base64. Whether it is refused depends on chance. | Everywhere | It works. | Another order looks like another value. Use a `BTreeMap` or `BTreeSet`. |
| An object in an untagged enum that holds `-0.0` or a whole float, if an earlier variant takes an integer and has fewer fields | Cosmos DB | It comes back as the earlier variant, without the other fields. | The service returns `-0.0` as `0`. |
| The `f32` 7.038531e-26 and its negative. No other `f32` is concerned. | In a tagged, untagged or flattened type: everywhere except MongoDB. In a plain field: Cosmos DB and typed attributes on DynamoDB, in a build without `arbitrary_precision`. | In such a type, the last digit changes. The plain field comes back unchanged. | serde and `serde_json` read it through an `f64`, and it is rounded twice. |
| Names of Extended JSON, in a map or as a field | MongoDB | Most cannot be read or change. Some come back unchanged, such as a valid `$oid`. | The driver stores another type. |
| Integers above `i64::MAX` inside a `serde_json::Value` | MongoDB, in a build with Oracle | Stored as a map with a private name of `serde_json` | BSON has no such integer. In other builds the write fails today. |
| 97 levels of nesting or more | Everywhere | JSON text can be read up to 127 levels, and a `RawValue` at any depth, Cosmos DB up to at least 102 and MongoDB up to 179. Beyond 127, JSON text is stored and cannot be read. | One limit for all services |
| The map keys `_etag`, `_rid`, `_self` and `_ts` | Cosmos DB | The map comes back with an extra entry, `_attachments`. If it has that entry already, it comes back unchanged. | The value changes. |
| A field with one of these names in a struct that has a flattened field | Cosmos DB | It works. | serde writes such a struct as a map, so the check cannot tell them apart. |
| An enum variant with one of these names that holds a value | Cosmos DB | The record cannot be read. | The enum does not accept the extra entry. |
| A field with one of these names in a struct with `deny_unknown_fields` | Cosmos DB | The record cannot be read. | The struct does not accept the extra entry. |
| A map with boolean or float keys | Cosmos DB | It works in the text form only. In the default form the SDK fails. | One result for both forms |
| A whole float up to 2<sup>53</sup> − 1 in a type whose own `Deserialize` accepts only floats, in a build without `arbitrary_precision` | Cosmos DB | The record cannot be read. | The service returns `1.0` as `1`. With `arbitrary_precision` such a type can read it. |
| `serde_json::value::RawValue` with something that `serde_json` cannot parse into a `Value`, such as `1e999` or half of a surrogate pair, or with a private name of `serde_json` | JSON text | It works. | The content is checked like any other value. |
| `serde_json::value::RawValue` | Cosmos DB and MongoDB | Cosmos DB changes it in the text form and fails in the default form. On MongoDB it cannot be read. | Neither keeps text. |
| A name that occurs twice in one object | Everywhere | One of the two is lost, or the record cannot be read. An enum can come back as another variant. | The value changes. |
| Two flattened maps in one struct, or a flattened map declared before a flattened struct | Everywhere | The first map comes back with the entries of the other part as well. | The value changes, and it could not be written again. Declare one map, and declare it last. |
| A flattened map beside a flattened enum that is untagged or has a `tag` without `content`, or beside a flattened struct that itself has a flattened field, in any order | Everywhere | The map comes back with the entries of the other part as well, even if it was empty. | The same. Put one of the two into a field with a name. This changes the stored form, so convert existing records. |
| A map key that starts with `$serde_json::private::` | Everywhere | It depends on the features of the build. | A build with `arbitrary_precision` reads the map as a number. |
| A 128-bit integer, or a map with integer keys, in a tagged, untagged or flattened type | JSON text, Cosmos DB and typed attributes on DynamoDB. For typed attributes, and for Cosmos DB in a build without the MongoDB driver, it also concerns an enum with `tag` and `content`, if the name of the content sorts before the tag. | The record cannot be read. | serde does not support it. With `tag` and `content`, the entries are read there in the order of their names. |
| A float in a tagged, untagged or flattened type, if this or another such type in the record has a `serde_json::Value` with an integer beyond 64 bits. Only a build with `arbitrary_precision` can have one. | JSON text | The record cannot be read. | No way of reading supports both. |
| A skipped field without a default, or a `Deserialize` that does not match | Everywhere | The record cannot be read. | It would be stuck. |
| A key field that serde skips | Everywhere | A read returns `InvalidKey` or `KeyMismatch`. | It would be stuck. |
| A record of more than 2 MiB as JSON text | Cosmos DB | The emulator accepts it in the default form, if that is smaller. | Microsoft documents [2 MB of JSON text](https://learn.microsoft.com/en-us/azure/cosmos-db/concepts-limits). |
| More than 100 MiB of JSON text | Bigtable | The emulator accepts it. | It is the documented limit of a cell. |
| A key of more than 64 bytes | Oracle NoSQL, unless the host sets other limits | It works on the Community Edition. | See the next section. |

### Key length on Oracle NoSQL

Oracle documents at most 64 bytes of primary key for its cloud service. A larger limit can be requested. Two UUIDs as partition and id already take 72. The Community Edition used in local tests has no such limit, so a local test passes and production fails.

The default is therefore the documented limit, `oracle::NosqlDatabase::LIMITS`. An application with a higher limit passes `Limits::TEXT.with_max_key_bytes(n)`. One that runs the server itself passes `Limits::TEXT`, which has no limit. Only `create` and `replace` check the key, so existing records can still be read and deleted.

## Data Models

Stored forms do not change, with one exception on MongoDB that is described below. Stored records need no conversion, and old and new versions of Keyloom can share a database.

In the scratch copy, both versions wrote the same bytes for all test entities on every database, with one exception. In a build with the Oracle feature, the current version stores a number inside a `serde_json::Value` on MongoDB as a map with a private name of `serde_json`. The new version stores a plain number and reads both.

### Typed attributes on DynamoDB

Vince chose this on 26 December 2026. [ADR-0007](../../../docs/Keyloom-ADR-0007.md) explains the decisions, and KL-14 has the rules.

A second marker for the same database, `aws::DynamoDbTyped`, writes `payload` as a map (`M`) instead of a string (`S`). An entity opts in by declaring it, and JSON has to write it as an object. The marker has limits of its own, so the in-memory store applies them in tests too.

| | `payload` as `S`, today | `payload` as `M` |
|---|---|---|
| In the AWS console and other SDKs | One string | Typed fields |
| Conditions and updates on a field | No | Possible, but Keyloom has no method for them yet |
| Size of the sample `Match` | 186 bytes | 159 bytes |
| Size of an order with 20 lines | 2,734 bytes | 2,183 bytes |
| Integers beyond 64 bits | Stored | Refused |
| Floats of 1e126 and more, or nonzero below 1e-130 | Stored | Refused |
| Nesting | 96 levels | 31 levels, `payload` included |
| Names of fields and map keys | Any | 1 to 65,535 bytes |
| `serde_json::value::RawValue` | Stored | Refused |

A table index needs a top-level attribute in both forms, so `index_attributes` stays.

The reader accepts both forms, whichever marker is used, so the rows of one table can be mixed. It has to reach every program that reads the table before the first program writes the new form. A version without it returns `Corrupt` for such a row. No version of Keyloom has been published, so the reader is a commit of its own before the writer, and a program that needs the time between them can take only the first one.

DynamoDB can return a number as a plain decimal: `1.0` as `1`, `-0.0` as `0` and `1e21` with all its zeros. DynamoDB Local does that for a top-level attribute, and returns the numbers inside a map as they were sent. The adapter accepts both. It brings the numbers into one form before step 4 and after each read. A whole `f64` within 64 bits becomes the integer with its exact value, and an `f32` the integer that its shortest digits give. A type that expects a float still reads one. The [accepted changes](#accepted-changes) and [newly refused values](#newly-refused-values) for whole floats, the notation of numbers and the order of a map on Cosmos DB therefore apply here too. Integers beyond 2<sup>53</sup> stay integers.

DynamoDB does not keep the order of a map. The adapter sorts the entries by name before step 4 and after each read, so that a record reads the same every time and in every build. Without that, a build with MongoDB would read them in a random order, because its driver turns on `serde_json/preserve_order`.

A `replace` converts a record only if the value fits the new form. Otherwise it returns `Unstorable`, and the record can still be read and deleted. This can happen in both directions, because the JSON text of a typed record can be larger than 400 KiB.

Measured on DynamoDB Local 3.3.2: 31 nested lists and maps are accepted and 32 refused, an empty name inside a map is refused, and a nonzero number below 1e-130 is refused. A name of more than 50,000 bytes gets an internal error there, although AWS documents 64 KB, so the write returns `Storage`. The documentation calls the size of a number approximate. The local server counts it exactly as KL-14 says, and an item filled by that rule is accepted, while one more byte is refused. The managed service may count a number differently. It would then refuse a record just below the limit, and the write returns `Storage`.

## Correctness Properties

**Property 1: Exact or refused.** *For any* value and any service, a write is accepted, and a read then returns the same value apart from the [accepted changes](#accepted-changes), or it is refused with `Unstorable`. Where the largest record depends on an edition or a quota, the service refuses it instead, and nothing is stored.
**Validates: Requirements 6.1, 6.2, 6.3, 6.4, 6.5, 6.6, 6.9**

**Property 2: Nothing unreadable.** *For any* accepted write, the entity type decodes the stored record, the decoded entity has the key under which it is stored, and a `replace` accepts it unchanged, apart from [known limit 16](#known-limits).
**Validates: Requirements 7.1, 7.2, 7.3, 7.4**

**Property 3: Refusals are local.** *For any* write that ends in `Unstorable`, `InvalidTable` or `ForeignSnapshot`, no write request was sent, and the stored record is as it was.
**Validates: Requirements 3.4, 4.4, 6.2, 9.1, 11.5**

**Property 4: Features do not matter.** *For any* value and any service, the stored record and the value that is read are the same in a build with one adapter and in a build with all of them, apart from the [accepted changes](#accepted-changes) and the [newly refused values](#newly-refused-values) that name a kind of build.
**Validates: Requirements 8.1, 8.2**

**Property 5: One table per name.** *For any* two entities that declare the same table, one `Database` opens them on the same physical table.
**Validates: Requirements 4.1, 4.3, 5.2**

**Property 6: Portable means portable.** *For any* entity that `Limits::PORTABLE.check` accepts, every built-in service with its default limits accepts it, apart from `aws::DynamoDbTyped`, index attributes and the cases in [known limits 12 and 13](#known-limits).
**Validates: Requirements 5.3**

**Property 7: Old data stays readable.** *For any* record that the previous version wrote and could read, the new version reads the same value, and the other way round, apart from the [accepted changes](#accepted-changes) and [known limits 14 and 15](#known-limits).
**Validates: Requirements 11.1**

**Property 8: No value in an error.** *For any* refused entity, the error text contains no field value.
**Validates: Requirements 6.7, 6.8**

## Error Handling

| Error | When | What the caller can do |
|---|---|---|
| `InvalidTable` | A repository is opened. The physical name breaks the rule of the service. | Fix the declaration or the naming of the environment. |
| `Unstorable` | `create` or `replace`, before the write is sent | Fix the value. Calling again helps only in one case of [known limit 5](#known-limits). The path names the field, the record or the key. |
| `ForeignSnapshot` | `replace` or `delete` through a `DynRepository`, with a snapshot from another adapter | Fix the code. It is not `Conflict`, because a caller answers that by reading and trying again, and here that would never end. |
| `Storage` from `repository` | Cosmos DB could not look up the container | Check that it exists and that the client may read it. |

`first_or_create` and `update_or_create` retry only after `Conflict`, so they pass these errors on.

A value that cannot be encoded returns `Json` on five stores today and `Storage` on Cosmos DB and MongoDB. All of them return `Unstorable` in the future. Decoding errors of a read stay as they are.

### Known limits

1. **Two entity types with the same key in one table read each other's records.** The type is not stored. Give every type its own id, such as `MATCH` and `REFEREE`, or its own table.
2. **Two databases of the same service have the same type.** The compiler does not notice when production and audit are swapped. Declare a `NamedConnection` for one of them.
3. **A snapshot from another database of the same adapter gives `Conflict`**, as today. KL-04 already forbids it.
4. **A type that writes something else each time** can pass the check and fail later, because the entity is serialized more than once. Its fields are not compared either. A field that is written but not read, with the current time as its default, passes if the write takes place within the precision of that time. Each read then gives another time.
5. **A change that `Serialize` hides** goes unnoticed. `Entity` does not require `PartialEq`, so only what the entities write can be compared. The first row of the accepted changes comes from this. A list that comes back in another order goes unnoticed too, and so do the words of a text. In a JSON text that is stored in a field, only the last entry of a repeated name is compared, so an entry can get lost there. A null that moves between two parts of a list goes unnoticed if everything around it is the same in both. So does an integer beyond 64 bits that a type reads through an `f64`, in a build without `arbitrary_precision`, because the comparison reads it the same way. On MongoDB, so does NaN that comes back as null, because both are null in JSON. The reverse can happen with a `HashMap` or `HashSet` that is stored as one text. If other characters separate its entries, such as `-` or `/`, or if the text is also compressed, encrypted or encoded as Base64, another order looks like another value. The write is then refused, and the next attempt can succeed. Use a `BTreeMap` or `BTreeSet`.
6. **A missing table is found late**, except on Cosmos DB. The other SDKs report it on the first request.
7. **No managed cloud service has been tested.** Most limits come from documentation. The record size and the refused map keys of Cosmos DB come from its emulator, and the 96 levels are our choice. A managed service can still refuse a record that passes these checks.
8. **The local Cosmos DB tests use the text form**, as they do today, although the SDK sends a binary form by default. The new table of values runs with both.
9. **An adapter built by hand does not use `index_attributes`.** A `replace` through `Dynamo::new` without `with_projection` removes the record from its index. Use a `Database`, or pass `T::index_attributes` to `with_projection`.
10. **The in-memory database compares only the payload with the size limit.** A record a few hundred bytes below the limit can still be refused on DynamoDB or Cosmos DB, which also count the key and the other fields. Index attributes are not checked in memory at all.
11. **A record that is stuck today stays stuck.** The new version stops new ones. An existing one has to be repaired or removed with the database's own SDK.
12. **`Limits::PORTABLE` and the in-memory database do not know some rules of the SDKs.** The Cosmos DB SDK cannot encode a map whose keys have an `Option` type in its default form. The MongoDB driver cannot decode a type whose own `Deserialize` asks for a borrowed `&str`. Both adapters return `Unstorable` for these. A struct with the name and the field of a type of the `bson` crate, such as `$oid`, passes too, and MongoDB refuses it if the content does not fit.
13. **The Cosmos DB emulator counts the form that the SDK sends.** The default form of a record can be larger than its JSON text, for example with many short floats. The emulator then refuses a record below 2 MiB of text, and the adapter returns `Storage`. Microsoft documents the limit for the text.
14. **A map key with a private name of `serde_json` that an older version stored** may not be readable on Cosmos DB, depending on the features of the build, because the row is read through a `serde_json::Value`. In a build with `arbitrary_precision`, an untagged enum with a number variant can read such a map as that number, on every database with JSON text. On MongoDB, the older version stored every number of a `serde_json::Value` as such a map in that build, and an untagged enum with a map variant before the `Value` reads it as a map, as today. A `replace` then refuses it.
15. **A repeated name in an old record** loses an entry in a build with `arbitrary_precision`. A type that reads a map into a list of pairs gets only the last entry with that name, on every database with JSON text. New records cannot have a repeated name.
16. **An integer beyond 64 bits in a tagged, untagged or flattened part** makes such a build read the whole record in another way. A float in any other such part can then no longer be read, so the write is refused. An integer that comes back as a float there is accepted, but a `replace` of what comes back is refused.

## Changes to the documents

The code pull requests make these edits, so that the contract and the code change together. The first rows are sections of `docs/Keyloom-Specification.md`.

| Section | Change |
|---|---|
| KL-01 | The default build also has the markers, `Mapped`, `Database` and the marshalling rules. |
| KL-02 | A service can hold shorter keys. Point to KL-14 for Oracle NoSQL. |
| KL-03 | A repository can also come from a `Database`. Point to KL-15. |
| 1, ownership table | `keyloom` also checks table names and values. Clients and credentials stay with the application. |
| KL-04 | A snapshot from another adapter returns `ForeignSnapshot`. |
| KL-05 | Unchanged. Point to the new marshalling section. |
| KL-06 | Add `Unstorable`, `InvalidTable` and `ForeignSnapshot`. A value that cannot be encoded is `Unstorable` on every backend. |
| KL-10 | `index_attributes` supplies the projection when a repository comes from a `Database`. |
| New KL-14 | Marshalling: the steps, the limits of each service, the accepted changes. |
| New KL-15 | Mapping: the declaration, `Database`, table names, named connections, the choice at program start. |
| 6, "adding a backend" | A new backend adds a marker with its rules and limits, and `impl Connect`. |
| 6, acceptance table | Rows for KL-14 and KL-15. |
| New decision record in `docs/`, next free number | Why the service is a type, why there is no registry, and why a value is refused rather than adjusted. |
| `README.md` | A short section based on the example above, the constructor of `OracleNosql`, and the commands for the new test files. The paragraph that leaves finite numbers and integer ranges to the user points to KL-14. |
| `docs/Local-Development.md` | The commands for the new test files. The sentence that tells the reader to disable binary encoding for the Cosmos DB emulator, because the table of values runs with both forms. |
| `VERIFICATION.md` | What ran, and nothing that did not. |

KL-13 and ADR-0004 belong to Eloquent-style methods. If KL-14 or KL-15 is taken when this code is merged, use the next free number.

## Testing Strategy

| Layer | What it covers | Where |
|---|---|---|
| Values | A table of difficult values, one row per value, through every adapter. The expected outcome is "same", "refused at this path" or an accepted change. Every accepted record is read and then replaced unchanged. Checks Properties 1, 2 and 6. A secret value in a record that cannot be decoded checks Property 8. | `tests/values/`. In memory by default, and on every local database. On Cosmos DB with both encodings and on DynamoDB with both forms |
| Builds | The same table with each adapter alone and with all of them. Checks Property 4. | The Docker workflow, which runs `scripts/test-local.sh` once per adapter and once for all. The jobs per feature in `ci.yml` only run Clippy. |
| Refusals | The scripted servers of `tests/failures/` count requests. A refused value leads to none. Checks Property 3. | `tests/failures/`, which has such a test for every adapter |
| Oracle key length | Keys of 64 and 65 bytes with the default limits, with a higher limit and without one. Reading and deleting a longer key. | `tests/contract.rs`, and `tests/mapping.rs` in memory |
| Old and new records | Records written by the previous version are read by the new one, and the reverse. Random records of many shapes are read by both versions without a database, in both kinds of build. Checks Property 7. | Once, before the merge. The first part runs on every local database. |
| Mapping | Names, prefixes, exact names, the rule of each service, the in-memory store with the rules of the declared service. A snapshot from another adapter. Checks Property 5. | `tests/mapping.rs`, new |
| One entity everywhere | The shared contract through `Database` for one entity on all six databases and in memory, typed and through `DynRepository`. It uses `local_contract`, which also runs eight clients at once. | `tests/contract.rs`, in the contract test of each database, and `tests/mapping.rs` in memory |
| Another database | A service, its limits and its adapter, defined in the test and not in `src/`, pass the shared contract. | `tests/mapping.rs` |
| Missing container | Opening an entity on a Cosmos DB container that does not exist returns `Storage`. | `tests/contract.rs` |
| Index attributes | A record stays in the DynamoDB index after a `replace` through `Database`. | `tests/contract.rs` |
| Rules at compile time | `compile_fail` documentation tests: another service, another client, a pair that does not exist, a missing table, a named connection, a missing feature. Each has a twin that compiles. | `src/mapping.rs` |

A missing feature cannot be shown with `compile_fail` in the build with all features. The default build shows it.

Beside the table, one test encodes and decodes 40,000 floats from a fixed seed, in plain, tagged and flattened fields. It needs no new dependency and fails the same way every time. In the scratch copy it found an error that the table had missed: an `f32` such as `1.5e14` could not be read in a tagged type. One more float belongs in the table, 562949953421312.25. It has two shortest notations, and Rust and `serde_json` choose different ones.

## Alternatives considered

| Alternative | Why not |
|---|---|
| Two fields, `provider` and `service`, as strings or enums | A wrong pair and a typing error are found at run time. An enum is a closed list, so an application cannot add a service. |
| Put the table and the service on `Entity` | Every existing entity breaks, and an entity could no longer be used with a hand-built adapter. |
| Name the adapter in the declaration, such as `Dynamo<Match>` | The crate with the entities then needs the SDK. |
| A table name derived from the type name, as in Eloquent | Renaming a type is a refactoring. It must not move data. |
| A registry of named connections inside Keyloom | See [Use](#use). An application can write one in about 25 lines. |
| `Box<dyn Backend>` everywhere | `Backend` returns futures without boxing them. In a measurement with the in-memory store, the boxed form took 726 ns and 9 allocations per read, the direct one 633 ns and 7. That is little next to a network call, but nobody needs to pay it without a choice at run time. |
| Only the decoding step, without the check | It is about 30 lines and prevents every unreadable record. It misses the values that change silently: `Some(NaN)`, integers on Cosmos DB, some MongoDB maps. |
| Put the check into the encoder, as a wrapper around its serializer and deserializer | It saves one walk through the value. A prototype took 1,085 lines instead of about 700. It gave the same results in all but four of 60,000 random values, and in those four the longer version refused a number that fits. |
| Turn a value into one that fits, or skip it | PHP's `ignore_invalid` and `nullify_invalid` do this. It is data loss that nobody notices. |
| Compare the decoded entity with the original through `==` | It needs `PartialEq` on every entity, and NaN is not equal to itself. Step 5 compares what they write. |
| Remove `arbitrary_precision` | It is the Oracle SDK's choice. A separate process or a fork of the SDK would be needed. |
| A type name in every record | It changes the stored format and refuses records of older versions. |
| Refuse a snapshot from another `Database` of the same adapter | A prototype did it with a number in every snapshot. An application that builds its `Database` twice would then see its own snapshots refused, and `Conflict` already protects the data. |
| `serde_dynamo` for typed attributes | It has had no release for 15 months and does not check numbers, nesting or size. The conversion takes about 30 lines without it. |
