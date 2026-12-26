# Requirements Document

## Introduction

Today an entity knows only its key. The application chooses the adapter, the table name and the connection by hand wherever it builds a repository. Nothing checks that the chosen database can hold the values it is given.

This spec adds two things.

1. **Entity mapping.** An entity declares its table and its default cloud provider and service, as an Eloquent model declares `$table` and `$connection`. A repository is built from that declaration. The declaration is a default, so the same entity still runs on any other database.
2. **Marshalling rules.** Marshalling turns a Rust value into what a database stores, and back. The AWS SDK for PHP does this for DynamoDB with its `Marshaler`. Keyloom gets one rule for every database: a write is stored so that it reads back as the same value, or it is refused before anything is sent. The design lists [a few small exceptions](design.md#accepted-changes).

The second part fixes defects that exist today. On 25 December 2026, 148 difficult values were written through the current adapters to local versions of all six databases. No managed service was used. The first five rows show the worst results. The last row comes from Oracle's documentation and was not tested, because the local server has no such limit.

| Finding | Effect today |
|---|---|
| A NaN or infinite float, on every database except MongoDB | `create` succeeds. After that the record cannot be read, replaced or deleted through a repository. |
| Values nested 128 levels or deeper, counting the entity itself, on the databases that store JSON text | The same. |
| A map key such as `$numberLong`, on MongoDB | The map is stored as another type. Some of these records can never be read, others read back changed. |
| `Some(NaN)`, on every database except MongoDB | It reads back as `None`. Nothing reports the loss. |
| The feature `oracle-nosql` in a build | Reads of some floats fail on the other databases too, because the Oracle SDK changes how `serde_json` works in the whole program. |
| A key of 65 bytes or more, on Oracle NoSQL Cloud | Keyloom allows 256 bytes. Oracle documents 64 for its cloud service. Local tests pass because the Community Edition has no such limit. |

### What changes for existing users

- **Some writes that work today are refused.** Examples are integers beyond 2<sup>53</sup> − 1 on Cosmos DB, values nested 97 levels or deeper, and keys longer than 64 bytes on Oracle NoSQL unless the application sets another limit. The [design](design.md#newly-refused-values) lists all of them.
- **A stored record that can be read today can still be read and deleted**, apart from [known limits 14 and 15](design.md#known-limits). If it holds a refused value, it cannot be replaced until that value is changed. A record that is already stuck stays stuck. It has to be repaired with the database's own SDK.
- **Some code does not compile any more.** The design lists the [source-level breaks](design.md#source-level-breaks).
- **A write costs more CPU time.** A record of 6.5 KB took about 90 µs to prepare instead of 9 µs.

Entities, stored records and hand-built adapters otherwise stay as they are. The mapping is optional.

### What Vince decided

1. DynamoDB keeps JSON text by default, and a table can opt in to typed attributes, as PHP writes them ([Requirement 13](#requirement-13-typed-attributes-on-dynamodb)). Decided on 26 December 2026.
2. The newly refused values and the default of 64 bytes for an Oracle key are part of the spec, which Vince merged on 26 December 2026.

### Relation to other work

- [Eloquent-style methods](../eloquent-style-methods/requirements.md) owns the methods of `Repository` and `Snapshot`, and the version token that a write returns. This spec owns the declaration, how a repository is built, and marshalling. It uses the token as that spec defines it.
- That spec leaves the table name, the connection, the key name and type, casts, accessors, mutators, date formats, and encrypted, enum and vector values to this one. The [table at the end](#eloquent-model-properties) covers each of them.
- The ids `.` and `..` address another resource on Cosmos DB. The pull request that follows [PR 6](https://github.com/VincentChuWaiChow/keyloom/pull/6) fixes that. It is not part of this spec.

## Glossary

- **Repository**, **Key**, **Snapshot** and **Version token** have the meaning given in the [glossary of Eloquent-style methods](../eloquent-style-methods/requirements.md#glossary).
- **Entity**: an application type that implements `keyloom::Entity` and returns its own `Key`.
- **Payload**: the stored field that holds the whole entity.
- **Index attribute**: a text value that DynamoDB stores beside the payload, so that an index can use it.
- **Mapped entity**: an entity that also declares a table and a default service, through the trait `Mapped`.
- **Declared table**: the logical table name in the declaration. "Table" also stands for a container in Cosmos DB and a collection in Firestore and MongoDB.
- **Physical table**: the name that one environment uses for a declared table.
- **Service**: one database product of one provider, such as DynamoDB of AWS. MongoDB is a protocol that several providers offer, so it has no provider.
- **Declared service**: the service that a mapped entity names as its default.
- **Database**: one connection to one service, together with the table names of one environment.
- **Named connection**: a connection that the host gives a name and a type of its own, such as a second AWS account.
- **Adapter**: the code that runs repository operations on one service. It implements `Backend`.
- **Marshaler**: the steps of an adapter that check, encode and decode an entity. In code, the trait `Marshaler` offers them for JSON text and BSON. The adapters for Cosmos DB and for typed attributes on DynamoDB run the same steps themselves.
- **Limits**: the values, record sizes and key lengths that one service can hold.
- **Tagged enum**: a Rust enum that is stored with a field naming its variant, such as `"type": "card"`. An **untagged enum** is stored without that field, and a read tries one variant after the other.
- **Flattened field**: a struct or map whose entries are stored directly in the object around it, through `#[serde(flatten)]`.
- **`arbitrary_precision`**: a setting of the library `serde_json` that keeps the digits of a number as text. The Oracle SDK turns it on for the whole program.
- **Local refusal**: an error that is returned before the write is sent. It is never `Conflict` or `Storage`.
- **Host**: the application that uses Keyloom. It owns credentials, clients and configuration.

## Requirements

### Requirement 1: Declare the table and the default service

**User Story:** As a developer who knows Eloquent, I want an entity to state its table, provider and service in one place, so that I do not repeat them wherever I build a repository.

#### Acceptance Criteria

1. THE Mapped entity SHALL declare exactly one table name and exactly one service.
2. THE declaration SHALL name the provider and the service as one value, so that a pair that does not exist, such as AWS with Firestore, does not compile.
3. IF a declaration names a service but no table, THEN it SHALL NOT compile.
4. THE Mapped entity SHALL compile without the SDK and without the Cargo feature of its declared service, so that a crate of entities stays free of cloud SDKs.
5. THE declaration SHALL have no place for credentials, clients, endpoints or account names.
6. THE Keyloom crate SHALL NOT derive a table name from the name of the Rust type, because renaming the type would then point it at an empty table.
7. WHERE an entity has no declaration, it SHALL keep working with `Repository::new`.
8. THE Service SHALL offer a stable text name, such as `aws/dynamodb`, for configuration and messages. The part before the slash is the provider. `mongodb` and `memory` have no provider, so they have no slash.

### Requirement 2: Build a repository from the declaration

**User Story:** As a developer, I want to hand over one client and get a repository for my entity, so that a new entity needs no new wiring.

#### Acceptance Criteria

1. WHEN the host opens a mapped entity on a database of its declared service, THE Database SHALL return a repository on the physical table.
2. IF the host opens a mapped entity through that method on a database of another service, THEN the call SHALL NOT compile.
3. IF the Cargo feature of a service is not enabled, THEN opening an entity on it SHALL NOT compile, and the message SHALL name the service and say that a feature is missing.
4. IF the host gives a database the client of another service, THEN the call SHALL NOT compile.
5. WHEN a database opens an entity on Cosmos DB, THE Database SHALL look up the container and SHALL return the error if it does not exist. THE documentation SHALL state that the other services report a missing table only when it is used.
6. THE Database SHALL accept only clients that the host has built. It SHALL NOT read credentials, files or environment variables.

### Requirement 3: Run the same entity on another database

**User Story:** As a developer, I want the declared service to be a default and not a lock, so that I can move an entity, or choose the database when the program starts.

#### Acceptance Criteria

1. THE Database SHALL offer a separate, named method that opens a mapped entity on this database whatever service it declares.
2. WHEN an entity runs on another service, THE entity and its declaration SHALL need no change.
3. WHERE the host chooses the database when the program starts, THE Database SHALL return a repository of one type that is the same for every service.
4. IF a snapshot from one adapter reaches a repository on another adapter through that type, THEN the repository SHALL return a local refusal.
5. THE Host SHALL be able to declare a named connection of its own, such as a second AWS account or TencentDB over the MongoDB protocol, without a change to Keyloom.
6. IF an entity declares a named connection, THEN opening it on a database of the built-in service through the method of Requirement 2.1 SHALL NOT compile.

### Requirement 4: Name tables per environment

**User Story:** As an operator, I want staging and production to use different table names, so that one environment never writes to the other.

#### Acceptance Criteria

1. THE Database SHALL turn a declared table into a physical table with a prefix, a suffix, or an exact name for that table.
2. THE Host SHALL state the naming when it builds a database. There SHALL be no silent default.
3. WHEN two entities share a declared table, THE exact name SHALL apply to both.
4. IF a physical table name breaks the naming rule of the service, THEN THE Database SHALL return a local refusal that contains the name, the service and the rule.
5. THE naming rule of each service SHALL follow the documentation of its provider, with a link in the source. It SHALL also refuse a name that the server always refuses, or that the SDK would send as another name.

### Requirement 5: Find production mistakes in local tests

**User Story:** As a developer, I want the in-memory database to refuse what production would refuse, so that a unit test finds the problem.

#### Acceptance Criteria

1. WHEN a mapped entity is opened on an in-memory database, THE adapter SHALL apply the table rule of the declared service, and to the key and the payload both the limits of that service and those of JSON text, which the in-memory database stores.
2. WHEN two repositories open the same physical table on one in-memory database, they SHALL see the same records.
3. THE Keyloom crate SHALL offer a check that tells, without a connection, whether an entity fits every supported service. It SHALL cover the values, the encoded size, the decoding step, the comparison and the key length. It does not cover index attributes or typed attributes on DynamoDB.

### Requirement 6: Store a value exactly or refuse it

**User Story:** As a developer, I want a write to fail loudly when the database cannot hold my value, so that no data changes silently.

#### Acceptance Criteria

1. WHEN an adapter accepts a write, THE Marshaler SHALL store the value so that a read returns the same value, except for the changes listed in the [design](design.md#accepted-changes).
2. IF a value contains a NaN or infinite float and the stored form cannot hold it, THEN THE Marshaler SHALL return a local refusal.
3. IF an integer is outside the range that the provider documents, THEN THE Marshaler SHALL return a local refusal.
4. IF a map key cannot be stored, would be read back as another type, or occurs twice in one object, THEN THE Marshaler SHALL return a local refusal.
5. IF a value is nested deeper than 96 levels, with the entity itself as level 1, THEN THE Marshaler SHALL return a local refusal. Keyloom uses this one number for every service, so that an entity can move. The exception is typed attributes on DynamoDB, which hold 31 levels.
6. IF the encoded record is larger than the service can ever hold, THEN THE Marshaler SHALL return a local refusal. Where the limit depends on an edition or a quota, the service decides.
7. THE local refusal SHALL contain the reason and the path of the field, such as `group.scores[3]`. If it concerns the whole record or its key, it SHALL say so instead of giving a path.
8. THE local refusal SHALL NOT contain a value, because errors are often logged. The text of a Serde error SHALL be left out where it can quote a value. A path can contain a map key, and the documentation SHALL say so.
9. THE Marshaler SHALL NOT itself drop, round or replace a value to make it fit.

### Requirement 7: Never store a record that cannot be read

**User Story:** As a developer, I want every stored record to be readable, so that no record is stuck where I can neither replace nor delete it.

#### Acceptance Criteria

1. WHEN a Marshaler has encoded a record, it SHALL decode the result before the write is sent.
2. IF that decoding fails, THEN THE Marshaler SHALL return a local refusal.
3. IF the decoded entity has another key than the original, THEN THE Marshaler SHALL return a local refusal.
4. IF the decoded entity could not be written again, or would write something else, THEN THE Marshaler SHALL return a local refusal. The [design](design.md#marshalling) lists the differences that do not count.

### Requirement 8: Give the same result in every build

**User Story:** As a developer, I want adapters to be independent, so that enabling one never changes how another stores or reads data.

#### Acceptance Criteria

1. THE Marshaler of a service SHALL store and read the same values whichever other Keyloom features are enabled, except where the [design](design.md#accepted-changes) names a kind of build.
2. WHILE any crate in the build enables `serde_json/arbitrary_precision`, THE Marshaler SHALL read floats in tagged, untagged and flattened types as floats.
3. THE test suite SHALL run the round-trip tests with each adapter alone and with all adapters together.

### Requirement 9: Refuse a key that Oracle NoSQL Cloud cannot hold

**User Story:** As a developer, I want a local test to find a key that is too long for the cloud service, so that I do not find out in production.

#### Acceptance Criteria

1. IF the two key parts together are longer than the key limit of an Oracle connection, THEN THE Adapter SHALL return a local refusal for `create` and `replace`. A read and a `delete` SHALL still work.
2. THE key limit SHALL be 64 bytes unless the host states another one, because Oracle documents 64 for its cloud service and can raise it on request.
3. THE Host SHALL be able to remove the limit for a server that it runs itself.
4. WHEN an entity that declares Oracle NoSQL is opened on an in-memory database, THE adapter SHALL apply the limit of 64 bytes.

### Requirement 10: Keep index attributes with the entity

**User Story:** As a developer with a DynamoDB index, I want the entity to declare its index attributes, so that every repository opened through a `Database` writes them.

#### Acceptance Criteria

1. THE Mapped entity SHALL be able to declare the attributes that DynamoDB stores beside the payload.
2. WHEN a database opens such an entity on DynamoDB, THE Adapter SHALL write these attributes on every create and every replace.
3. WHERE a service does not support them, THE Adapter SHALL ignore them, and the documentation SHALL say so.

### Requirement 11: Keep existing code and data working

**User Story:** As a current user of Keyloom, I want to upgrade without a migration, so that adopting the mapping is my choice.

#### Acceptance Criteria

1. THE stored form of every value that reads back unchanged today, and that is still accepted, SHALL stay the same on every service, except for the case named in the [design](design.md#data-models).
2. THE existing implementations of `Entity` SHALL compile unchanged.
3. THE pull requests SHALL name every source-level break in their descriptions.
4. IF a value that is accepted today is refused in the future, THEN the [design](design.md#newly-refused-values) SHALL list it with the reason.
5. IF a stored record holds a value that is newly refused, THEN a read and a `delete` SHALL work as before, and `replace` SHALL return a local refusal, except where the [design](design.md#accepted-changes) names another result.
6. WHEN the code is merged, `docs/Keyloom-Specification.md` SHALL describe it in the same pull request, and a decision record SHALL state the reasons.

### Requirement 12: Add a database without changing Keyloom

**User Story:** As a developer, I want to plug in an adapter for another database, so that my entities work there without a change to Keyloom.

#### Acceptance Criteria

1. THE Host SHALL be able to define a service, its table rule, its limits and its adapter in a crate of its own.
2. WHEN a service is defined outside Keyloom, THE Database SHALL open mapped entities on it through the same methods as on a built-in service.
3. WHEN an adapter is added to Keyloom or removed from it, THE source of the other adapters SHALL stay the same.

### Requirement 13: Typed attributes on DynamoDB

**Vince chose this on 26 December 2026. No other requirement depends on it.**

**User Story:** As a DynamoDB user, I want the option to store fields as typed attributes, as PHP's `Marshaler` does, so that the AWS console and other tools can read them.

#### Acceptance Criteria

1. WHERE an entity opts in to typed attributes, THE Marshaler SHALL store the entity as one map attribute named `payload`.
2. THE DynamoDB adapter SHALL read both forms, whichever form it writes.
3. WHERE an entity does not opt in, THE Marshaler SHALL keep writing the JSON string.
4. IF a value fits JSON text but not a typed attribute, THEN THE Marshaler SHALL return a local refusal.
5. THE Keyloom crate SHALL release the reader for both forms before the first version that can write the new form, so that old and new programs can share a table.
6. THE Marshaler SHALL store bytes and sets as lists in the first version, and the documentation SHALL say so.

## Eloquent model properties

Based on the Laravel 13 documentation, read on 25 December 2026. That version documents some of these properties as PHP attributes, such as `#[Table]` and `#[Connection]`. "Serde" means that the entity's own `Serialize` and `Deserialize` already do it, and Keyloom adds nothing.

| Eloquent | In Keyloom |
|---|---|
| `$table`, `#[Table]` | `TABLE` in the declaration, Requirement 1 |
| `$connection`, `#[Connection]`, `config/database.php` | The declared service and `Database`, Requirements 1 to 3 |
| Table prefix | `TableNames`, Requirement 4 |
| `$primaryKey`, `$keyType`, `$incrementing` | `Entity::key`, as today. The key always has two text parts, a partition and an id. Where they are stored is fixed: as `pk` and `id` on DynamoDB, Cosmos DB and Oracle NoSQL, and joined into one key on Firestore, Bigtable and MongoDB. Keyloom generates no keys. |
| `$casts`, accessors, mutators | Serde attributes such as `with`, `default`, `rename` and `skip`, and Rust methods |
| Enum casts | Serde |
| Date formats | Serde. Use a type that writes RFC 3339 text in UTC. It has the same form on every database. |
| Encrypted and hashed casts | Serde, with a field type or a `with` module of the application that writes text. Keyloom does not handle keys. |
| Binary casts | Serde. JSON text stores bytes as a list of numbers unless the application encodes them, for example as Base64. |
| Vector casts | Serde stores a `Vec<f32>` as a list of numbers. A vector index needs the database's own SDK. |
| `$attributes`, default values | `Default` and `#[serde(default)]` |
| `$fillable`, `$guarded`, `$hidden` | Not needed. The Rust type decides which fields exist, and output for a client is another type. |
| `$timestamps`, soft deletes | Listed under "Fits later" in the spec for Eloquent-style methods |

## Out of Scope

- Mapping an existing table with its own columns or key names. Keyloom reads only its own record format.
- Creating tables, containers or indexes.
- Moving data. Changing the declared service or a table name points the program at another place and leaves the old records behind.
- Storing a type name in the record so that entities can share a table without care. Entities that share a table must keep their keys apart, for example with a constant id such as `MATCH`.
- A registry of connections inside Keyloom. The design shows how an application writes one.
- A derive macro. ADR-0001 defers macros until the contract is stable.
- Queries.
