#!/usr/bin/env bash
# Only local tests are selected. Services stay available for debugging.
set -euo pipefail
cd "$(dirname -- "$0")/.."

usage() {
    echo "Usage: bash scripts/test-local.sh [all|dynamodb|cosmos|oracle|mongo]"
}
if (( $# > 1 )); then usage >&2; exit 2; fi
choice=${1:-all}
services=()
case "$choice" in
    all) features=dynamodb,emulator,oracle,mongo ;;
    cosmos) features=emulator; services=(cosmos) ;;
    dynamodb|oracle|mongo) features="$choice"; services=("$choice") ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
esac

command -v cargo >/dev/null || { echo "Install Rust and Cargo first." >&2; exit 1; }
compose=(docker compose -f compose.yaml)
"${compose[@]}" config --quiet
if ! "${compose[@]}" up --detach --wait --wait-timeout 240 "${services[@]}"; then
    "${compose[@]}" ps --all >&2 || true
    echo "Startup failed. Check docker compose logs --tail 80 in the project root." >&2
    exit 1
fi
# Feature gates in tests/contract.rs select only the requested backends.
cargo test --locked --features "$features" --test contract -- --include-ignored
