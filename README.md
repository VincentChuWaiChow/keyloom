<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/keyloom-logo-dark.svg">
    <img alt="Keyloom" src="assets/brand/keyloom-logo.svg" width="360">
  </picture>
</h1>

A Rust crate for typed NoSQL entities, conditional writes and explicit index design. Enable only the database adapters your application uses.

[Architecture decision](docs/Keyloom-ADR-0001.md) · [Specification](docs/Keyloom-Specification.md) · [Verification](VERIFICATION.md)

## Local databases with Docker

From the project root, start one backend and run its tests.

```sh
bash scripts/test-local.sh dynamodb
```

Use `cosmos`, `firestore`, `bigtable`, `oracle` or `mongo` for another backend. Omit the argument to run all six, or use `floci` for the [Floci](https://floci.io) emulators of AWS, Azure, Google Cloud and OCI. The helper leaves the stack running. Run `docker compose down` when finished, or `docker compose -f compose.floci.yaml down` for Floci. Use test data only.

[Local development and PowerShell commands](docs/Local-Development.md) · [Compose decision](docs/Keyloom-ADR-0002.md) · [Provider layout](docs/Keyloom-ADR-0003.md) · [Service definitions](compose.yaml)

## Run it

Use stable Rust with Cargo and edition 2024 support. The locked dependencies were tested with Rust 1.100.1 on Linux. Enabling all features also needs a C compiler, CMake, pkg-config and OpenSSL development headers on this platform.

```sh
cargo run --locked --example tournament
cargo test --locked
cargo test --locked --all-features
cargo clippy --locked --all-targets --all-features -- -D warnings
```

To consume it locally, put the extracted directory next to your app and add this dependency. Pick only the features you use.

```toml
[dependencies]
keyloom = { path = "../keyloom", features = ["dynamodb"] }
serde = { version = "1", features = ["derive"] }
```

## Model an entity

```rust
use keyloom::{Entity, Key, Memory, Repository, Result};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Match {
    match_id: String,
    score: u32,
    goals: Vec<String>,
}

impl Match {
    fn new(match_id: &str) -> Self {
        Self { match_id: match_id.into(), score: 0, goals: vec![] }
    }
}

impl Entity for Match {
    fn key(&self) -> Result<Key> {
        Key::new(&self.match_id, "MATCH")
    }
}

async fn update() -> Result<()> {
    let repo = Repository::<Match, _>::new(Memory::default());
    let game = Match::new("M-1042");
    repo.create(&game).await?;
    if let Some(mut row) = repo.get(&game.key()?).await? {
        row.value.score += 1;
        repo.replace(&row).await?;
    }
    Ok(())
}
```

An entity owns its immutable identity. A snapshot carries the original key and opaque concurrency token. Every create requires absence. Replace and delete require a current snapshot. A successful mutation consumes the validity of that token. Read again before another change, or use `save`, which keeps the token current. A rejected condition returns `Error::Conflict`, or `Error::Storage` when an earlier attempt of the same call may have committed. After a conflict, decide whether to reapply the business change to a fresh value. A transport failure can leave the outcome unknown. Reconcile by stable operation ID before replaying a business action.

The sample assumes globally unique match IDs within a collection. Key components are case-sensitive ASCII letters, digits, dash, underscore or dot, 1–128 bytes. Keep display names in the payload. Use a tenant-aware identity and enforce authorization in the service when IDs are tenant-local. Never route an entity using mutable region, round or bracket fields.

### Shorthand in the style of Eloquent

Five methods combine these steps. They work on every backend. Their names come from Laravel's Eloquent.

```rust
async fn play(repo: Repository<Match, Memory>, goal_id: String) -> Result<()> {
    // firstOrNew, then save. The snapshot can be edited and saved again.
    let mut game = repo.first_or_new(Match::new("M-1042")).await?;
    game.value.score = 1;
    repo.save(&mut game).await?;

    // firstOrFail. A missing record is Error::NotFound.
    let game = repo.first_or_fail(&Key::new("M-1042", "MATCH")?).await?;
    println!("{}", game.value.score);

    // firstOrCreate
    let game = repo.first_or_create(Match::new("M-1043")).await?;
    if game.was_recently_created() {
        println!("new match");
    }

    // updateOrCreate. This change recognises its own earlier run, so it is safe to repeat.
    repo.update_or_create(Match::new("M-1042"), |m| {
        if !m.goals.contains(&goal_id) {
            m.goals.push(goal_id.clone());
            m.score += 1;
        }
    })
    .await?;
    Ok(())
}
```

Unlike Eloquent, no write replaces a change that it has not seen. `save` returns `Error::Conflict` if another client wrote first. `first_or_create` and `update_or_create` read again and retry. After eight attempts in total they return `Error::Conflict`.

`update_or_create` can run the change again after a lost race, so the change must only edit the entity it gets. After `Error::Storage` or a timeout around the call, the write may be stored, and calling again can count twice. The method documentation lists the two cases in which Cosmos DB or a service with the MongoDB protocol can apply a change twice within one call. [KL-13](docs/Keyloom-Specification.md) has the exact rules, and the [feature list](.kiro/specs/eloquent-style-methods/requirements.md#eloquent-feature-list) says which other Eloquent features fit.

### Values that a database cannot hold

A write returns `Error::Unstorable` if the database could not give the entity back unchanged. Examples are NaN in JSON text and an integer above 2<sup>53</sup> − 1 on Cosmos DB. Nothing is sent, and the value has to change first. The error names the field where Keyloom knows it, otherwise `the record` or `the key`. It never quotes a value, but it can quote a map key.

```rust
match repo.create(&game).await {
    Err(Error::Unstorable { path, reason }) => eprintln!("cannot store {path}: {reason}"),
    result => result?,
}
```

The in-memory backend applies only the rules for JSON text. To learn in a unit test whether an entity fits every supported database, check it against the strictest limits.

```rust
use keyloom::{Limits, Result};

#[test]
fn fits_every_database() -> Result<()> {
    Limits::PORTABLE.check(&Match::new("M-1042"))
}
```

This does not cover the index attributes of DynamoDB. Typed attributes have limits of their own: import `keyloom::Service` and call `aws::DynamoDbTyped::LIMITS.check`. [KL-14](docs/Keyloom-Specification.md#3-storage-and-failure-semantics) has the rules and the exceptions.

### Map an entity to a table and a provider

An entity can state its table, its cloud provider and the provider's service in one place, like `$table` and `$connection` in Eloquent. This is optional. The declaration needs no Cargo feature, so a crate that holds only entities stays free of cloud SDKs.

```rust
use keyloom::{Mapped, aws};

impl Mapped for Match {
    const TABLE: &'static str = "matches";
    type Service = aws::DynamoDb;
}
```

The other services are `azure::CosmosNoSql`, `gcp::FirestoreNative`, `gcp::CloudBigtable`, `oracle::NosqlDatabase`, `MongoDb` and `Memory`. The application builds the client and says how this environment names its tables.

```rust
use keyloom::{Database, MongoDb, Repository, TableNames, aws, mongo::Mongo};

async fn open(client: aws_sdk_dynamodb::Client, other: mongodb::Database) -> Result<()> {
    let names = || TableNames::affixed("staging_", "");
    let aws = Database::<aws::DynamoDb>::new(client, names());
    let matches: Repository<Match> = aws.repository().await?; // table staging_matches

    // The same entity on another database. The declared service is a default, not a lock.
    let mongo = Database::<MongoDb>::new(other, names());
    let copy: Repository<Match, Mongo> = mongo.repository_here().await?;
    Ok(())
}
```

`mongo.repository::<Match>()` does not compile, because `Match` declares DynamoDB. A client of another service, or a service without its feature, does not compile either. A table name that the service does not accept returns `Error::InvalidTable`.

To choose the database when the program starts, write the counterpart of Laravel's `config/database.php`. `DynRepository` is one type for every service.

```rust
use keyloom::{DynRepository, Memory, Service};

struct Connections {
    aws: Database<aws::DynamoDb>,
    mongo: Database<MongoDb>,
    memory: Database<Memory>,
}
impl Connections {
    /// `choice` comes from the configuration. Without one, the entity decides.
    async fn open<T: Mapped>(&self, choice: Option<&str>) -> Result<DynRepository<T>> {
        match choice.unwrap_or(<T::Service as Service>::ID) {
            aws::DynamoDb::ID => self.aws.repository_dyn().await, // "aws/dynamodb"
            MongoDb::ID => self.mongo.repository_dyn().await,     // "mongodb"
            Memory::ID => self.memory.repository_dyn().await,     // "memory"
            other => panic!("{other} is not configured"),
        }
    }
}
```

For a second connection to one service, such as another AWS account, declare a type of your own. With `repository`, an entity with `type Service = Reporting` opens only on a `Database<Reporting>`.

```rust
use keyloom::NamedConnection;

enum Reporting {}
impl NamedConnection for Reporting {
    const ID: &'static str = "aws/reporting";
    type Service = aws::DynamoDb;
}
```

On DynamoDB, `aws::DynamoDb` stores the entity as one string with JSON. Declare `aws::DynamoDbTyped` to store each field as a typed attribute, as PHP's `Marshaler` does, so that the AWS console and other programs can read it. Both read both forms, and a `replace` converts the record if it fits. First update every program that uses the table, because an older version of Keyloom cannot read typed attributes. They hold fewer values than JSON text: 31 levels, integers of 64 bits, and floats below 1e126.

In a unit test, `Database::<Memory>::new(Default::default(), names)` applies the table rule and the limits of the service that the entity declares. [KL-15](docs/Keyloom-Specification.md#3-storage-and-failure-semantics) has the rules for table names and the limits of the mapping.

## Select a backend

Adapters are grouped by cloud provider, then by database. Enable the feature for one database, or a provider feature (`aws`, `azure`, `gcp`, `oracle`) for all of its databases. A provider feature grows when an adapter is added, so prefer the database feature in an application.

Supply long-lived clients configured by the host for credentials, transport, timeouts and SDK retries. Use dedicated tables or collections. Full replacements discard fields outside this mapper's schema.

| Module | Feature and constructor | Required shape | Conditional writes | Verification |
|---|---|---|---|---|
| `aws::dynamodb` | `dynamodb` · `Dynamo::new(client, table)` | String partition key `pk`, string sort key `id`, `payload` as a JSON string or a map, string `rev`, optional projected string attributes | Attribute absence or UUID revision match | DynamoDB Local 3.3.2 |
| `azure::cosmos` | `cosmos` · `Cosmos(container_client)` | Azure Cosmos DB for NoSQL, partition path `/pk`, string `id`, nested `payload` | Create, then ETag If-Match | Linux vNext emulator |
| `gcp::firestore` | `firestore` · `Firestore::new(client, database, collection)` | Firestore in Native mode, JSON string `payload`, string `rev`, document name built from both key parts | Create if absent, then `update_time` match | Google's emulator and Floci |
| `gcp::bigtable` | `bigtable` · `Bigtable::new(client, table, family, app_profile)` | Row key `pk#id`, one column family with the cells `payload` and `rev` | `CheckAndMutateRow` on the family, then on the newest `rev` | Google's emulator |
| `oracle::nosql` | `oracle-nosql` · `OracleNosql::new(handle, table)` | Oracle NoSQL, string `pk`, `id`, `payload` | if_absent, then if_version | Oracle NoSQL CE through HTTP Proxy |
| `mongo` | `mongo` · `Mongo(collection)` | MongoDB Collection<Document>, `_id = pk#id`, nested BSON payload, string `rev` | Insert, then exact _id and revision filter | MongoDB 7.0.16 locally. TencentDB unverified |

`mongo` sits outside the providers because it speaks a protocol that several of them host. MongoDB Atlas, Amazon DocumentDB, Azure DocumentDB, TencentDB for MongoDB and Firestore Enterprise all accept MongoDB clients. None has been tested here, so no provider module claims them.

The in-memory adapter uses a mutex and JSON and has no persistence. For Oracle NoSQL use a table such as

```sql
CREATE TABLE Matches (pk STRING, id STRING, payload STRING, PRIMARY KEY (SHARD(pk), id))
```

Oracle documents a limit of 64 bytes for a primary key in its cloud service, so `OracleNosql` refuses to write a longer one. Two UUIDs already take 72 bytes. A server of your own has no such limit. If Oracle raised the limit of your cloud service, pass `Limits::TEXT.with_max_key_bytes(n)` instead.

```rust
use keyloom::{Limits, oracle::nosql::OracleNosql};

let cloud = OracleNosql::new(handle, "Matches");
let own_server = OracleNosql::new(own_handle, "Matches").with_limits(Limits::TEXT);
```

`OracleConnection`, the connection for a `Database`, has the same method.

[examples/verify_managed.rs](examples/verify_managed.rs) builds the clients for both Google databases. Use the same `gcloud-sdk` (0.34) or `bigtable_rs` (0.5) version as Keyloom, because the constructors take their types.

For Firestore, build the client with the `gcloud-sdk` crate. Pass the full database name, `projects/{project}/databases/{database}`, both to `GoogleApi::from_function` as the resource prefix and to `Firestore::new`. Set a timeout with `with_request_timeouts`, because the client has none by default. Exempt the collection from automatic indexing, because an index on `payload` only adds cost. The key is readable in the document name, so keep personal data out of it. Standard edition limits a document to 1 MiB.

For Bigtable, build the client with the `bigtable_rs` crate and set a timeout, because it has none by default either. That timeout ends when the answer starts, so also wrap calls in `tokio::time::timeout`. Pass the short table ID, not the full resource name. Create the table first and give each entity type its own column family. Check at startup that the family exists, because reading an unknown family can look like a missing record. The key is readable in the row key, so keep personal data out of it. Conditional writes need an app profile with single-cluster routing and single-row transactions, and every client of the table must use the same cluster. Never put an age-based garbage collection rule on the family, because it deletes live records. Rows are stored in key order, so sequential partition keys load one node.

```sh
gcloud bigtable instances tables create matches --instance=INSTANCE --column-families=match:maxversions=1
gcloud bigtable app-profiles create keyloom --instance=INSTANCE --route-to=CLUSTER --transactional-writes
```

Use a single authoritative write region for this contract. DynamoDB point reads request strong consistency. Oracle requests absolute consistency. Cosmos and MongoDB inherit the client and deployment configuration. Validate the Cosmos container separately at startup because a missing resource can also return 404. Use acknowledged MongoDB writes and a primary read preference. For a sharded collection use _id as the shard key and verify uniqueness and routing. Confirm the target TencentDB version, topology, supported driver options, TLS and retry behavior before adopting it.

Keyloom checks finite numbers, integer ranges, nesting and most size limits before each write. [KL-14](docs/Keyloom-Specification.md#3-storage-and-failure-semantics) lists the limits of each database and the few values that read back changed. Test real records for schema evolution. This library has no automatic schema migration, global transaction, tenant policy, failover or universal query engine.

## Model the tournament lookup

The runnable example lives in `examples/tournament/`. The test in `tests/contract.rs` creates the tables, writes the records and reads every page. It uses one KEYS_ONLY GSI named `ByTournament`. Select one of these schemas. All key attributes are strings.

| Layout | GSI partition attributes in order | GSI sort attributes in order |
|---|---|---|
| Native, one shard | tournamentId, region | round, bracket, pk |
| Native, multiple shards | tournamentId, region, bucket | round, bracket, pk |
| Synthetic | gsi1pk | gsi1sk |

The native layout uses the base pk as a match ID tie-breaker. Use it for a new DynamoDB table where the tooling supports it. Supply equality for every partition component and use sort components from left to right. The synthetic layout gives your application a specific string representation. Equal synthetic sort keys are allowed on a GSI and ties have no guaranteed order. Add an immutable tie-breaker and adapt the query to a prefix if ordered results are required. Alphabetical round names do not represent the competition schedule.

```text
pk       M-1042
id       MATCH
gsi1pk   TOURNAMENT#WINTER2024#REGION#NA-EAST
gsi1sk   ROUND#SEMIFINALS#BRACKET#UPPER
```

For eight shards the same match uses `TOURNAMENT#WINTER2024#REGION#NA-EAST#SHARD#05`. The native equivalent adds a separate bucket field containing `05`. The encoding is the first four SHA-256 bytes of the immutable ID interpreted as an unsigned big-endian integer modulo the shard count. Use the same configuration for readers and writers.

In the tournament example, configure the adapter with your AWS SDK client and share one index definition for both directions.

```rust
use keyloom::{Repository, aws::dynamodb::Dynamo, keys::Shards};
use model::{Match, Index, Layout};
let index = Index { layout: Layout::Native, shards: Shards::new(1)? };
let db = Dynamo::new(client, "Matches").with_projection(move |m| index.project(m));
let repo = Repository::<Match, _>::new(db);
let requests = index.requests(repo.backend(), &game.group)?;
```

A mapped entity can declare its projection once in `Mapped::index_attributes`. Every repository from a `Database` then writes it, as `examples/tournament/model.rs` does for the synthetic layout. The other services ignore it.

The projection copies the fields needed by the GSI into top-level attributes in the same conditional write. If existing items only have a JSON payload, adding a native GSI still requires materializing those fields. The GSI is eventually consistent. Use base keys from results to fetch current state when required. A fresh base read cannot recover a match missing from a lagging index.

## Diagnose skew before changing the schema

| Observation | Change to evaluate |
|---|---|
| Many distinct match IDs under one tournament and region | Start at one shard. If the GSI is hot, test calculated buckets by match ID. |
| Repeated reads of one popular score | Cache or coalesce reads within the freshness budget. |
| Repeated mutations of one score | Serialize authoritative updates, or store independent events if asynchronous aggregation is acceptable. |
| Throttling across most keys | Check aggregate capacity, quotas, retry pressure and projected item sizes before increasing fan-out. |

A KEYS_ONLY index excludes score. A score-only change with stable keys does not require rewriting projected score data. Model the GSI load using actual insertions, removals and changes to indexed keys or projections. Measure base and GSI throttling separately because an overloaded GSI can slow base writes.

1. Replay representative peak traffic including bursts and uneven event sizes. Record per-key write units, hot IDs, conflicts, p95/p99 latency and cost per completed operation.
2. Compare 1, 2, 4 and 8 shards using the same trace. Choose the smallest count meeting the agreed latency, error and cost budgets. The sample caps fan-out at 64 as an application guardrail. Logical buckets may share physical partitions.
3. Each group lookup now needs one query stream per bucket, including empty buckets. Use bounded concurrency and deadlines. Track each continuation key. For globally ordered pages, merge streams with a stable tie-breaker and preserve unread rows. The test drains each stream sequentially. Never return partial data as a complete bracket after a failed shard.
4. Treat a change of shard count, key encoding or layout as a migration. Add a versioned index and new attributes, dual-write both, conditionally backfill, compare results after propagation, then switch reads. Keep the old path available through the rollback window.

### What the routing test measured

With 100,000 distinct IDs in one tournament-region, eight logical shards received 12,370–12,639 IDs each. All 100,000 attempts for M-1042 mapped to shard 05. These are deterministic routing counts. They measure no cloud throughput, latency or cost.

For the single hot match case, `ScoreEvent` uses globally unique event IDs as base partitions. Its separate match index buckets by event ID. Use create-only writes, reuse the same event ID on retries and compare payloads after duplicates. The test covers 512 distinct events and rejects repeat creates. A production event stream still needs replay-safe aggregation, reconciliation, ordering rules for noncommutative changes and a freshness objective. Updating the same total synchronously on every event would reintroduce the bottleneck.

## Reproduce the integration checks

The [Docker setup](docs/Local-Development.md) starts the required services. For a manual run, follow the instructions below.

Start the six disposable local services listed in [the verification record](VERIFICATION.md). The tests use local endpoints, fake AWS credentials, unique temporary tables and collections, and cleanup on success. They require no cloud account.

```sh
cargo test --locked --all-features --test contract --test values -- --ignored
```

`tests/values/` writes a table of difficult values to each database. Every value must read back unchanged, be refused, or change as KL-14 says. `cargo test --locked --test values` runs it in memory, without Docker.

The test suite exercises duplicate creates, concurrent writers, stale deletes, immutable keys, delete and recreate, invalid components, projection collisions, shard coverage and GSI pagination. It tests both layouts at 1 and 8 shards and moves one match to a different bracket. The same generic contract can be called with a new repository for another backend. Use an isolated test dataset and read-your-writes settings.

Before production, run that contract on every actual target, including failover, timeouts after commit, stale reads, permission errors and throttling. Validate backup restoration and schema rollback. Instrument SDK errors and consumed capacity without logging raw entities, credentials or sensitive keys. Test each deployment against an explicit workload and service-level objective.

## References

- AWS [multi-attribute GSI keys](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/GSI.DesignPattern.MultiAttributeKeys.html), [GSI write sharding](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/bp-indexes-gsi-sharding.html), [back pressure](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/gsi-throttling.html) and [DynamoDB Local](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/DynamoDBLocal.DownloadingAndRunning.html).
- Microsoft [optimistic concurrency](https://learn.microsoft.com/en-us/azure/cosmos-db/database-transactions-optimistic-concurrency) and [Rust SDK](https://github.com/Azure/azure-sdk-for-rust).
- Google [Firestore preconditions](https://docs.cloud.google.com/firestore/docs/reference/rpc/google.firestore.v1#google.firestore.v1.Precondition), [Firestore limits](https://docs.cloud.google.com/firestore/quotas), [Bigtable conditional writes](https://docs.cloud.google.com/bigtable/docs/writes#conditional) and [Bigtable app profiles](https://docs.cloud.google.com/bigtable/docs/app-profiles).
- Oracle [Rust SDK](https://github.com/oracle/nosql-rust-sdk) and [conditional PutRequest](https://docs.rs/oracle-nosql-rust-sdk/0.1.5/oracle_nosql_rust_sdk/struct.PutRequest.html).
- MongoDB [single-document atomicity](https://www.mongodb.com/docs/manual/core/write-operations-atomicity/) and [Rust driver](https://github.com/mongodb/mongo-rust-driver). Tencent Cloud [TencentDB for MongoDB](https://www.tencentcloud.com/products/mongodb).
