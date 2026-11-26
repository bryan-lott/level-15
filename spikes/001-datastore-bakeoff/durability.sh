#!/usr/bin/env bash
# Crash test: append continuously, SIGKILL the database container after 5s, restart it,
# then check every acknowledged write is still there. Also records restart-to-ready time.
# Note: a process kill keeps the OS page cache, so this tests process-crash durability, not
# power loss (that depends on each store's fsync policy; see README).
set -uo pipefail
cd "$(dirname "$0")"
store=$1
main=bo-$store
out=results/durability-$store.txt
acks=/tmp/acks-$store.txt
./stores.sh down "$store"; ./stores.sh up "$store" >/dev/null || exit 1
# Mongo/XTDB/Surreal adapters need their schema/indexes created once before the writer runs.
./target/release/bakeoff "$store" --contract-only >/dev/null 2>&1
./target/release/bakeoff "$store" --durability-write "$acks" 2>/tmp/dur-$store.err &
w=$!
sleep 5
docker kill -s KILL "$main" >/dev/null
wait $w
n=$(wc -l < "$acks")
t0=$(date +%s.%N)
docker start "$main" >/dev/null
for i in $(seq 1 600); do
  r=$(./target/release/bakeoff "$store" --durability-verify "$acks" 2>/dev/null) && break
  sleep 0.2
done
t=$(python3 -c "print(round($(date +%s.%N) - $t0, 2))")
echo "$store: acked=$n during 5s single-writer run; after SIGKILL+restart: $r; restart_to_verified_s=$t; writer: $(cat /tmp/dur-$store.err | tail -1)" | tee "$out"
./stores.sh down "$store"
