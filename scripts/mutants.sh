#!/usr/bin/env bash
# Mutation testing, one package at a time, memory-capped. Every surviving ("missed") mutant is a
# change to the code that no test notices. Usage: scripts/mutants.sh [package ...]
# Results: mutants.out/<package>/ (missed.txt, caught.txt, timeout.txt, unviable.txt).
# The store package also mutates the SurrealDB adapter, so it needs scripts/dev-db.sh's DB.
set -uo pipefail
cd "$(dirname "$0")/.."
run() { if command -v capped >/dev/null; then capped "$@"; else "$@"; fi; }
pkgs=("$@"); [ ${#pkgs[@]} -eq 0 ] && pkgs=(l15-core l15-api l15-store l15-client l15-mcp l15-tui)
[ -f .env.dev ] && { set -a; . ./.env.dev; set +a; }
for p in "${pkgs[@]}"; do
  jobs=${MUTANTS_JOBS:-2}
  [ "$p" = l15-store ] && jobs=1   # its SurrealDB tests share one database
  echo "== $p (jobs=$jobs)"; mkdir -p "mutants.out/$p"
  run cargo mutants --package "$p" --jobs "$jobs" --no-shuffle -o "mutants.out/$p" \
    | grep -E "^(MISSED|TIMEOUT)|mutants tested" || true
done
