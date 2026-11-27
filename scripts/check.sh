#!/usr/bin/env bash
# All quality gates, in the order CI runs them. Usage: scripts/check.sh [--surreal]
#   --surreal  also run the store contract against a real SurrealDB (starts it via dev-db.sh)
# Heavy steps run through `capped` (nice, 4 jobs, 8G RAM, no swap) when it is installed.
set -euo pipefail
cd "$(dirname "$0")/.."
run() { if command -v capped >/dev/null; then capped "$@"; else "$@"; fi; }
step() { printf '\n== %s\n' "$*"; }

step "format";   cargo fmt --all --check
step "clippy";   run cargo clippy --workspace --all-targets --locked -- -D warnings
step "tests";    run cargo test --workspace --locked
step "docs";     RUSTDOCFLAGS="-D warnings" run cargo doc --workspace --no-deps --locked
step "deny";     cargo deny check
if [ "${1:-}" = "--surreal" ]; then
  step "surreal contract"
  scripts/dev-db.sh
  set -a; . ./.env.dev; set +a
  run cargo test -p l15-store --test contract --locked surreal
fi
printf '\nall checks passed\n'
