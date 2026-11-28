#!/usr/bin/env bash
# Mutation testing, one package at a time, memory-capped. Every surviving ("missed") mutant is a
# change to the code that no test notices. Usage: scripts/mutants.sh [package ...]
# Results: mutants.out/<package>/ (missed.txt, caught.txt, timeout.txt, unviable.txt).
# The store package also mutates the SurrealDB adapter, so it needs scripts/dev-db.sh's DB.
set -uo pipefail
cd "$(dirname "$0")/.."
run() { if command -v capped >/dev/null; then capped "$@"; else "$@"; fi; }
pkgs=("$@"); [ ${#pkgs[@]} -eq 0 ] && pkgs=(l15-core l15-api l15-store l15-client l15-mcp l15-tui l15-desktop)
[ -f .env.dev ] && { set -a; . ./.env.dev; set +a; }
# cargo-mutants copies the source tree into $TMPDIR; keep that copy on the same drive as the repo
# (the NVMe), not on the system drive. --copy-target=false: the mutants profile can't reuse
# target/ anyway, and copying it cost ~28 GB per run.
export TMPDIR="$PWD/target/mutants-tmp"; mkdir -p "$TMPDIR"
for p in "${pkgs[@]}"; do
  jobs=${MUTANTS_JOBS:-1}
  [ "$p" = l15-store ] && jobs=1   # its SurrealDB tests share one database
  echo "== $p (jobs=$jobs)"; mkdir -p "mutants.out/$p"
  run cargo mutants --package "$p" --jobs "$jobs" --no-shuffle --profile mutants --copy-target=false -o "mutants.out/$p" \
    | grep -E "^(MISSED|TIMEOUT)|mutants tested" || true
done
