#!/bin/sh
# The full local verification matrix: fmt, clippy, tests, wasm smoke.
# Soft-skips the wasip1 leg when the wasi-sdk or Node 25 are absent: enforce where present,
# never block on missing tooling.
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
echo "== fmt"
cargo fmt --all --check
echo "== clippy (deny warnings)"
cargo clippy --workspace -- -D warnings
echo "== tests"
cargo test --workspace
WASI_SDK="${WASI_SDK:-/opt/wasi-sdk-33.0}"
new_node() { node -e 'process.exit(parseInt(process.versions.node) >= 25 ? 0 : 1)' 2>/dev/null; }
if [ -d "$WASI_SDK" ] && new_node; then
    echo "== wasip1 module + smoke"
    ./wasm/build-wasip1.sh > /dev/null
    smoke_out=$(printf '{"sources":[{"name":"s.sql","sql":"CREATE TABLE m (a int NOT NULL, b bigint NOT NULL, c int NOT NULL, d bigint NOT NULL);"}]}' \
        | node wasm/smoke.mjs)
    printf '%s' "$smoke_out" | grep -qF '"order":["a","c","b","d"]' || { echo "wasm smoke mismatch: $smoke_out"; exit 1; }
    echo "wasm smoke ok"
else
    echo "== wasip1 leg SKIPPED (wasi-sdk or Node 25 missing)"
fi
echo "CI matrix green"
