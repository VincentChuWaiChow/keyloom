# Requirements Document

## Introduction

Keyloom can create, get, replace and delete one entity by its key. Laravel Eloquent adds shorthand for the steps that usually surround those calls: `firstOrFail`, `firstOrNew`, `firstOrCreate` and `updateOrCreate`. This spec adds the same shorthand to `Repository`, for all six databases and the in-memory store.

The names follow Eloquent. The behaviour differs in these ways:

- **Lookups use the entity's key.** Eloquent searches by any column. Keyloom has no query language, and the six databases share no way to search inside an entity. DynamoDB and Firestore store it as a string that they cannot search. Bigtable and Oracle NoSQL can only filter it by scanning.
- **No write overwrites a change it has not seen.** Eloquent's `save` and `updateOrCreate` let the last writer win. Here a write that lost a race is rejected, and `update_or_create` applies the change again to the current record.
- **A new record gets the change too.** `update_or_create` takes a complete new entity and a change, and applies the change in both cases.
- **`save` always writes**, even if nothing changed. Eloquent skips that write.
- **`exists` stays true after `delete`.** `delete` does not modify the snapshot. A later `save` returns `Conflict`, where Eloquent would insert the record again.

The [feature list](#eloquent-feature-list) at the end covers the rest of Eloquent and says what fits now, what fits later and what does not fit. Only the first set is in scope for this spec.

## Glossary

- **Repository**: `keyloom::Repository<T, B>`, the typed entry point for one entity type on one backend.
- **Backend**: the trait that each database adapter implements.
- **Entity**: an application type with a key. **Key**: the pair of partition and ID that identifies it.
- **Snapshot**: an entity together with its key and its version token.
- **Version token**: the opaque value that a database checks before it accepts a replace or delete.
- **Unsaved snapshot**: a snapshot without a version token. Nothing was found under its key when it was read, and no `save` of it has succeeded.
- **New entity**: the entity that a caller passes in for the case that no record exists. It also supplies the key.
- **Change**: the closure that a caller passes to `update_or_create`.
- **Round**: one read followed by at most one conditional write.
- **Conflict**: `Error::Conflict`. The condition of a write did not hold, and the backend reports that the write was not stored.
- **False conflict**: a conflict for a write that was stored after all. The [design](design.md#known-limits) names the cases in which a database can cause one.
- **Unknown outcome**: the write may or may not have been stored. `Error::Storage` from a write means this. So does a call that the caller drops before it finishes, for example through a timeout.

## Requirements

### Requirement 1: Get a record or fail

**User Story:** As an application developer, I want a missing record to be an error, so that I can use `?` instead of handling `None` at every call.

#### Acceptance Criteria

1. WHEN a record exists under the key, THE Repository SHALL return its snapshot from `first_or_fail`.
2. IF no record exists under the key, THEN THE Repository SHALL return `Error::NotFound` from `first_or_fail`.
3. THE Repository SHALL NOT include the key in `Error::NotFound`, because keys can be sensitive and errors are often logged.
4. IF the backend returns an error from the read, THEN THE Repository SHALL return that error unchanged and SHALL NOT report the record as missing.

### Requirement 2: Get a record or start a new one

**User Story:** As an application developer, I want the stored record or a new one that is not saved yet, so that I can edit either in the same way and save once.

#### Acceptance Criteria

1. WHEN a record exists under the key of the new entity, THE Repository SHALL return the stored record from `first_or_new` and SHALL discard the new entity.
2. WHEN no record exists under that key, THE Repository SHALL return the new entity from `first_or_new` as an unsaved snapshot.
3. THE Repository SHALL NOT write to the database during `first_or_new`.
4. THE Snapshot SHALL report through `exists` whether it holds a version token.
5. IF a caller passes an unsaved snapshot whose key is unchanged to `replace` or `delete`, THEN THE Repository SHALL return `Error::Conflict` without sending a request.

### Requirement 3: Save a snapshot

**User Story:** As an application developer, I want one `save` that inserts or updates, so that I do not have to choose between `create` and `replace`.

#### Acceptance Criteria

1. WHEN `save` receives an unsaved snapshot, THE Repository SHALL insert the record only if none exists under the key.
2. WHEN `save` receives a snapshot with a version token, THE Repository SHALL replace the record only if the stored version still matches.
3. WHEN `save` succeeds, THE Repository SHALL store the new version token in the snapshot, so that the caller can edit and save it again without a read.
4. IF the backend reports a conflict, THEN THE Repository SHALL return `Error::Conflict` from `save` and SHALL NOT try again.
5. IF the entity's key changed since the snapshot was made, THEN THE Repository SHALL return `Error::KeyMismatch`, or the error of `key()` if the entity no longer has a valid key, without sending a request.
6. IF `save` fails, THEN THE Repository SHALL leave the snapshot as it was.
7. WHEN `save` inserts a record, THE Snapshot SHALL report `true` from `was_recently_created`.

### Requirement 4: Get a record or create it

**User Story:** As an application developer, I want a record to exist after one call, so that two requests that arrive together do not fail or create it twice.

#### Acceptance Criteria

1. WHEN a record exists under the key of the new entity, THE Repository SHALL return it unchanged from `first_or_create`, with `was_recently_created` false.
2. WHEN no record exists and no false conflict occurs, THE Repository SHALL insert the new entity and return it with a version token and `was_recently_created` true.
3. WHEN another client creates the record between the read and the insert, and the backend reports the insert as a conflict, THE Repository SHALL read again, within the limit of Requirement 6, and return the record that it then finds. If it finds none, it SHALL try the insert again.
4. WHEN several clients call `first_or_create` for the same missing key at the same time and no client deletes the record, THE Repository SHALL report `was_recently_created` as true to at most one of them.

### Requirement 5: Update a record or create it

**User Story:** As an application developer, I want to state a change once and have it applied to the stored record or to a new one, so that I do not write the read, retry and insert code myself.

#### Acceptance Criteria

1. WHEN a record exists, THE Repository SHALL apply the change to the stored record in `update_or_create` and write the result.
2. WHEN no record exists, THE Repository SHALL apply the change to the new entity and insert the result.
3. WHEN another client changes the record between the read and the write, and the backend reports the write as a conflict, THE Repository SHALL read the record again and apply the change to the version it then finds, within the limit of Requirement 6.
4. WHEN `update_or_create` succeeds, THE Repository SHALL return the entity as this call wrote it, with a version token that a following write accepts if nobody else wrote.
5. WHEN `update_or_create` succeeds and no false conflict occurred, THE returned entity SHALL contain the change exactly once.
6. IF the change alters the key of the entity, THEN THE Repository SHALL return `Error::KeyMismatch`, or the error of `key()` if the entity no longer has a valid key, without writing.
7. WHILE no write ends in a conflict, THE Repository SHALL run the change at most once in each call, only on the entity that it is about to write, and exactly once in a call that succeeds.
8. THE Repository SHALL accept the change as an `Fn` closure, so that a closure that moves out of a captured variable or assigns to it directly does not compile.
9. WHEN `update_or_create` succeeds, THE Snapshot SHALL report `was_recently_created` as true if this call inserted the record, and as false if it replaced one.

### Requirement 6: Bound the retries

**User Story:** As an operator, I want each call to stop after a known number of rounds, so that a popular record cannot keep a request running forever.

#### Acceptance Criteria

1. THE Repository SHALL perform at most 8 rounds in one call of `first_or_create` or `update_or_create`. This counts calls to the `Backend` trait. An SDK can resend a request on its own. The Firestore adapter reads once more after a rejected replace or an aborted commit, and can resend an aborted commit.
2. THE Repository SHALL start another round only after `Error::Conflict` from a write.
3. IF every round ends in a conflict, THEN THE Repository SHALL return `Error::Conflict`.
4. THE Repository SHALL NOT wait between rounds, because the crate has no async runtime. A caller that wants to wait can do so and call again.
5. THE Repository SHALL send only conditional writes from the new methods.

### Requirement 7: Report an unknown outcome

**User Story:** As an application developer, I want to know when a write may have happened, so that I do not apply a payment or a score twice.

#### Acceptance Criteria

1. IF a write returns any error other than `Error::Conflict`, THEN THE Repository SHALL return that error and SHALL NOT send another request.
2. IF a write succeeded but the response carries no version token, THEN THE Backend SHALL return `Error::Storage`.
3. THE documentation of `update_or_create` SHALL state that the change runs again after a lost race, that it must not have side effects, that `Cell`, `RefCell`, `Mutex`, atomics and channels get past the check of criterion 5.8, and how to write a change that is safe to repeat.
4. THE documentation of `save`, `first_or_create` and `update_or_create` SHALL name the known cases of a false conflict.
5. IF the caller drops the future of `save`, `first_or_create` or `update_or_create` before it finishes, THEN THE Repository SHALL send nothing more, and a snapshot passed to `save` SHALL stay as it was. The write that was already sent may still be stored.
6. THE documentation of these three methods SHALL state that a dropped call has an unknown outcome, and that the MongoDB driver advises against dropping its calls.
7. IF a read fails in `first_or_new`, `first_or_create` or `update_or_create`, THEN THE Repository SHALL return that error unchanged, SHALL NOT treat the record as missing, and SHALL NOT send another request.

### Requirement 8: Work on every backend

**User Story:** As an adapter author, I want one small contract, so that every method works on my database without extra code.

#### Acceptance Criteria

1. WHEN a conditional create or replace succeeds, THE Backend SHALL return the version token of the record it just stored.
2. THE Backend SHALL take the token from the write itself and SHALL NOT read the record back to find it.
3. THE six adapters and the in-memory store SHALL pass the same contract tests for the new methods.
4. THE new methods SHALL need nothing from `Entity` except `key()`. In particular, they SHALL NOT require `Clone` or `Default`.
5. THE stored format of every adapter SHALL stay the same.
6. IF Firestore ends a commit with `ABORTED`, THEN its adapter SHALL read the document. It SHALL return `Error::Conflict` if the condition of the commit no longer holds, and otherwise send the same commit again, up to 5 times in total. It SHALL return `Error::Storage` if the read fails or the last commit is aborted too.

### Requirement 9: Keep existing behaviour

**User Story:** As a current user of Keyloom, I want my code to keep working, so that I can adopt the new methods one at a time.

#### Acceptance Criteria

1. THE signatures of `create`, `get`, `replace` and `delete` SHALL stay the same.
2. THE existing contract tests SHALL pass without weaker assertions.
3. THE pull request description SHALL name the three source-level breaks: adapters outside this crate must return a token from `write`, code that calls `Backend::write` directly receives that token instead of `()`, and a `match` on `Error` needs a wildcard arm. The last one happens once, because `Error` becomes `non_exhaustive`.
4. WHEN the methods are merged, `docs/Keyloom-Specification.md` SHALL describe them in the same pull request, and a decision record SHALL state that Keyloom now retries conflicts itself, which ADR-0001 and ADR-0003 leave to the application.

## Eloquent feature list

Based on the Laravel 13 documentation and source on 25 December 2026. A feature "fits" if it can work on all six databases without breaking the rules above. Listing a feature is not a promise to build it. Only the first set belongs to this spec. Everything else needs its own decision. Variants that differ only in name are grouped with their main method.

### Fits now: already in Keyloom or plain Rust

| Eloquent | In Keyloom today |
|---|---|
| `find` | `get(&key)` |
| `create`, `insert` for one record | `create(&entity)` |
| `update`, `save`, `delete` on a loaded model | `replace(&snapshot)`, `delete(&snapshot)`. Both reject a stale record. |
| `updateOrFail`, `deleteOrFail` | The same two calls. In Laravel "OrFail" here means "inside a transaction", and one write in Keyloom is already atomic. |
| `saveOrIgnore`, `insertOrIgnore` for one record | Treat `Error::Conflict` from `create` as "already there" |
| `findOr`, `firstOr`, `withDefault` | `get(&key).await?` followed by a `match` or `map_or_else` |
| `belongsTo`, `morphTo` | Store the parent's key, or the part of it that varies, and call `get` on the parent's repository |
| `hasOne`, `morphOne` | Give the child the parent's partition and an ID built from the parent's ID, such as `M-1.stats`, then call `get`. A child with an unrelated key needs its key stored in the parent. |
| `push` | Save each snapshot in turn. Laravel also stops at the first failure and keeps the earlier writes. |
| `associate`, `dissociate`, creating through a relation | Set the parent's key on the child before saving it |
| `replicate`, default attribute values | Struct update syntax and `Default` |
| `is`, `isNot` | Compare the keys of the two entities |
| UUID and ULID keys | Create the ID in the application's constructor |

### Fits now: the first set, in scope

| Eloquent | New in Keyloom |
|---|---|
| `firstOrFail`, `findOrFail`, `findSole` | `first_or_fail(&key)` |
| `firstOrNew`, `findOrNew` | `first_or_new(entity)` |
| `save`, `saveOrFail` on a new or loaded model | `save(&mut snapshot)` |
| `exists`, `wasRecentlyCreated` | `snapshot.exists()`, `snapshot.was_recently_created()` |
| `firstOrCreate`, `createOrFirst` | `first_or_create(entity)` |
| `updateOrCreate`, `updateOrInsert` | `update_or_create(entity, change)` |
| `incrementOrCreate` | The same call with a change such as `\|c\| c.count += 1`. A new record gets the change too, while Laravel stores only the default. |

### Fits now: next, in the suggested order

These work on all six databases without a change to stored data.

| Order | Eloquent | Possible form | Note |
|---|---|---|---|
| 1 | `update` by key, `increment`, `decrement`, `incrementEach` | `update(&key, change)` | `update_or_create` without the create. A missing record is `NotFound`. |
| 2 | `refresh`, `fresh` | `refresh(&mut snapshot)` | One read. |
| 3 | `destroy`, delete by key | `destroy(&key)` | Read, then delete with the version token, in the same 8 rounds. Says whether this call removed a record. A delete without a token would break rule KL-04. |
| 4 | `findMany`, `find` with several IDs, eager loading of `belongsTo` with `with` and `load` | `find_many(&keys)` | One request on four databases. Single reads on Cosmos DB and Oracle. |
| 5 | `createMany`, `saveMany`, `insert` and `fillAndInsert` for several records | `create_many(&entities)` | One result per record, not all or nothing. |
| 6 | `isDirty`, `isClean`, `getOriginal`, `getChanges`, `wasChanged` | Opt-in for types with `Clone` and `PartialEq` | Would also let `save` skip an unchanged record, as Eloquent does. |
| 7 | Model events, observers, the `Quietly` variants | A wrapper around `Repository` | Sees only writes made through that wrapper. |

### Fits later

These are possible, but they need a change to stored data, behave differently on each database, or need a design of their own.

| Eloquent | What is in the way |
|---|---|
| `hasMany`, `morphMany` and their eager loading, `chunkById`, `lazyById`, `cursor`, `cursorPaginate` | Listing the records of one partition works on five databases with today's data. Firestore needs new fields, an index and a backfill. Oracle's Rust SDK cannot ask for strongly consistent query results. |
| `belongsToMany`, `morphToMany`, `attach`, `detach`, `sync`, `toggle`, `withPivot`, `updateExistingPivot` | A link record per pair works today. Listing the links needs the item above, and the other direction needs a second link record. |
| `all`, `chunk`, `lazy` over a whole collection | Every database can scan. The cost grows with the collection and the order differs. Useful for exports and migrations, under a name that shows the cost. |
| `count` | Most databases read every matching record or index entry to count it. |
| `exists` by key without loading the record | It saves little. DynamoDB charges for the whole record anyway, Bigtable still reads the row, and Firestore probably charges for a full read. Cosmos DB needs a query, and Oracle cannot make that query strongly consistent. `get` works today. |
| Timestamps, `touch`, `$touches` | Needs a clock and fields that Keyloom fills in. To be agreed with the entity mapping spec. |
| Soft deletes: `trashed`, `restore`, `forceDelete`, `forceDestroy`, `withTrashed`, `onlyTrashed`, `restoreOrCreate`, `createOrRestore` | Needs a marker in each record, and a rule for what `create` does when a deleted record holds the key. |
| Pruning and expiry | Each database has its own expiry rules. On DynamoDB, Firestore and Bigtable an expired record can stay readable for hours or days. |
| `increment` inside the database | On four databases the entity is one text value, which the database cannot add to. `update_or_create` gives a correct count at the cost of a read. |

### Does not fit

| Eloquent | Reason and alternative |
|---|---|
| `where` and its variants, `first`, `exists` and `doesntExist` by condition, `sole`, `value`, `pluck`, `orderBy`, `latest`, `limit`, `groupBy` | Keyloom has no query language. Use the database's SDK for queries, as the tournament example does with DynamoDB. |
| `sum`, `avg`, `min`, `max` | The same reason. Keep a running total in a record. |
| Joins, unions, subqueries, raw SQL, full-text and vector search | Some of the six databases have some of these, but no form works on all six. Use the database's SDK. |
| `has`, `whereHas`, `withCount`, `hasManyThrough`, `ofMany`, `wherePivot`, `orderByPivot`, constrained eager loading | They combine tables in one query. Compose them from reads by key. |
| `$with`, `withOnly`, automatic eager loading, `chaperone` | There are no relation objects to load or fill in. |
| Local and global scopes, pending attributes, `when`, `tap`, `afterQuery`, `hydrate`, `dd`, `dump` | There is no query to add them to. |
| Update or delete by query, `upsert` | They write without checking the version, so they can destroy another client's change. For known keys, call `update_or_create` for each record instead of `upsert`. To update or delete, `get` each record and then `replace` or `delete` it. |
| `insertUsing` | It stores the result of a query. |
| `insertGetId`, the `Refreshes` attribute | They read values that the database generates. A Keyloom entity brings its own key and fields. |
| `lockForUpdate`, `refreshForUpdate`, `sharedLock` | The version token does this job for one record without holding a lock. Nothing in Keyloom protects several records together, such as the two accounts of a transfer. |
| `DB::transaction` over several records | Bigtable cannot do it, and Cosmos DB and Oracle only inside one partition. It could only be an extra for some databases. |
| `paginate`, `simplePaginate` | Page numbers make the database read every skipped record. `cursorPaginate` is under "Fits later". |
| Fillable and guarded attributes, strictness settings, dynamic relations, morph maps | Rust's types and Serde already decide which fields exist. |
| `toArray`, `toJson`, hidden and appended fields, API resources, JSON:API | Output for a web client. Use Serde in the application. |
| Eloquent collections and paginator objects | Use `Vec` and iterators. |
| Factories, seeders, Artisan commands, `model:prune` scheduling | Tooling around an application, not storage. |
| Queued listeners and broadcasting | They need a queue or a socket server, which the application owns. |

### Left to a separate entity mapping spec

The table name, the connection, the key name and type, casts, accessors, mutators, date formats, and encrypted, enum and vector values. That spec is planned at `.kiro/specs/entity-mapping/` and is not in the repository yet.

### Where the databases differ

From vendor documentation and the source of the SDK versions in `Cargo.lock`, read on 25 December 2026. Only the first row and the Oracle cell of the last row were tried, on local databases. The first row worked in a prototype, and tasks 2, 3 and 5 have to prove it. The Oracle cell worked in Oracle's own shell, not through the Rust SDK.

| Capability | DynamoDB | Cosmos DB | Firestore | Bigtable | Oracle NoSQL | MongoDB |
|---|---|---|---|---|---|---|
| The first set | Yes | Yes | Yes | Yes | Yes | Yes |
| Read many keys in one request | Yes, 100 | Only as a query inside one partition | Yes | Yes | Only as a query without strong consistency | Yes |
| List one partition in ID order | Yes | Yes | New fields needed | Yes | Yes, without strong consistency | Yes |
| Count one partition | Reads every record | Yes | New fields needed | Reads every row | Reads every key | Reads every key |
| Increment inside the database | New field needed | SDK feature marked as not ready for production | New field needed | New cell needed | New column needed | Yes |
| Expire one record | New field, days late | New field | New field, about a day late | New column family, up to a week late | Yes, in whole hours | New field, about a minute late |
| Several records in one transaction | Yes, 100 | One partition, 100 | Yes | No | One partition, and the Rust SDK cannot cancel on a failed put | Yes, on a replica set |
| Filter or sort by a field | New attribute and index | Yes | New fields | Filter only, by scanning | Yes, by scanning and without strong consistency | Yes |
