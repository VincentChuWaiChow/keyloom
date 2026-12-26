#!/usr/bin/env bash
# Only local tests are selected. Services stay available for debugging.
set -euo pipefail
cd "$(dirname -- "$0")/.."

usage() {
    echo "Usage: bash scripts/test-local.sh [all|dynamodb|cosmos|firestore|bigtable|oracle|mongo|floci]"
}
if (( $# > 1 )); then usage >&2; exit 2; fi
choice=${1:-all}
services=()
compose_file=compose.yaml
tests=(--test contract --test failures --test values)
# Set on every path so an inherited value cannot redirect a run.
export KEYLOOM_TEST_TARGET=vendor
case "$choice" in
    all) features=dynamodb,cosmos-emulator,firestore,bigtable-emulator,oracle,mongo ;;
    cosmos|bigtable) features="$choice-emulator"; services=("$choice") ;;
    dynamodb|firestore|oracle|mongo) features="$choice"; services=("$choice") ;;
    # The other test files know only the vendor addresses.
    floci) features=dynamodb,cosmos-emulator,firestore,oracle; compose_file=compose.floci.yaml; KEYLOOM_TEST_TARGET=floci; tests=(--test contract) ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
esac

command -v cargo >/dev/null || { echo "Install Rust and Cargo first." >&2; exit 1; }
compose=(docker compose -f "$compose_file")
"${compose[@]}" config --quiet
# macOS ships Bash 3.2, where set -u rejects a plain expansion of an empty array.
if ! "${compose[@]}" up --detach --wait --wait-timeout 240 ${services[@]+"${services[@]}"}; then
    "${compose[@]}" ps --all >&2 || true
    echo "Startup failed. Check docker compose -f $compose_file logs --tail 80 in the project root." >&2
    exit 1
fi
# Feature gates in the tests select only the requested backends.
cargo test --locked --features "$features" "${tests[@]}" -- --include-ignored
