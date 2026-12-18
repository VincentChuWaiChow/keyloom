# Provider verification record

**18 December 2026 · entity-port 0.1.0 · local compatibility passed · managed verification pending**

13 distinct tests passed in separate invocations. Eight ran without a database service and five exercised local servers. No managed account, credential profile or authorized non-production endpoint was available. This is an engineering test record for the source identified below. It conveys no vendor certification or production approval.

| Managed target | Tested implementation | Local evidence | Managed result |
|---|---|---|---|
| AWS DynamoDB | DynamoDB Local 3.3.2, Rust SDK 1.144.0 | PASS for native and synthetic GSIs at 1 and 8 shards | Unverified |
| Azure Cosmos DB for NoSQL | Microsoft Linux vNext emulator EN20261202, azure_data_cosmos 1.0.0 | PASS for single-item operations with ETag checks | Unverified |
| OCI NoSQL Database Cloud Service | Oracle NoSQL CE 25.3.21, KVLite with HTTP Proxy and Rust SDK 0.1.5 | PASS in on-premises mode | Unverified |
| TencentDB for MongoDB | MongoDB Community 7.0.16, Rust driver 3.11.0 | PASS on standalone MongoDB only | Unverified |

## What passed

The shared contract reads an absent key, races two inserts, and requires one success and one conflict. Two snapshots then race to replace the same item. Exactly one write must win. It verifies the winner, rejects a stale delete and changed identity, deletes the current item and checks that stale tokens cannot overwrite or delete a recreated item. Each test uses a fresh probe ID.

The DynamoDB tests also write 21 matches, move one to a different bracket and check the 20 remaining identities across every shard with two records per page. Separate tests cover key validation, shard mapping, corrupted identity, projection collisions and duplicate events. Hash distribution is a simulation. No capacity or latency targets were assessed.

## Reproducibility and limits

- Input archive SHA-256 is `5642b76cc2feb19f832d4306ccdbb03904f53fccb8c276c45d8aeed8d029bb2f`. The adapter and core files under `src/` are byte-for-byte identical to that archive. The added tests and verification example are part of this bundle only. Rust 1.100.1 on Linux x86-64 was used.
- The Azure emulator ran using the gateway and PostgreSQL extensions from Microsoft's Linux image, with loopback TCP between them, HTTP on localhost and Cosmos binary encoding disabled. The amd64 manifest digest was `sha256:2f6b341767e9fb963c06d104da68b10984b467990abc7a2149d5ae162d19046d`. Docker itself was unavailable. The successful log predates a separately blocked diagnostic involving VM metadata. The SDK can attempt automatic VM metadata discovery during startup. No cloud credentials were supplied.
- Oracle ran with the official [Community Edition release](https://github.com/oracle/nosql/releases/tag/v25.3.21), SHA-256 `3323d8e5616deb9f23f4cfb5b8d440cbe279cf341e22d78139e701dcbd92601e`. The local JVM used `-Dos.name=linux` to skip device detection because the execution environment lacks the Linux block device directory. The database binaries were unchanged. This tests the Oracle SDK through the on-premises HTTP proxy. OCI signing, IAM, service quotas and tenancy routing remain open.
- The Cosmos and Oracle tests ran before the identical shared contract was moved into `tests/support/mod.rs` for reuse by the managed runner. The final suite was compiled and linted. The eight offline checks and three local DynamoDB/MongoDB checks were run again after extraction. Logs in `evidence/` omit temporary workspace paths. Each run filters unrelated tests, so count unique successful test names across logs.
- Local results do not establish cloud authentication, actual TencentDB protocol compatibility, replica consistency, replication or failover semantics, throttling, retry safety after ambiguous commits, or performance under hot-key traffic.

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
cargo test --locked --all-features --test contract -- --ignored --nocapture
cargo clippy --locked --all-targets --all-features -- -D warnings
```

To select one service, put its filter after `--test contract` and before the standalone `--`. Only run a service when its local instance is ready. The first command alone skips the five integration tests.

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
