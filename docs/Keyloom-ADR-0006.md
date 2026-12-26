# ADR-0006 · Declare the table and the service of an entity as types

**26 December 2026 · Implemented · No managed service tested**

## Context

An entity knew only its key. The application chose the adapter, the table name and the client by hand wherever it built a repository. Laravel's Eloquent lets a model state `$table` and `$connection` once. The same was asked for here: a table name, a cloud provider and a service on the entity.

## Decision

**The service is one type.** `aws::DynamoDb` names the provider and the database together, so AWS with Firestore cannot be written. Two text fields would accept that pair, and a typing error too, until the program runs. An enum would be a closed list, and an application could not add a database.

**The declaration needs no SDK.** `aws::DynamoDb` is an empty type that is always compiled. The adapter behind the Cargo feature implements `Connect` for it. A crate that holds only entities can therefore declare DynamoDB without the AWS SDK. If the feature is missing where the entity is opened, the compiler names the service.

**A separate trait.** `Mapped` extends `Entity` instead of adding to it. Existing entities and hand-built adapters stay as they are.

**The declared service is a default, not a lock.** `repository` opens an entity only where it belongs. `repository_here` and `repository_dyn` open it on any service. The difference is visible in the code, and the entity does not change when it moves.

**Table names are written down.** Keyloom does not derive a table from the name of a Rust type, as Eloquent does, because renaming a type must not move data. `TableNames` has no default, because a forgotten prefix would let staging write to production.

**No registry.** Eloquent resolves a connection from `config/database.php`. In Rust, a registry needs a closed list of services or a lookup that fails at run time where the compiler could have helped. A prototype took 815 lines. The application writes a `match` over `Service::ID` instead, as in the [README](../README.md#map-an-entity-to-a-table-and-a-provider).

**The in-memory store takes on the declared service.** It applies the table rule and the limits of that service, so a unit test finds a name or a key that production would refuse.

[KL-15](Keyloom-Specification.md#3-storage-and-failure-semantics) has the exact rules.

## Alternatives

| Alternative | Why not |
|---|---|
| Put the table and the service on `Entity` | Every existing entity breaks, and one could no longer be used with a hand-built adapter. |
| Name the adapter in the declaration, such as `Dynamo<Match>` | The crate with the entities then needs the SDK. |
| One boxed backend for everything | It costs an allocation per call and hides which adapter is used. `DynRepository` offers it to those who choose at run time. |
| Refuse a snapshot from another `Database` of the same adapter | An application that builds its `Database` twice would see its own snapshots refused. `Conflict` already protects the data in almost every case. |

## Consequences

- An application that opens the same entity on two databases of one service has to declare a `NamedConnection` if the compiler should tell them apart.
- A wrong table name is refused early, but a missing table is not, except on Cosmos DB.
- Two entity types can share a table. If they also share a key, they read each other's records.
- `Repository<T>` now has a default for its second parameter. Code that names both, or writes `_`, is not affected.
- `Memory` has private fields. `Memory::default()` works as before.
