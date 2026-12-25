# Keyloom 0.1.0 · Verification record

18 December 2026 · Rust 1.100.1 · Linux x86-64

**12 of 13 contract tests passed on the renamed build. One was omitted.** The Rust example in the specification also passed as a separate, temporary smoke test. Formatting, Clippy with warnings denied, and a byte comparison of the tournament output passed. No managed service was tested.

| Coverage | Result for Keyloom |
|---|---|
| In-process checks | 8 passed with all features. The default feature run passed its 7 overlapping tests. |
| DynamoDB Local 3.3.2 | Both native and synthetic GSI tests passed at 1 and 8 logical shards. |
| MongoDB 7.0.16 | Passed on standalone MongoDB. TencentDB was unavailable. |
| Oracle NoSQL CE 25.3.21 | Passed via KVLite and HTTP Proxy. The first temporary volume failed the server's disk-space check. The rerun used a larger workspace volume. |
| Cosmos DB for NoSQL | Adapter and test compiled. The vNext emulator pass belongs to the previous build. The SDK's automatic VM metadata lookup triggered a review block during an earlier diagnostic, so the emulator was excluded from this rerun. |
| Managed runner | Compiled. Missing settings for each of the four providers caused a nonzero exit. |

## Docker development bundle

The new [Compose definition](compose.yaml) starts only local services. See [local development](docs/Local-Development.md) for the commands and [ADR-0002](docs/Keyloom-ADR-0002.md) for the rationale. The Rust library and dependency versions are unchanged. The contract test now imports the Entity trait only inside the DynamoDB module so single-provider builds avoid an unused import.

| Verification step | Outcome |
|---|---|
| Official Docker Compose CLI 5.8.1 | Parsed the model and rendered each service. Confirmed one IPv4 loopback mapping per service and four matching registry index digests. |
| Helper | Bash syntax passed. Simulated Docker and Cargo commands checked single-service selection, all services, invalid arguments, startup failure and test exit propagation. |
| Feature selection | Compiled each mode and enumerated the ignored tests. The combined feature set selects five integration tests. |
| Host integration | 12 passing checks across in-process code, DynamoDB Local, MongoDB and Oracle NoSQL CE, without Docker. |
| Docker runtime | Unverified. The workspace lacked an accessible Docker daemon. No container launch, in-container readiness probe or full Compose test run was possible. |
| Cosmos and managed services | No new service run. The previous evidence and its limitations still apply. |

See [the recorded checks](evidence/compose-checks.json) and [host test results](evidence/host-development.txt). For a full Docker acceptance run on a clean local engine execute `bash scripts/test-local.sh`, confirm 13 passing tests with zero ignored and check `docker compose ps` for four healthy services.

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

## How to interpret the evidence

The [baseline record](evidence/baseline/VERIFICATION.md) and its logs are preserved verbatim. Its historical checksum list applies to the input package, not the renamed files. The new root checksum manifest covers this bundle. The source modules under `src/` match the input byte for byte. The Cargo package, imports, local MongoDB test database and documentation now use Keyloom. The existing verification environment names and target prefix have been retained.

Input verification archive SHA-256 is `6635e97c9c53017b0e816ff7e55be3f2e76d0774dff042a0eeb7766b3b0d2006`. The new [results](evidence/results.json) distinguish the fresh run from historical evidence. Paths to temporary build directories have been removed from the new logs.

## Run the local tests

Use the versions above or document replacements. Start disposable services on loopback. The local tests create and remove temporary resources on successful completion. Inspect the test instance for leftovers after any interruption.

| Service | Local setup | Test filter |
|---|---|---|
| DynamoDB Local | In-memory shared database on 18000, version 3.3.0 or newer | `aws::` |
| MongoDB | Standalone on 27018 | `mongo_contract` |
| Azure Cosmos DB | [Linux vNext emulator](https://learn.microsoft.com/en-us/azure/cosmos-db/emulator-linux), HTTP on localhost:8081 with the documented emulator key | `cosmos_local_contract` |
| Oracle | KVLite with its HTTP proxy in local unsecured mode at 127.0.0.1:18081 | `oracle_local_contract` |

```sh
cargo test --locked --all-features
cargo test --locked --all-features --test contract -- --ignored --nocapture --skip cosmos_local
cargo clippy --locked --all-targets --all-features -- -D warnings
```

The second command reproduces the four integration tests run on the renamed build. On an appropriate emulator runner, remove the skip flag for all five. To select one service, put its filter after `--test contract` and before the standalone `--`. Only run a service when its local instance is ready. The first command alone skips the five integration tests.

## Managed verification runner

The opt-in example reuses the single-item contract. It never issues table or database provisioning or drop commands. Only use a dedicated disposable target, pre-created with the schema in the README. MongoDB can implicitly create a missing collection on the first insert. Scope the test identity to the intended resource. Run on a trusted runner that can reach the target. Supply sensitive settings via a secret store and avoid shell tracing.

Each command requires `EP_TEST_RESOURCE` and a matching `EP_CONFIRM` value. The resource must start with `ep_test_` and contain only letters, digits and underscores. The prefix reduces mistakes and cannot identify which account is in use. Verify the account, provider, environment, region and resource against your infrastructure inventory before running.

| Argument | Resource | Additional environment variables |
|---|---|---|
| `aws` | Dedicated DynamoDB table with pk and id as string keys | AWS_REGION, AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY, AWS_SESSION_TOKEN from a temporary session |
| `azure` | Container partitioned on /pk in an isolated public Azure test account | EP_AZURE_ACCOUNT, EP_AZURE_KEY, EP_AZURE_REGION, EP_DATABASE. Key authentication must be available. Do not enable it on an existing restricted account for this test. |
| `oci` | Oracle NoSQL table with shard key pk and second primary-key field id | EP_OCI_REGION, EP_OCI_CONFIG as an absolute mounted path, EP_OCI_PROFILE, EP_OCI_COMPARTMENT |
| `tencent` | TencentDB collection using _id for identity | EP_DATABASE and EP_MONGO_URI with verified TLS, appropriate CA and driver options for that cluster. The runner requests majority acknowledgement. The URI must be independently confirmed as TencentDB. |

Example for an existing AWS test table after injecting the temporary session variables

```sh
EP_TEST_RESOURCE=ep_test_matches EP_CONFIRM=aws/ep_test_matches \
  cargo run --locked --features managed --example verify_managed -- aws
```

Change the provider in both positions for the other rows. The runner emits a unique probe ID and removes that record on success. A failure or 120-second timeout can leave the record behind. Investigate only the logged probe ID before cleanup. An unset required variable yields a nonzero exit. All four missing-configuration paths were tested. No positive live run took place.

A successful result only covers the selected endpoint's single-item behavior. Record the vetted target identity, engine version, region, client settings, source digest, time and exit status. Separately validate real GSI propagation, managed failover, security controls, load and fault recovery against your workload's acceptance criteria before production release.
