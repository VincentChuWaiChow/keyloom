# ADR-0002 · Run local databases with Docker Compose

**18 December 2026 · Implemented for development · End-to-end Docker run passed 25 December 2026**

## Context

The Rust contract suite already connects to four loopback addresses. Requiring every contributor to install Java, configure a database proxy and manage four processes makes local runs hard to reproduce. Developers working on one adapter also need a way to avoid the cost of starting the other three.

## Decision

Use four independent, digest-pinned services in one Compose project. Run Cargo on the host. Keep the existing endpoints and database features. A small Bash helper starts one service or the full set and runs the same contract target as a manual invocation.

Bind published ports to IPv4 loopback only. Use disposable data. Check service readiness before testing. Keep the Azure health endpoint, Oracle administrative interfaces and storage node ports internal. No service requires cloud credentials. The separate managed runner remains opt-in.

## Evidence

On 25 December 2026 each service passed its contract tests on its own, and all four passed together with 13 tests, none ignored and four healthy services. See the [run](https://github.com/VincentChuWaiChow/keyloom/actions/runs/51814294741) and the [verification record](../VERIFICATION.md#docker-acceptance-run). The `Docker acceptance` workflow repeats this on pull requests that change the code, tests, images or helper.

[ADR-0003](Keyloom-ADR-0003.md) later added Firestore and Bigtable, which brings the stack to six services.

A second Compose file adds [Floci](https://floci.io) emulators for AWS, Azure, Google Cloud and OCI. They are opt-in and do not replace the vendor images, because an independent reimplementation is weaker evidence than the vendor's own local build.

## Alternatives and consequences

| Approach | Trade-off |
|---|---|
| Native database installations | Useful for debugging, but setup depends on OS packages and local paths. Existing manual tests remain usable. |
| Put Cargo inside another container | Would require a Rust build image, cache policy and service-name endpoint configuration. It adds no coverage for these adapters. |
| Start all backends for every test | Simple command but wastes resources during single-adapter work. Explicit service selection supports both paths. |

A healthy container only indicates readiness. Correctness still depends on the Rust contract. Local MongoDB checks protocol behavior. Oracle CE checks the on-premises proxy. Neither establishes cloud service compatibility. The [local development guide](Local-Development.md) describes startup and cleanup.

## Reversal

Run `docker compose down`, and `docker compose -f compose.floci.yaml down` if Floci is running. Resume using independently started backends on the original loopback addresses. No persisted entity, adapter or application configuration changes are required.
