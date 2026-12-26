# Keyloom · Implementation specification

**Version 0.1.0 · 18 December 2026 · Rust edition 2024 · Experimental**

This document defines the repository contract, the reference DynamoDB access path and the checks required to qualify an adapter. ADR-0001 explains the architecture. The verification record reports which checks ran for this build.

## 1. Scope and ownership

Applications use one typed interface to create, retrieve, replace and delete a single entity. KL-13 combines these operations. An adapter executes the operation against one configured database. A successful call applies to that database alone.

| Layer | Responsibility |
|---|---|
| Application | Authorization, tenant isolation, immutable identity, query design, retries other than those of KL-13, deadlines and reconciliation |
| `keyloom` | Key validation, snapshot identity checks, typed repository, the bounded retry after a conflict in KL-13, deterministic key helpers |
| Backend | Encoding, atomic conditional mutations, read options and error translation |
| Deployment | Credentials, network access, tables, indexes, capacity, backups and migrations |

An installation must use one authoritative writer region for the tested contract. Concurrent clients within that region are supported. The host must configure acknowledged writes and read-your-writes behavior when running the contract tests.

The crate has no query language, cross-cloud transaction, automatic index provisioning, background migration, live repartitioning or failover controller. Derive macros, a `Keyloom::builder()` facade and separately published provider crates are future design options. Version 0.1.0 uses an explicit trait implementation and a single crate.

## 2. Public Rust contract

**KL-01 · Packaging.** Both the Cargo package and Rust import are `keyloom`. The default feature set includes the memory backend and key helpers with no cloud SDK. Adapters live in `keyloom::<provider>::<database>` and are enabled one at a time with `dynamodb`, `cosmos`, `firestore`, `bigtable`, `oracle-nosql` or `mongo`. The features `aws`, `azure`, `gcp` and `oracle` enable every adapter of that provider. `mongo` is a protocol, not a provider, and stays at the crate root. The `cosmos-emulator` and `bigtable-emulator` features add test support. The `managed` feature builds all adapters for the opt-in verification example. Publishing is disabled.

**KL-02 · Identity.** An entity implements `Serialize + DeserializeOwned + Send + Sync` and returns `Result<Key>` from `key(&self)`. The key is the ordered pair `(partition, id)`. Each component must contain 1–128 bytes from `A-Z a-z 0-9 . _ -`. Values are case-sensitive. Empty values, spaces, delimiter characters and non-ASCII bytes fail with `InvalidKey`. Display names belong in the payload. Tenant-local identifiers must include an unambiguous scope or use separately authorized storage.

**KL-03 · Repository.** Construct `Repository::<T, _>::new(backend)`. All operations are asynchronous. A snapshot exposes its value for editing and keeps the source key and version private. KL-13 defines the methods that combine these four.

| Method | Input and precondition | Success | Rejection |
|---|---|---|---|
| `create(&value)` | Valid key, record absent | `Ok(())` | Duplicate insert returns `Conflict` |
| `get(&key)` | Valid key | `Ok(None)` when absent, otherwise `Ok(Some(snapshot))` | A valid but different decoded key returns `KeyMismatch` |
| `replace(&snapshot)` | Same key, record exists and version matches | Full replacement with a new version | Changed identity fails locally. Stale or missing record returns `Conflict` |
| `delete(&snapshot)` | Same key, record exists and version matches | Removes exactly that version | Changed identity fails locally. Stale or missing record returns `Conflict` |

When an SDK resends a request, the rejection can be `Storage` instead of `Conflict`. KL-06 explains when. Passing an unsaved snapshot of KL-13 to `replace` or `delete` returns `Conflict` without a request.

**KL-04 · Concurrency.** `Backend<T>` provides `read`, `write` and `remove`. A write with no expected version means insert only. A write with an expected version means compare and replace. Removal always requires a version. A successful write returns the version of the record it stored. The adapter must take it from the write itself, not from a read. An adapter must check and mutate in a single atomic operation. It must never implement this contract with an existence check followed by an unconditional write.

After a successful `create` or `replace`, reload before mutating again. `save` keeps the version in the snapshot current. A deleted and recreated record must reject the old snapshot even if its payload is identical. One snapshot must stay with its originating collection and account. The type system does not bind it to a particular client instance.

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

**KL-05 · Adapter mapping.** Preserve both key components and the entity payload. Applications own schema evolution. An old reader performing a full replacement can drop newer fields. Use dedicated collections and test compatibility before deploying mixed versions.

