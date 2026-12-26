# ADR-0003 · Group adapters by cloud provider and add Google Cloud

**25 December 2026 · Implemented · No managed service tested**

## Context

Four adapters sat side by side at the crate root. Their names mixed databases (`dynamodb`, `cosmos`), a vendor (`oracle`) and a protocol (`mongo`). Google Cloud adds more than one NoSQL database, so a flat list would have become harder to read with each addition.

## Decision

Put each adapter at `keyloom::<provider>::<database>`, with one Cargo feature per database and one per provider. Keep a single crate.

| Before | After |
|---|---|
| `keyloom::dynamodb` | `keyloom::aws::dynamodb` |
| `keyloom::cosmos` | `keyloom::azure::cosmos` |
| `keyloom::oracle::Oracle` | `keyloom::oracle::nosql::OracleNosql` |
| `keyloom::mongo` | unchanged |
| none | `keyloom::gcp::firestore`, `keyloom::gcp::bigtable` |
| feature `oracle` | `oracle-nosql` for the adapter. `oracle` now means every Oracle adapter. |
| feature `emulator` | `cosmos-emulator` |
| none | features `firestore`, `bigtable`, `bigtable-emulator`, `aws`, `azure`, `gcp` |

Stored data does not change. Only imports and feature names do.

### MongoDB stays outside the providers

MongoDB is a protocol. Atlas, Amazon DocumentDB, Azure DocumentDB, TencentDB for MongoDB and Firestore Enterprise all accept MongoDB clients. A module such as `tencent::mongodb` would read as a claim of support, and none of these services has been tested. When one passes the contract, its provider can get a module that builds on `keyloom::mongo`.

### Google Cloud databases

| Database | Decision | Reason |
|---|---|---|
| Firestore, Native mode | Added | It has preconditions for all three conditional writes and strong reads. |
| Bigtable | Added | `CheckAndMutateRow` covers all three conditional writes on one row. |
| Firestore in Datastore mode | Deferred | A prototype passed the contract on Google's emulators. Google recommends this mode only for applications that already use the Datastore API. Add it when someone has such a database. |
| Firestore Enterprise, MongoDB API | Not tested | No local emulator was found. |
| Memorystore | Rejected | A failover can lose acknowledged writes. |
| Spanner | Out of scope | It is a relational database with a Cassandra interface. |

### Clients that send a write once

If a create succeeds and its answer is lost, a client that resends it gets "already exists". The caller then sees a conflict that never happened. The `firestore` crate did this in testing with its default settings. The Firestore adapter therefore uses the generated client in `gcloud-sdk`, and the Bigtable adapter uses `bigtable_rs`. Neither resends a request in the locked versions. A test for each adapter loses the answer on purpose, both with a broken connection and with `UNAVAILABLE`, and checks that the caller gets `Storage`.

The Bigtable adapter does not use the `read_rows` method of `bigtable_rs` 0.5.0. That method decodes each response message alone, but the service may split one row over several messages. The adapter collects them first, so a large record stays readable.

The cost is that Firestore's `ABORTED`, which means contention, also reached the caller as `Storage`. [ADR-0004](Keyloom-ADR-0004.md) changed this: the adapter reads the document after an aborted commit, and sends the commit again only if its condition still holds.

Firestore also answers a missing database or an unavailable encryption key with the codes of a stale token. When it rejects a replace or delete, the adapter therefore reads the document once. It reports `Conflict` only if that read works and does not find the caller's version.

### Local emulators

Google's own emulators are the main local target. Floci runs the Firestore tests as a second opinion. Floci 0.16.0 answers Bigtable data calls with `UNIMPLEMENTED`, so Bigtable has no Floci run.

## Alternatives

| Alternative | Why not |
|---|---|
| One crate per provider in a workspace | ADR-0001 deferred separate crates until adapters need independent releases. That has not happened. `Backend` is public, so an adapter can already live in another crate. |
| Feature names such as `aws-dynamodb` | They repeat the module path and rename every feature. Only `oracle` was ambiguous. |
| `tencent::mongodb` and similar aliases | They would claim support that has not been tested. |

## Consequences

- Adding or removing a database touches its own file and a few lists. The [specification](Keyloom-Specification.md#6-acceptance-and-extension) names them.
- A provider feature pulls in more SDKs as adapters are added. Applications should enable the database feature.
- The Firestore document name and the Bigtable row key are stored formats. Changing either is a data migration.
- An emulator pass says nothing about permissions, app profile routing, quotas, contention or failover on Google Cloud.
