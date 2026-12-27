# Keyloom local development

Run the databases in Docker and Rust on the host. Use synthetic data. These endpoints are for a trusted workstation and expose local test protocols without production authentication.

## Start with a single adapter

From the directory containing `Cargo.toml`, use Docker Desktop with Linux containers or a local Docker Engine with the Compose plugin. Check `docker compose up --help` for `--wait` and `--wait-timeout`. Install the Rust prerequisites in the [README](../README.md). On Windows, use a WSL2 shell with Docker integration for the helper.

```sh
bash scripts/test-local.sh dynamodb
```

The helper validates Compose, starts the selected service, waits up to 240 seconds for health, then runs the contract tests, the table of difficult values in `tests/values/` and the failure tests in `tests/failures/`, including those that need the service. It returns a failing exit status if startup or testing fails. It leaves services running for debugging. No cloud account, credentials file or environment setup is required. The first run downloads images and Cargo dependencies.

| Helper argument | Docker image and role | Host endpoint | Cargo feature |
|---|---|---|---|
| `dynamodb` | [DynamoDB Local 3.3.2](https://hub.docker.com/r/amazon/dynamodb-local/tags) | `http://127.0.0.1:18000` | `dynamodb` |
| `cosmos` | [Cosmos DB for NoSQL Linux vNext emulator](https://learn.microsoft.com/en-us/azure/cosmos-db/emulator-linux) | `http://localhost:8081` | `cosmos-emulator` |
| `firestore` | [Google's Firestore emulator](https://docs.cloud.google.com/firestore/native/docs/emulator) | `http://127.0.0.1:18082` | `firestore` |
| `bigtable` | [Google's Bigtable emulator](https://docs.cloud.google.com/bigtable/docs/emulator) | `http://127.0.0.1:18086` | `bigtable-emulator` |
| `oracle` | [Oracle NoSQL Community Edition](https://github.com/oracle/docker-images/tree/main/NoSQL), KVLite plus HTTP Proxy | `http://127.0.0.1:18081` | `oracle` |
| `mongo` | [MongoDB Community 7.0.16](https://hub.docker.com/_/mongo), MongoDB protocol checks | `mongodb://127.0.0.1:27018/?directConnection=true` | `mongo` |
| `all` or no argument | All six services | All six endpoints | The six features above |
| `floci` | [Floci](https://floci.io) emulators for AWS, Azure, Google Cloud (Firestore only) and OCI, from [compose.floci.yaml](../compose.floci.yaml) | `http://127.0.0.1:4566`, `http://localhost:4577`, `http://127.0.0.1:4588`, `http://127.0.0.1:4599` | `dynamodb`, `cosmos-emulator`, `firestore`, `oracle` |

For the whole suite, use the following command.

```sh
bash scripts/test-local.sh
```

The `floci` argument runs the DynamoDB, Cosmos, Firestore and Oracle contracts against Floci in a separate Compose project, so it can run beside the vendor services. It sets `KEYLOOM_TEST_TARGET=floci` for the tests and leaves out the failure tests and the table of values. Every other argument uses the vendor images. Remove the Floci containers with `docker compose -f compose.floci.yaml down --volumes`.

When starting one service, Compose leaves any previously started services running. Run `docker compose ps --all` to inspect them.

## Use Compose directly

If you already have a host development workflow, start the services you need. The following commands exercise two adapters on the same host.

```sh
docker compose up --detach --wait --wait-timeout 240 dynamodb mongo
cargo test --locked --features dynamodb,mongo --test contract --test values --test failures -- --include-ignored
```

For all six services without Bash, including from PowerShell, run these commands from the project root.

```sh
docker compose up --detach --wait --wait-timeout 240
cargo test --locked --features dynamodb,cosmos-emulator,firestore,bigtable-emulator,oracle,mongo --test contract --test values --test failures -- --include-ignored
```

Regular `cargo test` skips the service tests. It runs the table of values in memory, also alone with `cargo test --locked --test values`. `cargo test --locked --test mapping` checks table names and the choice of a service, always in memory. The contract tests open a mapped entity on each database. The integration tests create randomized temporary tables, a database or a collection and clean them up on success. Starting Compose alone creates no application schema. The [contract tests](../tests/contract.rs) show how to configure each SDK, including the local AWS credentials, the documented public Cosmos emulator key, Oracle on-premises mode, a direct MongoDB connection and anonymous credentials for the Google emulators.

## Inspect, stop and reset

```sh
docker compose ps --all
docker compose logs --tail 80 oracle
docker compose stop
docker compose up --detach --wait --wait-timeout 240
```

Use `docker compose down` to remove the containers and project network. Use `docker compose down --volumes` only to discard the stack's disposable volumes as well. DynamoDB, Firestore and Bigtable run in memory and lose their data when stopped. The other databases can keep state across stop and start. No service promises persistence after container removal. Avoid sharing this stack with another checkout running concurrent tests on the same ports.

## Diagnose startup

| Symptom | What to check |
|---|---|
| Address in use | Free the loopback port before starting. Changes to a mapping also require matching changes in the Rust tests. |
| DynamoDB returns HTTP 400 at the root | An unsigned GET is expected to return `MissingAuthenticationToken`. The health check verifies that response. Use the SDK for signed requests. |
| Cosmos is still starting | Inspect `docker compose logs --tail 80 cosmos`. The health check polls the internal ready endpoint. Keep HTTP for this emulator. The SDK sends a binary form of JSON by default. The contract and failure tests turn it off, and the table of values runs with both forms. On startup the Azure SDK looks for VM metadata at the link-local address 169.254.169.254. `.cargo/config.toml` turns that request off for Cargo commands run inside this repository. Set `COSMOS_DISABLE_IMDS=1` for a test binary started another way. |
| Firestore or Bigtable is unhealthy | Inspect the service log. Both run from one Google image of about 450 MB, so the first start waits for that download. The Bigtable emulator only answers gRPC, so a browser or a plain `curl` shows nothing useful. |
| Oracle is unhealthy | Verify free disk space in Docker's Linux VM and inspect its logs. Readiness requires a listening proxy and a successful KVLite ping. The Rust client connects only to the proxy. |
| MongoDB exits immediately | Inspect the container log for CPU or storage errors. MongoDB is a standalone instance. TencentDB routing, failover and authentication require separate tests. |
| Requests to 127.0.0.1 fail although the service is healthy | If `HTTP_PROXY` is set, add `localhost,127.0.0.1` to `NO_PROXY`. Some SDKs otherwise send local requests to the proxy. |
| A service times out | Check the container logs and Docker resource allocation. Start one service to isolate the cause. Run the helper again after the service is healthy. |

All image references in [compose.yaml](../compose.yaml) include immutable index digests. Tags are labels for maintainers. To update a version, verify the registry index and supported CPU platforms, replace its tag and digest together, then run the corresponding service contract before changing the recorded evidence. Never mount cloud credentials into this stack.
