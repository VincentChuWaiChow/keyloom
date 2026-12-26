# ADR-0001 · Share entity operations and keep index design explicit

| Field | Value |
|---|---|
| Project | Keyloom 0.1.0 |
| Date | 18 December 2026 |
| Status | Implemented in the prototype |
| Scope | Rust API, persistence semantics, partitioning and verification |
| Decision owner | Project maintainers |

## Decision

Ship one Rust crate named `keyloom`. Applications implement `Entity` on their domain types and inject a configured backend into `Repository<T, B>`. The repository exposes only operations on a single known identity. Each application declares its query paths and decides how many partitions a request can touch.

This records the implemented architecture. It carries no production sign-off.

## Problem

A tournament service has two different questions. A scorekeeper needs the current state of match M-1042. A spectator wants every upper-bracket semifinal in NA-EAST. A match can change brackets without changing its identity. A thousand writers might also update one popular match while the other matches are idle.

Using the tournament and region as the sole routing key couples the scorekeeper to the spectator query. Moving a match can require moving its record, and the busiest region can concentrate traffic. Hiding those costs behind a generic search method makes the problem difficult to diagnose.

## Rationale

### Keep identity stable

A match uses its immutable match ID and a constant type label. Its bracket and region can change. The repository checks the key on read, replacement and deletion. A backend must reject a conflicting mutation atomically. A read followed by an unconditional write leaves a race window.

The version stays private inside a snapshot. Each backend can use its native token or store a fresh revision. A caller resolving a conflict must re-read the record and reconsider its intended change. [ADR-0004](Keyloom-ADR-0004.md) lets two methods do this for the caller. A lost response requires reconciliation because a write may already have committed.

### Keep access costs visible

The tournament example projects the fields needed for a DynamoDB global secondary index (GSI). It generates the write attributes and query conditions from the same definition. Native multi-attribute keys are the first choice when supported by the deployment toolchain. A synthetic representation remains useful for existing string-key schemas and explicit prefix conventions.

Start with one logical bucket. Add calculated buckets only when measurements implicate a hot group of different matches. Eight buckets turn one group read into eight independently paginated queries. A KEYS_ONLY index also requires base reads for full records. Each choice has a cost the application can measure.

Repeated writes to one match always hash to one bucket. If the score must be authoritative immediately, coordinate those updates. If delayed totals are acceptable, the example shows how to store unique score events. A real event processor would also need idempotent aggregation, replay rules and a freshness target.

### Keep the extension point small

Select adapters through Cargo features. Reuse one contract suite and the application's own SDK clients. Add a backend only when it can implement conditional create, replace and delete. A provider with weaker semantics needs a separate API. Feature-specific queries can use the underlying SDK directly.

## Alternatives considered

| Alternative | Benefit | Why it was deferred or rejected |
|---|---|---|
| A separate repository per provider | Full access to each SDK | Repeats identity checks, business call sites and conflict handling. |
| A universal query language and automatic index selection | Uniform query syntax | Can conceal scans, missing indexes, eventual consistency and unbounded read costs. |
| Always shard every index | Predictable number of logical buckets | Raises the cost of small queries and leaves hot single items unresolved. |
| Derive macros and independently versioned crates immediately | Short declarations and independent releases | Adds compiler tooling and release coordination before the contract has stabilized. |

## Consequences and boundaries

- Applications can change the backend behind point operations. Moving existing data still requires an explicit schema and serialization migration.
- Full replacement requires ownership of the entire mapped item. Unmapped fields can disappear. Coordination with other writers is essential.
- Snapshot identity checks protect the key. They do not enforce tenancy or identify the originating account. Keep snapshots within the same authorized repository.
- The host owns authorization, SDK policy, deadlines, observability and recovery. Keyloom promises no cross-cloud transaction or common read freshness.
- Local contracts qualify only the tested implementations. Managed releases require evidence for the actual service, region and configuration.

## Migration and rollback

The rename changes the Cargo dependency and Rust import to `keyloom`. Stored keys, attribute names, payload formats and version checks remain unchanged. The verification runner retains its existing `EP_*` variables and `ep_test_` resource prefix. Reverting just the rename requires reverting the dependency and imports.

A change to the bucket count, hash, key order or encoding is a schema migration. Create a second versioned index with distinct projected attributes, write both versions in each conditional mutation, and backfill older items under version checks. Compare result sets after propagation and switch readers gradually. If discrepancies or throttling appear, return readers to the old index while both writes remain active. Retire old attributes only after the rollback period.

## When to revisit

Create a new ADR if a second provider needs the same query primitive with demonstrably equivalent behavior, if independent adapter releases become necessary, or if a use case requires multi-item atomicity. Require workload measurements before adding automated sharding.

The companion specification is `Keyloom-Specification.md`. The archive includes the verification record and test logs separately.
