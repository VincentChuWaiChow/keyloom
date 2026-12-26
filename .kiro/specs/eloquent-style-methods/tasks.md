# Implementation Plan

## Overview

The trait change comes first, because every method depends on it. Tests for all databases come before the documentation, so that the documentation describes something that was seen to work.

**Before task 1:** [PR 6](https://github.com/VincentChuWaiChow/keyloom/pull/6) must be in `main`. A follow-up to PR 6 is planned but not open yet. It is not a prerequisite. If it reaches `main` first, start from it, because it changes `commit_at` in `src/gcp/firestore.rs`, which task 2.2 also edits.

## Tasks

- [x] 1. Return the version token from a write
  - Change `Backend::write` to return `Result<Self::Version>`, and describe the rule for a missing token in its documentation
  - Return the token from `Memory`
  - Keep the signatures of `create` and `replace`
  - _Requirements: 7.2, 8.1, 8.2, 9.1_

- [x] 2. Return the token from the six adapters
  - [x] 2.1 Return the revision that the adapter already creates in `aws/dynamodb.rs`, `gcp/bigtable.rs` and `mongo.rs`
    - Update the `mutate` helper in `tests/failures/dynamodb.rs`, which otherwise no longer compiles
    - _Requirements: 8.1, 8.2, 8.5_
  - [x] 2.2 Return the server's token in `azure/cosmos.rs`, `gcp/firestore.rs` and `oracle/nosql.rs`, and `Storage` when Cosmos DB or Firestore sends none
    - _Requirements: 7.2, 8.1, 8.2, 8.5_
  - [x] 2.3 Read the document after `ABORTED` in `gcp/firestore.rs`, and send the commit again if its condition still holds, up to 5 times in total. Change the tests that expect one request
    - _Requirements: 8.6_
  - [x] 2.4 Call the backend directly in the shared contract test: write, use the returned token for a second write, then check that the first token is rejected
    - _Requirements: 8.1, 8.3_

- [x] 3. Checkpoint: run `cargo test --locked --all-features`, and the contract on all six databases and Floci
  - Stop here if a returned token is not accepted by the next write. The design depends on it.

- [x] 4. Add the methods in `src/lib.rs`
  - [x] 4.1 Add `Error::NotFound` and mark `Error` as `non_exhaustive`. Make the version in `Snapshot` optional, and add `exists` and `was_recently_created`. Reject unsaved snapshots in `replace` and `delete`
    - _Requirements: 1.2, 1.3, 2.4, 2.5, 3.7_
  - [x] 4.2 Add `first_or_fail`, `first_or_new` and `save`
    - _Requirements: 1.1, 1.4, 2.1, 2.2, 2.3, 3.1, 3.2, 3.3, 3.4, 3.5, 3.6_
  - [x] 4.3 Add `first_or_create` and `update_or_create` with the limit of 8 rounds
    - _Requirements: 4.1, 4.2, 4.3, 5.1, 5.2, 5.3, 5.4, 5.5, 5.6, 5.7, 5.8, 5.9, 6.1, 6.2, 6.3, 6.4, 6.5, 7.1, 7.5, 7.7, 8.4_
  - [x] 4.4 Write the documentation of the methods, including the known limits and a change that is safe to repeat
    - _Requirements: 7.3, 7.4, 7.6_

- [x] 5. Test the methods
  - [x] 5.1 Write the scripted backend and run every short sequence of events in `tests/eloquent.rs`, including dropped calls
    - **Properties 1, 2, 5, 6 and 7**
    - _Requirements: 1.4, 3.3, 3.4, 3.6, 5.1, 5.2, 5.3, 5.5, 5.6, 5.7, 6.1, 6.2, 6.3, 6.5, 7.1, 7.5, 7.7_
  - [x] 5.2 Test many tasks at once
    - **Properties 3 and 4**
    - _Requirements: 4.3, 4.4, 5.3_
  - [x] 5.3 Extend the shared contract with the five methods
    - `examples/verify_managed.rs` runs the same contract on real cloud resources. Use only the probe key that the contract logs, and delete the record at the end.
    - _Requirements: 1.1, 1.2, 2.1, 2.2, 2.3, 2.5, 3.1, 3.2, 3.3, 3.5, 3.7, 4.1, 4.2, 5.1, 5.2, 5.4, 5.6, 5.9, 8.3, 9.2_
  - [x] 5.4 Let eight clients call `first_or_create` and `update_or_create` at once on every local database, outside the part that `examples/verify_managed.rs` runs
    - _Requirements: 4.3, 4.4, 5.3, 8.3, 8.6_
  - [x] 5.5 Lose the answer to a write inside `update_or_create` on DynamoDB and Cosmos DB in `tests/failures/`
    - _Requirements: 7.1_
  - [x] 5.6 Accept a write without sending a token, from the scripted Cosmos DB account in `tests/failures/cosmos.rs` and the scripted Firestore server in `tests/failures/gcp.rs`
    - _Requirements: 7.2, 8.2_
  - [x] 5.7 Show that a closure that assigns to a captured variable does not compile, and use an entity without `Clone` or `Default` in the tests
    - _Requirements: 5.8, 8.4_
  - [x] 5.8 Store a record with the previous version on every local database, then read and replace it with the new version, and the other way round. This is a one-time check.
    - _Requirements: 8.5_

- [x] 6. Update the documents
  - [x] 6.1 Edit `docs/Keyloom-Specification.md` as listed in the design
    - _Requirements: 9.4_
  - [x] 6.2 Add a decision record for the retries and for the resend after `ABORTED`, and point to it from ADR-0001 and ADR-0003
    - _Requirements: 9.4_
  - [x] 6.3 Add a section to `README.md`, extend its `Match` type to fit, and correct its paragraph on tokens
    - _Requirements: 7.3, 7.4_
  - [x] 6.4 Record what ran in `VERIFICATION.md`, and nothing that did not
    - _Requirements: 8.3_

- [x] 7. Final checkpoint
  - Run rustfmt, Clippy with warnings denied, the default and all-features tests, the tournament example, and the Docker tests for all six databases and Floci
  - With DynamoDB Local and the Cosmos DB emulator running, also run `cargo test --locked --all-features --test failures -- --include-ignored`. The Docker script did not run these tests at that time.
  - Review the finished diff with independent reviewers and fix what they find
  - Open the pull request, with the three source-level breaks in its description
  - _Requirements: 9.2, 9.3_

## Notes

- Tasks 2.1 and 2.2 can run at the same time. Once task 4 is done, so can 5.1, 5.3 and 5.5. Task 5.2 follows 5.1 because both write `tests/eloquent.rs`, 5.4 follows 5.3 because both write `tests/support/mod.rs`, and 5.6 follows 5.5 because both write `tests/failures/cosmos.rs`.
- The "next" and "later" entries of the feature list are not tasks. Each one that is chosen gets its own spec, or an amendment to this one. The suggested first choice is `update(&key, change)`, because it reuses the loop from task 4.3.
