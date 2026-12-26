# Keyloom 0.1.0 · Verification record

18 December 2026 · Docker acceptance added 25 December 2026 · Rust 1.100.1 · Linux x86-64

**All 20 contract tests passed against the six Docker services on 25 December 2026, with none ignored.** See [Provider layout and Google Cloud](#provider-layout-and-google-cloud). An earlier run that day, before Google Cloud was added, passed all 13 on four services. The host run on 18 December passed 12 of 13 and omitted Cosmos. The Rust example in the specification also passed as a separate, temporary smoke test. Formatting, Clippy with warnings denied, and a byte comparison of the tournament output passed. No managed service was tested.

The table below records the 18 December host run, without Docker.

| Coverage | Result for Keyloom |
|---|---|
| In-process checks | 8 passed with all features. The default feature run passed its 7 overlapping tests. |
| DynamoDB Local 3.3.2 | Both native and synthetic GSI tests passed at 1 and 8 logical shards. |
| MongoDB 7.0.16 | Passed on standalone MongoDB. TencentDB was unavailable. |
| Oracle NoSQL CE 25.3.21 | Passed via KVLite and HTTP Proxy. The first temporary volume failed the server's disk-space check. The rerun used a larger workspace volume. |
| Cosmos DB for NoSQL | Adapter and test compiled. The vNext emulator pass belongs to the previous build. The SDK's automatic VM metadata lookup triggered a review block during an earlier diagnostic, so the emulator was excluded from this rerun. The Docker acceptance run below has since covered it. |
| Managed runner | Compiled. Missing settings for each of the four providers caused a nonzero exit. |

## Docker acceptance run

[Run 51814294741](https://github.com/VincentChuWaiChow/keyloom/actions/runs/51814294741) on 25 December 2026 executed `scripts/test-local.sh` for commit `6dbcaf2` on a GitHub-hosted `ubuntu-24.04` x86-64 runner with rustc 1.100.1. Each job pulled its images by digest.

| Helper argument | Contract test result | Healthy services | Evidence |
|---|---|---|---|
| `dynamodb` | 10 passed, 0 failed, 0 ignored | 1 of 1 | [job log](https://github.com/VincentChuWaiChow/keyloom/actions/runs/51814294741/job/160186243587) |
| `mongo` | 8 passed, 0 failed, 0 ignored | 1 of 1 | [job log](https://github.com/VincentChuWaiChow/keyloom/actions/runs/51814294741/job/160186243579) |
| `oracle` | 8 passed, 0 failed, 0 ignored | 1 of 1 | [job log](https://github.com/VincentChuWaiChow/keyloom/actions/runs/51814294741/job/160186243426) |
| `cosmos` | 8 passed, 0 failed, 0 ignored | 1 of 1 | [job log](https://github.com/VincentChuWaiChow/keyloom/actions/runs/51814294741/job/160186243208) |
| none, all four together | 13 passed, 0 failed, 0 ignored | 4 of 4 | [job log](https://github.com/VincentChuWaiChow/keyloom/actions/runs/51814294741/job/160186243466) |
| `floci` | 12 passed, 0 failed, 0 ignored | 3 of 3 | [job log](https://github.com/VincentChuWaiChow/keyloom/actions/runs/51814294741/job/160186243673) |

Eight of the 13 tests need no database, and five are integration tests. A run without the `dynamodb` feature has seven of the former. The [recorded results](evidence/docker-acceptance.json) name every test and image digest. The [test output](evidence/docker-acceptance/) is kept in the repository because GitHub deletes job logs after a retention period.

As a control, the same 13 tests were built and run on a development machine with no database started. All five integration tests failed and the eight in-process tests passed, so the integration tests cannot pass without their databases. See the [control output](evidence/docker-acceptance/services-stopped.txt).

This run shows that the adapters meet the single-item contract on these local images. It says nothing about managed cloud services, failover or load. All seven image indexes list arm64, but only x86-64 was run.

The tests hold no cloud credentials and every database endpoint is a loopback address. One request left loopback: at startup the Azure SDK asked the link-local address 169.254.169.254 for VM metadata. It requests no token, and it falls back to a generated ID when nothing answers. GitHub's runners are cloud machines, so the address may answer there. `.cargo/config.toml` has since turned this request off.

### Floci

[Floci](https://floci.io) provides independent reimplementations of cloud APIs. `scripts/test-local.sh floci` runs the DynamoDB, Cosmos, Firestore and Oracle contracts against the images in [compose.floci.yaml](compose.floci.yaml). Oracle uses the SDK's Cloudsim mode there, because Floci emulates the cloud API and the vendor container serves the on-premises one. Floci has no Tencent equivalent and does not implement Bigtable data calls, so MongoDB and Bigtable have no Floci run. A Floci pass is a second opinion on the adapter's request handling. It is weaker evidence than the vendor's own image and is no evidence for the managed service.

## Provider layout and Google Cloud

[Run 51822992510](https://github.com/VincentChuWaiChow/keyloom/actions/runs/51822992510) on 25 December 2026 repeated the Docker acceptance run for commit `2efa0aa`, after the adapters moved to provider modules and Firestore and Bigtable were added. It used the same kind of runner and rustc 1.100.1. The Compose files at that commit pin every image by digest.

| Helper argument | Contract test result | Healthy services | Evidence |
|---|---|---|---|
| `dynamodb` | 11 passed, 0 failed, 0 ignored | 1 of 1 | [job log](https://github.com/VincentChuWaiChow/keyloom/actions/runs/51822992510/job/160214037196) |
| `cosmos` | 9 passed, 0 failed, 0 ignored | 1 of 1 | [job log](https://github.com/VincentChuWaiChow/keyloom/actions/runs/51822992510/job/160214037202) |
| `firestore` | 11 passed, 0 failed, 0 ignored | 1 of 1 | [job log](https://github.com/VincentChuWaiChow/keyloom/actions/runs/51822992510/job/160214036910) |
| `bigtable` | 11 passed, 0 failed, 0 ignored | 1 of 1 | [job log](https://github.com/VincentChuWaiChow/keyloom/actions/runs/51822992510/job/160214037185) |
| `oracle` | 9 passed, 0 failed, 0 ignored | 1 of 1 | [job log](https://github.com/VincentChuWaiChow/keyloom/actions/runs/51822992510/job/160214037172) |
| `mongo` | 9 passed, 0 failed, 0 ignored | 1 of 1 | [job log](https://github.com/VincentChuWaiChow/keyloom/actions/runs/51822992510/job/160214037119) |
| none, all six together | 20 passed, 0 failed, 0 ignored | 6 of 6 | [job log](https://github.com/VincentChuWaiChow/keyloom/actions/runs/51822992510/job/160214037311) |
| `floci` | 16 passed, 0 failed, 0 ignored | 4 of 4 | [job log](https://github.com/VincentChuWaiChow/keyloom/actions/runs/51822992510/job/160214037219) |

Eleven of the 20 tests need no database, and nine are integration tests. Firestore and Bigtable ran on Google's own emulators from `google-cloud-cli:596.0.2-emulators`. Firestore also ran on Floci 0.16.0.

The [CI run](https://github.com/VincentChuWaiChow/keyloom/actions/runs/51822992533) for the same commit passed. It lints each of the nine features that enable part of an SDK alone.

No managed Google Cloud service was contacted. The Bigtable emulator ignores app profiles. Neither emulator reproduces permissions, quotas, production contention or failover. Two cases that no emulator produces were tested against a small server inside the test: a Bigtable row split over several messages, and a Firestore failure that uses the code of a stale token. Which code managed Firestore returns when a guarded document is missing is unknown. The adapter accepts both candidates.

## Docker development bundle

The new [Compose definition](compose.yaml) starts only local services. See [local development](docs/Local-Development.md) for the commands and [ADR-0002](docs/Keyloom-ADR-0002.md) for the rationale. The Rust library and dependency versions are unchanged. The contract test now imports the Entity trait only inside the DynamoDB module so single-provider builds avoid an unused import.

| Verification step | Outcome |
|---|---|
| Official Docker Compose CLI 5.8.1 | Parsed the model and rendered each service. Confirmed one IPv4 loopback mapping per service and four matching registry index digests. |
| Helper | Bash syntax passed. Simulated Docker and Cargo commands checked single-service selection, all services, invalid arguments, startup failure and test exit propagation. |
| Feature selection | Compiled each mode and enumerated the ignored tests. The combined feature set selects five integration tests. |
| Host integration | 12 passing checks across in-process code, DynamoDB Local, MongoDB and Oracle NoSQL CE, without Docker. |
| Docker runtime | Not run on 18 December, because the workspace had no accessible Docker daemon. Passed on 25 December, see [Docker acceptance run](#docker-acceptance-run). |
| Cosmos and managed services | No service run on 18 December. Cosmos passed in the Docker acceptance run. Managed services remain untested. |

See [the recorded checks](evidence/compose-checks.json) and [host test results](evidence/host-development.txt). To repeat the Docker acceptance run on a clean local engine, execute `bash scripts/test-local.sh`, confirm that no test failed or was ignored and check `docker compose ps` for six healthy services.

## Continuous integration

25 December 2026 · Rust 1.100.1 · GitHub-hosted Ubuntu 24.04 · [Run 51818028006](https://github.com/VincentChuWaiChow/keyloom/actions/runs/51818028006) on commit `d8954d9`

The [CI workflow](.github/workflows/ci.yml) runs on every pull request and every push to `main`. All nine jobs passed in the run recorded here.

| Check | Result |
|---|---|
| `cargo fmt --all --check` | Passed. |
| `cargo test --locked` | 7 passed. |
| `cargo test --locked --all-features` | 8 passed. The five integration tests that need local databases were ignored. |
| `cargo clippy --locked --all-targets --all-features -- -D warnings` | Passed. |
| The same Clippy command with default features | Passed. |
| The same Clippy command with only `dynamodb`, `cosmos`, `oracle`, `mongo`, `emulator` or `managed` enabled | Passed for each of the six. |
| Tournament example | Output identical to `routing-results.txt`. |

CI starts no database and contacts no managed service. The integration results in the other sections come from separate runs.

## Failure semantics

25 December 2026 · Rust 1.100.1 · Linux x86-64 · DynamoDB, Cosmos DB, Oracle NoSQL and MongoDB from [compose.yaml](compose.yaml)

`tests/failures/` covers KL-06 for every adapter. 56 tests need no database and 5 ignored tests need the local engines. All 61 passed. With the logic from before each fix put back into the adapters, 18 of them fail.

| Finding on the previous adapters | Seen on | Result now |
|---|---|---|
| DynamoDB: a committed create, replace or delete whose response was lost came back as `Conflict`, because the SDK resent it | DynamoDB Local | `Storage` |
| Cosmos DB: the same | vNext emulator | `Storage` |
| Cosmos DB: replace and delete in a deleted container came back as `Conflict` | vNext emulator | `Storage` |
| Cosmos DB: a record with the id `.` or `..` could be created but not read. With `..`, `Backend::write` accepted a stale version and `Backend::remove` deleted the whole container | vNext emulator | Both ids work like any other. A record that the previous adapter stored under such an id now reads as absent, and a create adds a second one. Find old records with a query on `c.id` and store them again |
| Oracle NoSQL: a row without a value read as absent. A row, or the answer to a write, with an empty version gave a snapshot whose next replace and delete were unconditional | Scripted replies only | `Corrupt` for the row, `Storage` for the write |
| Cosmos DB: a record, or the answer to a write, with an empty ETag gave such a snapshot too. Over Gateway 2.0 the driver leaves out the condition | Scripted replies only | The same |
| Firestore: a replace or delete that was rejected during a brief outage came back as `Conflict`, although the caller's version was still current | Scripted replies only | `Storage` |

The tests contact only loopback addresses. If `HTTP_PROXY` is set, `NO_PROXY` must include `localhost` and `127.0.0.1`. The 56 tests that need no database also passed in a network namespace that has only a loopback interface. Denied access, throttling and server errors are scripted replies. No managed service was tested.

```sh
cargo test --locked --all-features --test failures
cargo test --locked --all-features --test failures -- --include-ignored
```

## Eloquent-style methods

25 December 2026 · Rust 1.100.1 · Linux x86-64 · the images pinned in [compose.yaml](compose.yaml) and [compose.floci.yaml](compose.floci.yaml)

These runs cover KL-13, the version that `Backend::write` returns, and how the Firestore adapter handles `ABORTED`.

| Check | Result |
|---|---|
| `bash scripts/test-local.sh`, all six databases | 18 contract tests and the 61 tests under [Failure semantics](#failure-semantics) passed, none ignored. Each contract calls the five methods, then lets eight clients use `first_or_create` and `update_or_create` on one key at the same time. |
| `bash scripts/test-local.sh floci` | 15 contract tests passed, none ignored. |
| `tests/eloquent.rs`, no database | 7 passed. One test runs every sequence of five events around a call, such as a lost answer or a write by another client. |
| `cargo test --locked`, default features | Passed, including both documentation tests. |
| Records written by commit `da2ad5f` and by this version | On each of the six databases, both versions read, replaced and deleted each other's record, and rejected each other's stale tokens. A separate program checked this once. It is not in the repository. |

Not tested: any managed service, a Cosmos DB partition split, merge or migration, and how long managed Firestore takes to abort a commit.

## Marshalling

26 December 2026 · Rust 1.100.1 · Linux x86-64 · the images pinned in [compose.yaml](compose.yaml) and [compose.floci.yaml](compose.floci.yaml)

These runs cover KL-14 and what KL-02 and KL-06 say about keys and values.

| Check | Result |
|---|---|
| `bash scripts/test-local.sh`, all six databases | 19 contract tests, the 61 tests under [Failure semantics](#failure-semantics) and 17 tests in `tests/values/` passed, none ignored. |
| The table of difficult values in `tests/values/` | 170 to 172 rows, on every database, with Cosmos DB in text form and in the default binary form. Each row states whether the value is refused, and with which path, or what it reads back as. Every accepted record is replaced unchanged after the read. |
| Key length on Oracle NoSQL | 64 bytes are accepted and 65 refused with the default limits. A longer key works with a higher limit, and such a record can be read and deleted with the default limits. |
| Both GitHub workflows, run on this machine | Every step passed, with each adapter alone, with all of them and with Floci. |
| Random records, read by commit `79eb756` and by this version, without a database | About a million per kind of build, with and without `serde_json/arbitrary_precision`. The new version read every record that the old one could read, apart from the exceptions in the design. The programs are not in the repository. |
| Common types from serde_with, chrono, uuid, rust_decimal, indexmap and others | About 160 types, each alone and inside other types. No value that read back equal was refused, apart from the [newly refused values](.kiro/specs/entity-mapping/design.md#newly-refused-values) in the design. |

The independent reviews found defects that the table did not show at first, such as a field that got lost without an error and a crafted text that took 44 seconds to compare. Each has a test or was measured again. In a copy, 37 mistakes were then planted one at a time in the code that compares the original with the decoded entity, and the tests noticed every one.

Not tested: any managed service. The size of a record and the length of an Oracle key come from the documentation of the providers, and Community Edition does not enforce the key limit.

## Mapping

26 December 2026 · Rust 1.100.1 · Linux x86-64 · the images pinned in [compose.yaml](compose.yaml) and [compose.floci.yaml](compose.floci.yaml)

These runs cover KL-15.

| Check | Result |
|---|---|
| `cargo test`, without a database | The 10 tests in `tests/mapping.rs` passed, and the 9 pairs of documentation tests that show what must not compile. |
| `bash scripts/test-local.sh`, all six databases | 20 contract tests, 62 failure tests and 17 tests in `tests/values/` passed, none ignored. The contract test of each database also runs through its `Database`, typed and as a `DynRepository`. |
| Both GitHub workflows, run on this machine | Every step passed, with each adapter alone, with all of them and with Floci. |
| `tests/mapping.rs` and `tests/values/` with `serde_json/arbitrary_precision`, without a database | 10 and 9 tests passed. |
| Unusual table names, sent to the local MongoDB and the Cosmos DB emulator | The Cosmos DB SDK dropped a tab or a line break from the name and opened another container. Keyloom now refuses such a name. MongoDB refused a leading dot, which its documentation does not list. |

Independent reviews planted about 200 mistakes in copies of the code, one at a time. The tests missed some of them at first, such as a dropped Bigtable app profile. Each has a test now, apart from a rule that would refuse any white space at the end of a Cosmos DB name instead of only a space.

Not tested: any managed service. The other naming rules come from the documentation of the providers.

## Typed attributes on DynamoDB

26 December 2026 · Rust 1.100.1 · Linux x86-64 · the images pinned in [compose.yaml](compose.yaml) and [compose.floci.yaml](compose.floci.yaml)

These runs cover the typed attributes of KL-14.

| Check | Result |
|---|---|
| `bash scripts/test-local.sh`, all six databases | 21 contract tests, 63 failure tests and 24 tests in `tests/values/` passed, none ignored. DynamoDB runs the shared contract and the table of difficult values with both forms, and reads the rows of one form through the other marker. |
| Both GitHub workflows, run on this machine | Every step passed, with each adapter alone, with all of them and with Floci. |
| All tests of a build with `dynamodb` and `serde_json/arbitrary_precision`, on DynamoDB Local | Passed, none ignored. |
| The commit that only reads the new form, alone | Formatting, Clippy and the tests that need no database passed. |
| About 4,000 random records of difficult shapes on DynamoDB Local, in a build with `dynamodb` and `mongo` | Each could be read several times with the same result, and replaced. |

An independent review found one real defect. The SDK hands out the entries of a map in random order, and the MongoDB driver makes `serde_json` keep that order. In a build with both, some records could be read only sometimes. The entries are now sorted first, and a test notices if they are not.

The reviews also planted about 130 mistakes in copies of the code, one at a time. The tests missed some of them at first, and each of those that matter has a test now.

Not tested: the managed DynamoDB. AWS describes the size of a number only as approximate, so the count of KL-14 is confirmed for DynamoDB Local 3.3.2 only.

## How to interpret the evidence

The [baseline record](evidence/baseline/VERIFICATION.md) and its logs are preserved verbatim. Its historical checksum list applies to the input package, not the renamed files. The repository has no root checksum manifest, because Git already tracks every file. [scripts/release-checksums.sh](scripts/release-checksums.sh) generates one for a release. On 18 December the source modules under `src/` matched the input byte for byte. They have moved and changed since. The Cargo package, imports, local MongoDB test database and documentation now use Keyloom. The existing verification environment names and target prefix have been retained.

Input verification archive SHA-256 is `6635e97c9c53017b0e816ff7e55be3f2e76d0774dff042a0eeb7766b3b0d2006`. The new [results](evidence/results.json) distinguish the fresh run from historical evidence. Paths to temporary build directories have been removed from the new logs.

## Run the local tests

Use the versions above or document replacements. Start disposable services on loopback. The local tests create and remove temporary resources on successful completion. Inspect the test instance for leftovers after any interruption.

| Service | Local setup | Test filter |
|---|---|---|
| DynamoDB Local | In-memory shared database on 18000, version 3.3.0 or newer | `aws:: dynamodb::` |
| MongoDB | Standalone on 27018 | `mongo` |
| Azure Cosmos DB | [Linux vNext emulator](https://learn.microsoft.com/en-us/azure/cosmos-db/emulator-linux), HTTP on localhost:8081 with the documented emulator key | `cosmos` |
| Firestore | Google's emulator from [compose.yaml](compose.yaml) on 18082 | `firestore::` |
| Bigtable | Google's emulator from [compose.yaml](compose.yaml) on 18086 | `bigtable::` |
| Oracle | KVLite with its HTTP proxy in local unsecured mode at 127.0.0.1:18081 | `oracle` |

```sh
cargo test --locked --all-features
cargo test --locked --all-features --test contract --test failures --test values -- --ignored --nocapture --skip cosmos
cargo clippy --locked --all-targets --all-features -- -D warnings
```

The second command runs every integration test except Cosmos. On an appropriate emulator runner, remove the skip flag. To select one service, add its filter at the end. Only run a service when its local instance is ready. The first command alone skips the integration tests.

## Managed verification runner

The opt-in example reuses the single-item contract. It never issues table or database provisioning or drop commands. Only use a dedicated disposable target, pre-created with the schema in the README. MongoDB can implicitly create a missing collection on the first insert. Scope the test identity to the intended resource. Run on a trusted runner that can reach the target. Supply sensitive settings via a secret store and avoid shell tracing.

Each command requires `EP_TEST_RESOURCE` and a matching `EP_CONFIRM` value. The resource must start with `ep_test_` and contain only letters, digits and underscores. The prefix reduces mistakes and cannot identify which account is in use. Verify the account, provider, environment, region and resource against your infrastructure inventory before running.

| Argument | Resource | Additional environment variables |
|---|---|---|
| `aws` | Dedicated DynamoDB table with pk and id as string keys | AWS_REGION, AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY, AWS_SESSION_TOKEN from a temporary session |
| `azure` | Container partitioned on /pk in an isolated public Azure test account | EP_AZURE_ACCOUNT, EP_AZURE_KEY, EP_AZURE_REGION, EP_DATABASE. Key authentication must be available. Do not enable it on an existing restricted account for this test. |
| `gcp-firestore` | Firestore collection in a Native mode database | GOOGLE_APPLICATION_CREDENTIALS, EP_GCP_PROJECT and EP_DATABASE, for example `(default)` |
| `gcp-bigtable` | Bigtable table with one column family | GOOGLE_APPLICATION_CREDENTIALS, EP_GCP_PROJECT, EP_GCP_INSTANCE, EP_GCP_FAMILY and EP_GCP_APP_PROFILE. The profile needs single-cluster routing and single-row transactions. The runner stops if BIGTABLE_EMULATOR_HOST is set. |
| `oci` | Oracle NoSQL table with shard key pk and second primary-key field id | EP_OCI_REGION, EP_OCI_CONFIG as an absolute mounted path, EP_OCI_PROFILE, EP_OCI_COMPARTMENT |
| `tencent` | TencentDB collection using _id for identity | EP_DATABASE and EP_MONGO_URI with verified TLS, appropriate CA and driver options for that cluster. The runner requests majority acknowledgement. The URI must be independently confirmed as TencentDB. |

Example for an existing AWS test table after injecting the temporary session variables

```sh
EP_TEST_RESOURCE=ep_test_matches EP_CONFIRM=aws/ep_test_matches \
  cargo run --locked --features managed --example verify_managed -- aws
```

Change the provider in both positions for the other rows. The runner emits a unique probe ID. It writes records with that partition key and the ids `MATCH`, `.` and `..`, and removes them on success. A failure or 120-second timeout can leave them behind. Investigate only the logged probe ID before cleanup. An unset required variable yields a nonzero exit. All six missing-configuration paths were tested. No positive live run took place.

A successful result only covers the selected endpoint's single-item behavior. Record the vetted target identity, engine version, region, client settings, source digest, time and exit status. Separately validate real GSI propagation, managed failover, security controls, load and fault recovery against your workload's acceptance criteria before production release.