| Backend | Physical representation | Version guard | Read behavior |
|---|---|---|---|
| Memory | Key pair, JSON string | Fresh UUID under one mutex | Process-local |
| DynamoDB | String `pk` and `id`, JSON string `payload`, optional index attributes | Absence check on create, UUID `rev` equality on replace and delete | Strong point read, eventual GSI |
| Azure Cosmos DB for NoSQL | `/pk` partition path, string `id`, nested `payload`. The ids `.` and `..` are stored as `~.` and `~..`. A record that an earlier version stored under the plain id reads as absent | Create item, then ETag with If-Match | Client and account policy |
| Firestore in Native mode | One document per record, named by a hash prefix and both key parts, with JSON string `payload` and UUID `rev` | Precondition `exists = false` on create, then `update_time` equality. The new `rev` makes every write change `update_time` | Strong |
| Bigtable | Row key `partition#id`, cells `payload` (JSON) and `rev` (UUID) in one column family | `CheckAndMutateRow`: no cell in the family on create, then equality with the newest `rev` | Strong when all traffic uses one cluster |
| Oracle NoSQL | String columns `pk`, `id`, `payload`. Primary key `(SHARD(pk), id)` | `if_absent` then native row version | Absolute consistency requested |
| MongoDB protocol | `_id = partition#id`, BSON `payload`, UUID `rev` | Insert, then filter on both `_id` and `rev` | Client and deployment policy |

A candidate TencentDB deployment uses the MongoDB adapter. Check its server version, topology, TLS, shard key, unique constraints and write concern against the real endpoint. Matching a local MongoDB test is insufficient evidence for TencentDB. The driver can resend a write. After a lost response it does so only when the server advertises retryable writes. Set `retryWrites=false` unless the server is known to recognize the repeat. Otherwise a committed write can be reported as `Conflict`.

**KL-06 · Failures.** A valid changed key returns `KeyMismatch` before mutation. Invalid components return `InvalidKey`. Missing required metadata can return `Corrupt`. The JSON path uses `Json` for serialization errors. Other provider and codec failures can surface as `Storage` with an underlying error. A conflict only establishes that a condition or uniqueness constraint failed, that an unsaved snapshot was passed to `replace` or `delete`, or that a method of KL-13 lost eight rounds. `NotFound` comes only from `first_or_fail`. A stored write whose response has no version returns `Storage`. `Error` is `non_exhaustive`. The DynamoDB and Cosmos SDKs can resend a mutation after an attempt without a definite answer. When a later attempt is then rejected, both adapters return `Storage`, because the earlier attempt may have committed. The Cosmos driver 1.0.0 hides the earlier attempt if a partition split, merge or migration interrupts its retries. A `Conflict` can then still be the caller's own write. The Oracle, Firestore and Bigtable clients send a mutation once. After `ABORTED`, the Firestore adapter can send it again, see [ADR-0004](Keyloom-ADR-0004.md). The MongoDB adapter cannot see a resend and relies on the server recognizing the repeat.

If the caller drops a call, for example through a timeout around it, the outcome is unknown too.

Do not retry a business mutation blindly after a timeout. Read back using a stable operation ID where the domain supplies one. Reconcile before applying another change. For Cosmos, check container existence and permissions independently because the adapter maps point-read HTTP 404 to absence. The host must redact provider diagnostics, tokens, credentials and sensitive keys.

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

**KL-10 · Queries.** The application supplies the projection via `Dynamo::with_projection`. Projected names and values must be nonempty. Reject duplicate names and collisions with `pk`, `id`, `rev` or `payload`. The example generates one SDK query builder per bucket. Callers must exhaust each cursor to claim a complete result. A failed shard must surface an error or an explicitly incomplete response. The example provides no global cursor, sorted merge or snapshot across pages.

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
| KL-07–08 | `tournament_golden_keys` and `aws::cannot_overwrite_metadata` |
| KL-09 | `every_write_belongs_to_exactly_one_read_partition` for N equal to 1, 3, 8 and 64 |
| KL-10 | `aws::native_contract` and `aws::synthetic_contract` query 21 matches after one moves to another bracket. Expect exactly 20 distinct matches with two results per page. |
| KL-11 | `skew_and_single_item_control` and `independent_events_spread_even_for_one_match`. Replay real traffic separately before selecting a production count. |

To add a database, create `src/<provider>/<database>.rs`, declare it in the provider's `mod.rs`, add its SDK and feature to `Cargo.toml`, list the feature under its provider's feature, and call the shared contract from a test. CI finds the feature by itself and fails if no file under `tests/` is gated on it. A new provider also needs a folder, one line in `src/lib.rs`, and a provider feature that `managed` includes. A local emulator needs an entry in `compose.yaml`, or `compose.floci.yaml` for Floci, and in `scripts/test-local.sh` and `docker-acceptance.yml`. Add an arm to `examples/verify_managed.rs` and a row to the README table. To remove a database, delete the same entries. The source of the other adapters stays the same in either case. [ADR-0003](Keyloom-ADR-0003.md) explains the layout.

A new backend must specify its physical key mapping, version lifecycle, error mapping and consistency assumptions. It must return the version from the write itself, and `Conflict` only for a write that was not stored. Run the shared contract locally and separately against the intended managed service. Record the engine, region, topology, configuration, date and source digest. A failed, unavailable or skipped test supplies no positive evidence. Production approval also requires workload-specific security, recovery, cost and performance evidence.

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
