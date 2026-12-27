# Design Document

## Overview

Five methods are added to `Repository`: `first_or_fail`, `first_or_new`, `save`, `first_or_create` and `update_or_create`. They are written once, on top of the existing `Backend` trait, so all six databases and the in-memory store get them together.

One thing in the trait changes. `Backend::write` returns the version token of the record it stored. Every database already has that token when a write succeeds, and today the adapters throw it away.

The code below and the adapter changes were compiled in a scratch copy on top of PR 6 with Rust 1.100.1. The extended contract, including eight clients at once, passed there on the in-memory store and on the local versions of all six databases. No managed cloud service was used.

### Decisions

| Decision | Reason |
|---|---|
| Use the names from the request, `first_or_fail` and so on, and add no `find_or_*` aliases | Eloquent has both families because it can search by any column. Here both would do the same thing. |
| Take the whole entity, not a key and a closure that builds it | The key comes from the entity, so the two cannot disagree. The entity need not be `Clone`. The cost is a small value that is sometimes dropped. |
| One `Snapshot` type for stored and unsaved records | `save` then works on the result of every method, as in Eloquent. |
| Keyloom retries a conflict itself in two methods | That is the purpose of `first_or_create` and `update_or_create`. It reverses a rule in ADR-0001 and ADR-0003, so it gets its own decision record. |
| Return the token from `write` | Reading the record back can fail after the write was stored, or return another client's version. |
| At most 8 rounds | See [Number of rounds](#number-of-rounds). |
| The change is `Fn(&mut T)`, not `FnMut` | It runs again after a lost race. A closure that empties a captured list would then lose data. With `Fn`, a closure that does this directly does not compile. One that uses a `Mutex` or a `Cell` still compiles, so the documentation warns about it. |
| Run the change only on the entity that is written | Running it on the new entity first would report a bad key earlier. But a change such as `stock -= 1` would then fail on a new entity with stock 0, although the record exists. |
| The Firestore adapter reads after an aborted commit, and resends it if its condition still holds | `Conflict` keeps its meaning. See [Contention on Firestore](#contention-on-firestore). |

## Architecture

```mermaid
flowchart TD
    App[Application] --> R[Repository]
    R -->|first_or_fail, first_or_new| G[get]
    R -->|first_or_create, update_or_create| L[Round: get, then save]
    L -->|Conflict, at most 8 rounds| L
    L --> S[save]
    G --> B[Backend::read]
    S --> W[Backend::write, returns the new token]
    B --> D[(Six databases or Memory)]
    W --> D
```

The logic is in `src/lib.rs`. Each adapter changes what `write` returns. In Firestore the helpers `commit` and `commit_at`, which `remove` shares, become one function that also handles an aborted commit. `Entity`, the stored formats and the Cargo features stay the same.

### Order of work

[PR 6](https://github.com/VincentChuWaiChow/keyloom/pull/6) has to be in `main` first. Without it, DynamoDB and Cosmos DB can report `Conflict` for a write that was stored, because their SDKs resend a request whose answer was lost. Today the caller sees that conflict and decides. A retry loop would apply the change a second time without anyone noticing.

## Components and Interfaces

### Public API

```rust
#[non_exhaustive]
pub enum Error {
    // The existing variants stay.
    #[error("no entity has the requested key")]
    NotFound,
}

pub struct Snapshot<T, V> {
    pub value: T,
    key: Key,
    version: Option<V>, // None: unsaved
    created: bool,
}

impl<T, V> Snapshot<T, V> {
    /// Whether this was read from the database or saved to it. Does not ask the database.
    pub fn exists(&self) -> bool;
    /// Whether a call that returned or saved this snapshot inserted the record.
    pub fn was_recently_created(&self) -> bool;
}

impl<T: Entity, B: Backend<T>> Repository<T, B> {
    pub async fn first_or_fail(&self, key: &Key) -> Result<Snapshot<T, B::Version>>;
    pub async fn first_or_new(&self, new: T) -> Result<Snapshot<T, B::Version>>;
    pub async fn save(&self, item: &mut Snapshot<T, B::Version>) -> Result<()>;
    pub async fn first_or_create(&self, new: T) -> Result<Snapshot<T, B::Version>>;
    pub async fn update_or_create(&self, new: T, change: impl Fn(&mut T))
        -> Result<Snapshot<T, B::Version>>;
}
```

### Use

```rust
// firstOrFail
let game = matches.first_or_fail(&key).await?;

// firstOrNew, then save. The snapshot can be edited and saved again.
let mut game = matches.first_or_new(Match::new("M-1042")).await?;
game.value.score = 1;
matches.save(&mut game).await?;

// firstOrCreate
let game = matches.first_or_create(Match::new("M-1042")).await?;
if game.was_recently_created() { /* first time */ }

// updateOrCreate. This change is safe to repeat, because it recognises its own goal.
matches.update_or_create(Match::new("M-1042"), |m| {
    if !m.goals.contains(&goal_id) {
        m.goals.push(goal_id.clone());
        m.score += 1;
    }
}).await?;
```

### Backend trait

```rust
/// Returns the version of the record that this call stored. Take it from the write itself.
/// Return Storage when the write succeeded but its response has no version.
/// Return Conflict only for a write that was not stored.
fn write(&self, key: &Key, value: &T, expected: Option<&Self::Version>)
    -> impl Future<Output = Result<Self::Version>> + Send; // was Result<()>
```

| Adapter | Where the token comes from | Can it be missing? |
|---|---|---|
| `Memory`, `aws::dynamodb`, `gcp::bigtable`, `mongo` | The UUID that `write` already creates for `rev` | No |
| `azure::cosmos` | `headers().etag()` of the create or replace response | Yes, then `Storage` |
| `gcp::firestore` | `update_time` of the first `write_results` entry in the commit response. `commit_time` is not the token. | Yes, then `Storage` |
| `oracle::nosql` | `PutResult::version()`. The adapter already uses it to detect a conflict. | No, a missing version means `Conflict` |

### Contention on Firestore

When several clients write one document at once, Firestore can end a commit with `ABORTED`. The adapter reports that as `Storage` today. In a test on Google's emulator, `first_or_create` then failed with as few as three clients, with "Transaction lock timeout" after about two seconds.

The adapter reads the document after an aborted commit. If the condition of the commit no longer holds, another client was faster, and `Conflict` is the true answer. If it still holds, the adapter sends the same commit again, up to 5 times in total. In three runs with 8 clients and five rounds each, the read settled all 62 aborted commits, and none had to be sent again.

The first version of this design sent the commit again without the read. The code review found that too weak. Some commits needed 4 attempts, and one used up all 5, probably because the resends competed with each other for the lock. The test also took about twice as long.

A resend is only safe if an aborted commit was not stored. That is what the code means: gRPC [uses it](https://grpc.github.io/grpc/core/md_doc_statuscodes.html) for a transaction abort or a failed test-and-set, and the gRPC library never creates it itself. Google's [error guide](https://docs.cloud.google.com/firestore/native/docs/understand-error-codes) says to try again, and Google's own Node.js client resends plain commits, creates included, after `ABORTED`. No Google page was found that says outright that nothing was stored, and managed Firestore was not tested.

Reporting `ABORTED` as `Conflict` was also tried and works for the new methods. It was rejected because `create` could then return `Conflict` although no record exists, and an application would tell its user that a free name is taken.

### Methods

`replace` and `delete` check the key first, as today, and then the version token. An unsaved snapshot gives `Conflict` without a request, which matches the existing rule that a missing record is a conflict.

```rust
const ROUNDS: usize = 8;

impl<T: Entity, V> Snapshot<T, V> {
    fn unsaved(value: T) -> Result<Self> {
        Ok(Self { key: value.key()?, value, version: None, created: false })
    }
}

pub async fn first_or_fail(&self, key: &Key) -> Result<Snapshot<T, B::Version>> {
    self.get(key).await?.ok_or(Error::NotFound)
}

pub async fn first_or_new(&self, new: T) -> Result<Snapshot<T, B::Version>> {
    let new = Snapshot::unsaved(new)?;
    Ok(self.get(&new.key).await?.unwrap_or(new))
}

pub async fn save(&self, item: &mut Snapshot<T, B::Version>) -> Result<()> {
    verify_key(&item.key, &item.value)?;
    let expected = item.version.as_ref();
    let version = self.backend.write(&item.key, &item.value, expected).await?;
    item.created |= item.version.is_none();
    item.version = Some(version);
    Ok(())
}

pub async fn first_or_create(&self, new: T) -> Result<Snapshot<T, B::Version>> {
    let mut new = Snapshot::unsaved(new)?;
    for _ in 0..ROUNDS {
        if let Some(stored) = self.get(&new.key).await? {
            return Ok(stored);
        }
        match self.save(&mut new).await {
            Err(Error::Conflict) => {}
            result => return result.map(|()| new),
        }
    }
    Err(Error::Conflict)
}

pub async fn update_or_create(&self, new: T, change: impl Fn(&mut T))
    -> Result<Snapshot<T, B::Version>>
{
    let mut new = Snapshot::unsaved(new)?;
    let mut new_is_changed = false;
    for _ in 0..ROUNDS {
        let mut stored = self.get(&new.key).await?;
        let item = stored.as_mut().unwrap_or(&mut new);
        // The new entity survives a lost round, so it may have the change already.
        if item.exists() || !new_is_changed {
            change(&mut item.value);
            new_is_changed |= !item.exists();
        }
        match self.save(item).await {
            Err(Error::Conflict) => {}
            result => return result.map(|()| stored.unwrap_or(new)),
        }
    }
    Err(Error::Conflict)
}
```

Without a lost race, a successful call runs the change exactly once, on the entity that it writes. The new entity receives it at most once, so a record that appears and disappears between rounds cannot get it twice.

### A lost race

```mermaid
sequenceDiagram
    participant A as Client A
    participant K as Repository
    participant D as Database
    participant B as Client B
    A->>K: update_or_create(new, score += 1)
    K->>D: read
    D-->>K: score 4, version v1
    B->>D: replace, score 5, expects v1
    D-->>B: stored as v2
    K->>D: replace, score 5, expects v1
    D-->>K: Conflict, nothing stored
    K->>D: read
    D-->>K: score 5, version v2
    K->>D: replace, score 6, expects v2
    D-->>K: stored as v3
    K-->>A: score 6, version v3
```

### Number of rounds

A round is lost only when another client's write lands between this call's read and write. If 8 clients call at the same moment and each writes once, one of them can lose at most 7 rounds. So all 8 succeed, as long as every read sees the latest write and the database reports each lost race as a conflict. More clients on one record can use up the rounds. With 16 clients on the local databases, between 7 and 42 percent of the calls returned `Conflict`. Nothing of such a call is stored, and the caller can wait and call again. A record that is always this busy needs the event pattern from the tournament example.

## Data Models

The stored formats do not change. No migration is needed, and old and new versions of Keyloom can share a database.

| `version` | `created` | Meaning |
|---|---|---|
| `None` | `false` | Unsaved. Nothing was found when the key was read, and no `save` has succeeded. After `Error::Storage` from `save` the record may exist anyway. |
| `Some` | `false` | Read from the database, or saved over a record that was read. |
| `Some` | `true` | A call on this snapshot inserted the record. |

`was_recently_created` is a hint. It is false when the insert was stored but its answer was lost and the caller called again, and after a false conflict. Do not use it as the only guard for something that must happen exactly once.

## Correctness Properties

A property holds for every order of events in the test model. Other clients create, replace or delete the record between any two steps. A request or an answer can be lost, and a caller can drop a call. All properties assume that no false conflict occurs, and that nobody deletes the record while an SDK repeats an insert (limits 1 and 4).

**Property 1: One write.** *For any* call of `first_or_create` or `update_or_create`, at most one write of that call is stored.
**Validates: Requirements 6.2, 6.5, 7.1, 7.5**

**Property 2: The change is applied once.** *For any* successful `update_or_create`, the stored entity is the change applied exactly once to the record it replaced, or to the new entity.
**Validates: Requirements 5.1, 5.2, 5.3, 5.5, 5.7**

**Property 3: No lost update.** *For any* set of clients that change a counter only through `update_or_create`, starting from a new entity with count 0, while nobody deletes the record, the final count equals the number of stored writes. It is at least the number of successful calls. It is at most that number plus the calls that returned `Storage` or were dropped.
**Validates: Requirements 5.3, 6.5, 7.1**

**Property 4: One creator.** *For any* set of clients that call `first_or_create` for one missing key that nobody deletes, at most one insert is stored and at most one client sees `was_recently_created`. If any call succeeds, exactly one record exists afterwards.
**Validates: Requirements 4.3, 4.4**

**Property 5: The token is usable.** *For any* snapshot returned by a successful `save`, `first_or_create` or `update_or_create`, the next `save` succeeds if nobody else wrote, and returns `Conflict` if somebody did. It returns `Storage` instead if an answer was lost, or if the adapter cannot rule out that an earlier attempt was stored.
**Validates: Requirements 3.3, 4.2, 5.4, 8.1**

**Property 6: Bounded rounds.** *For any* backend, a call sends at most 8 reads and 8 writes through the `Backend` trait.
**Validates: Requirements 6.1, 6.3**

**Property 7: Errors pass through.** *For any* error from a read, and any error other than `Conflict` from a write, the call returns that error and sends nothing more.
**Validates: Requirements 1.4, 7.1, 7.7**

## Error Handling

| Error from a new method | Stored by this call | What the caller can do |
|---|---|---|
| `NotFound` | Nothing | Treat the record as absent. Only `first_or_fail` returns it. |
| `Conflict` from `first_or_create` or `update_or_create` | Nothing, except in limit 1. 8 rounds were lost. | Wait, then call again. If the key still has no record, look for another unique index that this entity violates. MongoDB reports that as a conflict too. |
| `Conflict` from `save` | Nothing, except in limit 1 | Read again and redo the edit. If an earlier `save` of this snapshot returned `Storage`, the stored record may be your own write. |
| `Storage` | Nothing if the read failed, which is always the case for `first_or_fail` and `first_or_new`. Otherwise unknown. The error does not say which. | See limit 3. |
| `InvalidKey`, `KeyMismatch` | Nothing | Either the code produced an invalid or different key, or the record stored under this key holds one. In the second case, inspect the stored data. |
| `Json`, `Corrupt` | Nothing | The stored record is damaged. The record is not overwritten. MongoDB and Cosmos DB report most of these cases as `Storage`, and calling again does not help. |
| `Unstorable` | Nothing | The database could not give the entity back unchanged. Fix the value, see [KL-14](../../../docs/Keyloom-Specification.md#3-storage-and-failure-semantics). |

### Known limits

These go into the documentation of the methods.

1. **A false conflict can still happen on two databases.** The Cosmos DB driver 1.0.0 forgets its earlier attempts when a partition split, merge or migration interrupts them. A service that speaks the MongoDB protocol and offers retryable writes, but does not recognise the repeat, has the same effect. `update_or_create` would then apply the change twice. Set `retryWrites=false` for such a MongoDB service. On both, use a change that recognises its own earlier run.
2. **A dropped call has an unknown outcome.** A timeout around the call drops its future, so the library cannot report anything. At most the write that was already sent is stored. The MongoDB driver [advises against](https://docs.rs/mongodb/3.11.0/mongodb/#warning-about-timeouts--cancellation) dropping its calls. There, spawn the call and put the timeout on the task. The call then keeps running and can still use its remaining rounds, so the outcome is unknown until the task ends.
3. **Calling again after `Storage` can count twice**, unless the change recognises its own earlier run, as in the example above. A read that shows the change settles the question. A read that does not show it settles nothing, because the write can still arrive.
4. **A deleted record can come back.** If another client deletes the record between the read and the write, `update_or_create` inserts it again. That is what "or create" means. The SDKs for DynamoDB and Cosmos DB also repeat an insert whose answer was lost. If another client deletes the new record before the repeat arrives, the repeat stores it a second time. This applies to `create`, `save` and `first_or_create` as well. Use `get` and `replace` where a deletion must hold.
5. **`save` always writes**, even if nothing changed. Eloquent skips that write.
6. **Stale reads use up the rounds.** The methods need reads that see earlier writes, as the contract already requires. Otherwise the result is `Conflict`, never a lost update.
7. **A missing container can look like a missing record.** This happens with a missing Cosmos DB container and a missing Bigtable column family. `first_or_fail` then returns `NotFound`. The limit exists today for `get`.

## Changes to the documents

The code pull request makes these edits, so that the contract and the code change together. The first rows are sections of `docs/Keyloom-Specification.md`.

| Section | Change |
|---|---|
| 1, first paragraph and ownership table | Add the combined operations of KL-13. Retries stay with the application, except the bounded retry after a conflict in `first_or_create` and `update_or_create`. |
| KL-03 | "All four operations" becomes "All operations". `replace` and `delete` of an unsaved snapshot return `Conflict`. Point to KL-13. |
| KL-04 | `write` returns the new token. "After success, reload before mutating again" stays true for `create` and `replace`, and no longer applies to `save`. |
| KL-06 | Add `NotFound`. A `Conflict` can also mean an unsaved snapshot in `replace` or `delete`, or 8 lost rounds. A stored write without a token returns `Storage`. A dropped call has an unknown outcome. |
| New KL-13 | The five methods, the 8 rounds, and the known limits. |
| 6, acceptance table and "adding a backend" | Add a row for KL-13. A new backend must return the token from the write itself, and `Conflict` only for a write that was not stored. |
| New decision record in `docs/`, next free number | Keyloom retries a conflict itself in two methods, and its Firestore adapter resends an aborted commit. ADR-0001 ("Keep identity stable") and ADR-0003 ("Clients that send a write once") each get a pointer to it. |
| `README.md` | A short section based on the examples above. Its `Match` type gets the fields and the constructor that they use, so that the snippets compile together. The paragraph on tokens is corrected. |

This spec stays in `.kiro/specs/` as the record of the reasons.

## Testing Strategy

| Layer | What it covers | Where |
|---|---|---|
| Every order of events | A scripted backend around `Memory` changes, deletes or creates the record before a chosen step, loses a chosen answer, fails a read, or keeps rejecting writes. The test runs every sequence up to a fixed length and checks Properties 1, 2, 5, 6 and 7. | New `tests/eloquent.rs`, default features |
| Dropped calls | The scripted backend stops before and after a write, and the test drops the future there. | `tests/eloquent.rs` |
| Real concurrency | Many tasks add to one counter and create one key. Checks Properties 3 and 4. | `tests/eloquent.rs` |
| Every database | The shared contract calls all five methods with one probe key and removes its record. It checks altered keys, unsaved snapshots in `replace` and `delete`, and two saves without a read. | `tests/support/mod.rs`, run by each adapter's existing contract test and by `examples/verify_managed.rs` |
| Contention on every database | Eight clients call `first_or_create`, then `update_or_create`, on one key at the same time. All calls succeed, and the count is right. | `tests/support/mod.rs`, local databases only |
| Lost answers | `update_or_create` with a lost response returns `Storage` after one read and one write through the `Backend` trait, and the counter goes up by one. The SDK itself may send that write more than once. | `tests/failures/`, DynamoDB and Cosmos DB |
| Missing token | Cosmos DB and Firestore accept a write and send no token. The result is `Storage`, and no other request follows. | `tests/failures/cosmos.rs`, `tests/failures/gcp.rs` |
| Compile-time rules | A `compile_fail` documentation test shows that a closure that assigns to a captured variable is rejected. An entity without `Clone` is used in the tests. | `src/lib.rs`, `tests/eloquent.rs` |

Running every short sequence needs no new dependency and gives the same failure every time. That is why this spec does not add a property-testing crate.

Emulators cannot show failover, quotas or the contention of a real service. How long managed Firestore takes to abort a commit is unknown. No managed cloud service has been tested, and this work does not change that.

## Alternatives considered

| Alternative | Why not |
|---|---|
| Keep `write` as it is and read the record back | The read costs a request, can fail after the write was stored, and can return another client's version. |
| Keep `write` as it is and return the entity without a token | Callers would fetch a token separately and could overwrite another client's change with it. |
| A separate type for unsaved records, or `Snapshot<T, Option<V>>` | `replace` on an unsaved record would fail to compile, which is stricter. But `save` would not accept the result of `get`, which is the most common use in Eloquent. |
| `first_or_create(&key, closure)` | The key and the entity can disagree, and the error appears only when the record is missing. |
| A change that can fail or is async | An async change invites requests that are repeated in every round. A change that can fail needs an application error type in this crate. Use `first_or_new`, check, then `save`. |
| Retry inside `save` | The edit was made outside the library, so a retry could only write the old edit over the newer record. |
| Turn a conflict into success if the stored `rev` is our own | It costs a read after every conflict. It misses the case in which another client has already replaced or deleted the record. It cannot work on Cosmos DB, where the server makes the token. |
| A setting for the number of rounds or a wait between them | The crate cannot sleep, and a caller can wait and call again. Add it when a measurement asks for it. |
| Add `NotFound` without marking `Error` as `non_exhaustive` | A new variant breaks an exhaustive `match` either way. The entity mapping work adds three more variants. With the mark, callers adapt once. |
