#!/usr/bin/env bash
# Final serial run: each store alone, fresh container, full contract + bench, then resources.
set -uo pipefail
cd "$(dirname "$0")"
mkdir -p results/final
datadirs() {
  case $1 in
    postgres) echo "bo-postgres:/var/lib/postgresql" ;;
    xtdb) echo "bo-xtdb:/var/lib/xtdb" ;;
    surreal) echo "bo-surreal:/data" ;;
    couch) echo "bo-couch:/opt/couchdb/data bo-nouveau:/opt/nouveau/data" ;;
    mongo) echo "bo-mongo:/data/db bo-mongot:/var/lib/mongot" ;;
  esac
}
images() {
  case $1 in
    postgres) echo postgres:18.7 ;; xtdb) echo ghcr.io/xtdb/xtdb:2.2.1 ;; surreal) echo surrealdb/surrealdb:v4.0.1 ;;
    couch) echo couchdb:3.5.3 couchdb:3.5.3-nouveau ;;
    mongo) echo mongodb/mongodb-community-server:8.3.17-ubuntu2204-slim mongodb/mongodb-community-search:1.79.1 ;;
  esac
}
mem_mib() { # sum of container memory in MiB
  local tot=0
  for c in "$@"; do
    m=$(docker stats --no-stream --format '{{.MemUsage}}' "$c" | awk '{print $1}')
    tot=$(python3 -c "
m='$m'; u={'KiB':1/1024,'MiB':1,'GiB':1024,'B':1/1048576}
v=next(float(m[:-len(k)])*f for k,f in u.items() if m.endswith(k))
print(round($tot+v,1))")
  done
  echo "$tot"
}
for s in ${STORES:-postgres xtdb surreal couch mongo}; do
  tag=${TAG:-}
  echo "=== $s$tag"
  ./stores.sh down "$s"
  sleep 2
  ready=$(./stores.sh up "$s" | sed -n 's/ready_s=//p')
  cs=$(./stores.sh containers "$s")
  sleep 3
  idle=$(mem_mib $cs)
  ./target/release/bakeoff "$s" > "results/final/$s$tag.json" 2> "results/final/$s$tag.log"
  peak=$(mem_mib $cs)
  disk=0
  for d in $(datadirs "$s"); do
    b=$(docker exec "${d%%:*}" du -sb "${d#*:}" 2>/dev/null | awk '{print $1}')
    # Images without a shell (SurrealDB): size the tar stream instead (adds small header overhead).
    [ -z "$b" ] && b=$(docker cp "$d" - 2>/dev/null | wc -c)
    disk=$((disk + ${b:-0}))
  done
  img=0
  for i in $(images "$s"); do img=$((img + $(docker image inspect "$i" --format '{{.Size}}'))); done
  python3 - "$s$tag" "$ready" "$idle" "$peak" "$disk" "$img" <<'EOF'
import json,sys
name,ready,idle,peak,disk,img=sys.argv[1:]
p=f"results/final/{name}.json"
d=json.load(open(p))
d["resources"]={"ready_s":float(ready),"mem_idle_mib":float(idle),"mem_after_bench_mib":float(peak),
                "data_bytes_after_bench":int(disk),"image_bytes":int(img)}
json.dump(d,open(p,"w"),indent=2)
print(name, d["resources"], "contract passed", d["contract"]["passed"], "failed", d["contract"]["failed"])
EOF
  ./stores.sh down "$s"
done
