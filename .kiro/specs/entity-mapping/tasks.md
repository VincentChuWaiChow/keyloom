# Implementation Plan

## Overview

Two pull requests, and a third if typed attributes are chosen. Marshalling comes first, because it stops new records from getting stuck and because the mapping uses its limits.

**Before task 1:** [PR 6](https://github.com/VincentChuWaiChow/keyloom/pull/6) must be in `main`. The code for [Eloquent-style methods](../eloquent-style-methods/tasks.md) in [PR 8](https://github.com/VincentChuWaiChow/keyloom/pull/8) and the follow-up of PR 6 change the same functions. Neither has to come first. Start each pull request from the current `main`, and bring in the other when it is merged. If this work comes first, `Backend::write` keeps returning `Result<()>`.

## Tasks

### Pull request 1: marshalling

- [ ] 1. Add the module `src/marshal.rs`
  - [ ] 1.1 Add `Error::Unstorable`, and mark `Error` as `non_exhaustive` if Eloquent-style methods have not done it yet
    - _Requirements: 6.7_
  - [ ] 1.2 Add `Limits` with the constants for JSON text, DynamoDB, Bigtable, Cosmos DB, MongoDB, Oracle NoSQL and `PORTABLE`, the public methods to build limits for a service outside Keyloom, and the walk through a value that keeps the path. Look for repeated names in structs too, because a tagged enum can repeat its tag
    - _Requirements: 6.2, 6.3, 6.4, 6.5, 6.7, 6.9, 12.1_
  - [ ] 1.3 Add the trait `Marshaler` and `JsonText`, with the size limit, the key limit and the decoding step, and `Limits::check` on top of it. For the limits of Cosmos DB, also decode the text in the form in which that service returns it. Leave out the text of a Serde error that can quote a value
    - _Requirements: 5.3, 6.1, 6.6, 6.8, 7.1, 7.2, 7.3, 7.4_
  - [ ] 1.4 Decode through `serde_json::Value` when `arbitrary_precision` is on, with every number that is written as a float in the notation of an `f64` if that has the same digits. Leave integers as they are, and read the text directly if this way fails
    - _Requirements: 8.1, 8.2_

- [ ] 2. Use it in every adapter
  - [ ] 2.1 Use `JsonText` in `Memory`, `aws/dynamodb.rs`, `gcp/bigtable.rs`, `gcp/firestore.rs` and `oracle/nosql.rs`. On DynamoDB, count the whole item with its index attributes
    - _Requirements: 6.1, 6.6, 11.1_
  - [ ] 2.2 Check the value in `azure/cosmos.rs`. Decode it as a read does, with the entry that the service adds and without the decimal point of whole floats, and read a whole number beyond 2<sup>53</sup> as the float it was. Return `Unstorable` when the SDK cannot encode the record
    - _Requirements: 6.1, 6.3, 6.4, 6.6, 8.1_
  - [ ] 2.3 Add the BSON form in `mongo.rs`: plain numbers in every build, and the decoding step from bytes, because the driver changes some names only there
    - _Requirements: 6.1, 6.4, 6.6, 8.1_
  - [ ] 2.4 Give `OracleNosql` a constructor, private fields and `with_limits`. Use it in `examples/verify_managed.rs` with the default limits, and in `tests/contract.rs` with `Limits::TEXT`. That test reads the field `handle` today, so it has to keep a handle of its own
    - _Requirements: 9.1, 9.2, 9.3_

- [ ] 3. Test the values
  - [ ] 3.1 Write the table of difficult values and the test with 40,000 floats in `tests/values.rs`, with the expected outcome per database, and run them in memory
    - Include a record that is too large, a skipped field, a key of 65 bytes, a repeated tag, two flattened maps, a flattened map beside a tagged enum, a field `_attachments` beside `_ts`, the integer 10<sup>20</sup> as a `u128` and in a `Value` inside flattened, tagged and untagged types, the floats 2<sup>60</sup>, 3.460447456121841e16 and 562949953421312.25 inside a `Value`, and a secret value that does not decode
    - Replace every accepted record unchanged after the read
    - **Properties 1, 2, 6 and 8**
    - _Requirements: 5.3, 6.1, 6.2, 6.3, 6.4, 6.5, 6.6, 6.7, 6.8, 6.9, 7.2, 7.3, 7.4_
  - [ ] 3.2 Run the same table on every local database, with one adapter in the build and with all of them. On Cosmos DB, run it with the text form and with the default binary form. Add it to `scripts/test-local.sh` and to the Docker workflow
    - **Property 4**
    - _Requirements: 8.1, 8.2, 8.3_
  - [ ] 3.3 Change `value_that_cannot_be_encoded_is_not_sent` in `tests/failures/cosmos.rs` to expect `Unstorable`, and add the same test to `tests/failures/dynamodb.rs`
    - **Property 3**
    - _Requirements: 6.2, 6.7_
  - [ ] 3.4 Write records with the previous version on every local database and read them with the new one, then the other way round. This is a one-time check
    - Read and delete an old record with a refused value, and expect `Unstorable` from `replace`
    - Without a database, read random records of many shapes with both versions and in both kinds of build. The new version has to read whatever the old one reads. In the scratch copy, two errors of this kind passed the table of values
    - **Property 7**
    - _Requirements: 11.1, 11.5_
  - [ ] 3.5 Test the key limit on local Oracle NoSQL with 64 and 65 bytes: with the default limits, with a higher limit and with `Limits::TEXT`. Read and delete a longer key with the default limits
    - _Requirements: 9.1, 9.2, 9.3_

- [ ] 4. Update the documents for this part of the [table in the design](design.md#changes-to-the-documents): KL-01 (marshalling), KL-02, KL-05, KL-06 (`Unstorable`), the values in the ownership table, the new KL-14 with its row in the acceptance table, a decision record, `README.md`, `docs/Local-Development.md` and `VERIFICATION.md`
  - _Requirements: 6.8, 11.3, 11.4, 11.6_

- [ ] 5. Checkpoint: review and open pull request 1
  - Run rustfmt, Clippy with warnings denied for every feature, the default and all-features tests, the tournament example, and the Docker tests for all six databases and Floci
  - Review the finished diff with independent reviewers and fix what they find
  - Name the source-level breaks and the newly refused values in the description
  - _Requirements: 11.2, 11.3, 11.4, 12.3_

### Pull request 2: mapping

- [ ] 6. Add the declaration in `src/mapping.rs`
  - [ ] 6.1 Add `Service`, `Mapped` and `Error::InvalidTable`, and the marker types with their table rules and limits. The markers need no Cargo feature. Move `Attributes` here and export it again from `aws::dynamodb`
    - _Requirements: 1.1, 1.2, 1.3, 1.4, 1.5, 1.6, 1.7, 1.8, 4.4, 4.5_
  - [ ] 6.2 Add `TableNames` without a default
    - _Requirements: 4.1, 4.2, 4.3_
  - [ ] 6.3 Add `Connect`, `Database` with `repository`, `repository_here` and `table_name`, the connection types, and the default adapter of `Repository<T>`
    - _Requirements: 2.1, 2.2, 2.3, 2.4, 2.6, 3.1, 3.2_
  - [ ] 6.4 Add `NamedConnection`. Its blanket implementation changes the message for a missing Cargo feature, so check that the message still names the service
    - _Requirements: 2.3, 3.5, 3.6_

- [ ] 7. Connect the adapters
  - [ ] 7.1 Implement `Connect` for the six services. Cosmos DB looks up the container, and DynamoDB writes the index attributes
    - _Requirements: 2.1, 2.5, 10.1, 10.2, 10.3_
  - [ ] 7.2 Implement `Connect` for `Memory` with named tables, the rules of the declared service and those of JSON text
    - _Requirements: 5.1, 5.2, 9.4_

- [ ] 8. Add `src/dynamic.rs` with `DynBackend`, `DynVersion`, `DynRepository`, `Error::ForeignSnapshot` and `Database::repository_dyn`
  - _Requirements: 3.3, 3.4_

- [ ] 9. Test the mapping
  - [ ] 9.1 Test names, prefixes, the rule of each service and the in-memory store in `tests/mapping.rs`
    - Include an entity that declares MongoDB and holds a NaN, one that declares Oracle NoSQL and has a key of 65 bytes, and two entities with one table and different services
    - Pass a snapshot from one adapter to a `DynRepository` on another
    - **Property 5**
    - _Requirements: 3.4, 4.1, 4.3, 4.4, 5.1, 5.2, 9.4_
  - [ ] 9.2 Run the shared contract for one entity through `Database` on every local database and in memory, typed and through `DynRepository`. Add it to `scripts/test-local.sh` and to the Docker workflow
    - Open an entity on a Cosmos DB container that does not exist, and an entity that declares a named connection
    - _Requirements: 2.1, 2.5, 3.1, 3.2, 3.3, 3.5_
  - [ ] 9.3 Show that a record stays in its DynamoDB index after a `replace`
    - _Requirements: 10.2_
  - [ ] 9.4 Add `compile_fail` documentation tests for another service, another client, a pair that does not exist, a missing table, a named connection and, in the default build, a missing feature
    - _Requirements: 1.2, 1.3, 2.2, 2.3, 2.4, 3.6_
  - [ ] 9.5 Define a service with limits of its own and an adapter in the test, outside `src/`, and run the shared contract on it
    - _Requirements: 12.1, 12.2_
  - [ ] 9.6 Check in CI that a crate with a mapped entity and no feature compiles without any cloud SDK in its dependency tree
    - _Requirements: 1.4_

- [ ] 10. Update the documents for the mapping: KL-01 (markers, `Mapped`, `Database`), KL-03, KL-04, KL-06 (`InvalidTable`, `ForeignSnapshot`), KL-10, the table names in the ownership table, the new KL-15 with its row in the acceptance table, "adding a backend", the decision record, `README.md`, `docs/Local-Development.md` and `VERIFICATION.md`
  - _Requirements: 2.5, 10.3, 11.6_

- [ ] 11. Checkpoint: review and open pull request 2, with the same runs as task 5
  - _Requirements: 1.7, 11.2, 11.3_

### Pull request 3: typed attributes on DynamoDB

- [ ]* 12. Only if Vince chooses typed attributes
  - [ ]* 12.1 Read both forms of `payload`, and release that first
    - _Requirements: 13.2, 13.5_
  - [ ]* 12.2 Add the marker `aws::DynamoDbTyped` with its own limits, and write the map form for entities that declare it
    - _Requirements: 13.1, 13.3, 13.4, 13.6_
  - [ ]* 12.3 Run the table of difficult values and the shared contract with both forms, and read rows of one form through the other marker
    - _Requirements: 13.2, 13.4_

## Notes

- Tasks marked with `*` are optional.
- In pull request 1, tasks 2.1 to 2.4 can run at the same time once task 1 is done. Task 3.3 can run beside 3.1 and 3.2.
- In pull request 2, tasks 7.1, 7.2 and 8 can run at the same time once task 6 is done.
- `Memory` gets private fields and keeps `Memory::default()`.
