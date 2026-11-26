#!/usr/bin/env bash
# Start / stop one datastore for the bake-off. Every store runs in Docker with a memory cap,
# on the bo-net network, with data inside the container (removed on `down`).
#   ./stores.sh up <store>     prints "ready_s=<seconds>"
#   ./stores.sh down <store>
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
CONF=$HERE/conf
mkdir -p "$CONF"
docker network inspect bo-net >/dev/null 2>&1 || docker network create bo-net >/dev/null

now() { date +%s.%N; }
wait_for() { # cmd... ; polls every 0.2s up to 300s
  local t0; t0=$(now)
  until "$@" >/dev/null 2>&1; do
    sleep 0.2
    if (( $(python3 -c "print(int($(now) - $t0))") > 300 )); then echo "timeout waiting for: $*" >&2; return 1; fi
  done
}
elapsed() { python3 -c "print(round($(now) - $1, 2))"; }

up() {
  local t0; t0=$(now)
  case $1 in
    postgres)
      docker run -d --name bo-postgres --network bo-net --memory 1g --cpus 4 -e POSTGRES_PASSWORD=pw \
        -p 127.0.0.1:54320:5432 postgres:18.7 >/dev/null
      wait_for docker exec bo-postgres pg_isready -U postgres -h 127.0.0.1
      # pg_isready passes during the init restart; require a real query twice.
      sleep 1; wait_for docker exec bo-postgres psql -U postgres -h 127.0.0.1 -c 'select 1'
      ;;
    xtdb)
      docker run -d --name bo-xtdb --network bo-net --memory "${XT_MEM:-3g}" --cpus 4 \
        -e JAVA_TOOL_OPTIONS="${XT_JAVA:--Xmx1500m -XX:MaxDirectMemorySize=1g}" \
        -v "$CONF/xtdb.yaml:/conf/xtdb.yaml:ro" \
        -p 127.0.0.1:54330:5432 -p 127.0.0.1:58080:8080 ghcr.io/xtdb/xtdb:2.2.1 -f /conf/xtdb.yaml >/dev/null
      wait_for docker run --rm --network bo-net postgres:18.7 psql -h bo-xtdb -U xtdb -d xtdb -c 'select 1'
      ;;
    surreal)
      docker run -d --name bo-surreal --network bo-net --memory 1g --cpus 4 -p 127.0.0.1:58000:8000 \
        surrealdb/surrealdb:v4.0.1 start --user root --pass pw surrealkv:/data/db >/dev/null
      wait_for curl -sf 127.0.0.1:58000/health
      ;;
    couch)
      # Nouveau is a separate JVM service; CouchDB talks to it over HTTP.
      docker run -d --name bo-nouveau --network bo-net --memory 1g --cpus 2 couchdb:3.5.3-nouveau \
        /usr/bin/java -server -Djava.awt.headless=true -Xmx512m -jar /opt/nouveau/lib/nouveau-1.0-SNAPSHOT.jar \
        server /opt/nouveau/etc/nouveau.yaml >/dev/null
      docker run -d --name bo-couch --network bo-net --memory 1g --cpus 4 -e COUCHDB_USER=admin -e COUCHDB_PASSWORD=pw \
        -p 127.0.0.1:59840:5984 couchdb:3.5.3 >/dev/null
      wait_for curl -sf http://admin:pw@127.0.0.1:59840/_up
      wait_for docker exec bo-couch curl -sf http://bo-nouveau:5988/healthcheck
      # Configure at runtime (a read-only ini mount makes the image's entrypoint exit on chown).
      local C=http://admin:pw@127.0.0.1:59840/_node/_local/_config
      curl -sf -X PUT "$C/nouveau/enable" -d '"true"' >/dev/null
      curl -sf -X PUT "$C/nouveau/url" -d '"http://bo-nouveau:5987"' >/dev/null
      curl -sf -X PUT "$C/couchdb/single_node" -d '"true"' >/dev/null
      for db in _users _replicator; do curl -s -X PUT "http://admin:pw@127.0.0.1:59840/$db" >/dev/null; done
      ;;
    mongo)
      # Search needs: a replica set, keyfile auth, a searchCoordinator user, and the mongot process.
      rm -f "$CONF/mongo.key" "$CONF/mongot.pw"; head -c 512 /dev/urandom | base64 -w0 > "$CONF/mongo.key"; chmod 400 "$CONF/mongo.key"
      printf '%s' mongotpw > "$CONF/mongot.pw"; chmod 400 "$CONF/mongot.pw"
      docker run -d --name bo-mongo --network bo-net --memory 1500m --cpus 4 -p 127.0.0.1:57017:27017 \
        -v "$CONF/mongo.key:/tmp/mongo.key.src:ro" --entrypoint sh \
        mongodb/mongodb-community-server:8.3.17-ubuntu2204-slim -c '
          rm -f /tmp/mongo.key && cp /tmp/mongo.key.src /tmp/mongo.key && chmod 400 /tmp/mongo.key &&
          exec mongod --replSet rs0 --keyFile /tmp/mongo.key --bind_ip_all --dbpath /data/db \
            --setParameter searchIndexManagementHostAndPort=bo-mongot:27028 \
            --setParameter mongotHost=bo-mongot:27028 \
            --setParameter skipAuthenticationToSearchIndexManagementServer=false \
            --setParameter useGrpcForSearch=true' >/dev/null
      wait_for docker exec bo-mongo mongosh --quiet --eval 'db.runCommand({ping:1})'
      # Localhost exception: the first user can be created without auth from inside the container.
      docker exec bo-mongo mongosh --quiet --eval '
        rs.initiate({_id:"rs0", members:[{_id:0, host:"bo-mongo:27017"}]});
        while (!db.hello().isWritablePrimary) { sleep(200); }
        db.getSiblingDB("admin").createUser({user:"admin", pwd:"pw", roles:["root"]});' >/dev/null
      docker exec bo-mongo mongosh --quiet -u admin -p pw --authenticationDatabase admin --eval '
        db.getSiblingDB("admin").createUser({user:"mongotUser", pwd:"mongotpw", roles:[{role:"searchCoordinator", db:"admin"}]});' >/dev/null
      cat > "$CONF/mongot.yml" <<'EOF'
syncSource:
  replicaSet:
    hostAndPort: "bo-mongo:27017"
    scramAuth:
      username: mongotUser
      authSource: admin
      passwordFile: /etc/mongot/secrets/passwordFile
storage:
  dataPath: "/var/lib/mongot"
server:
  grpc:
    address: "0.0.0.0:27028"
    tls:
      mode: "disabled"
metrics:
  enabled: false
healthCheck:
  address: "0.0.0.0:8080"
logging:
  verbosity: INFO
EOF
      docker run -d --name bo-mongot --network bo-net --memory 1500m --cpus 2 \
        -e JAVA_TOOL_OPTIONS="-Xmx768m" \
        -v "$CONF/mongot.yml:/mongot-on-prem/bakeoff.yml:ro" -v "$CONF/mongot.pw:/tmp/pw.src:ro" \
        --entrypoint sh mongodb/mongodb-community-search:1.79.1 -c '
          mkdir -p /etc/mongot/secrets && rm -f /etc/mongot/secrets/passwordFile && cp /tmp/pw.src /etc/mongot/secrets/passwordFile &&
          chmod 400 /etc/mongot/secrets/passwordFile && exec /mongot-on-prem/mongot --config /mongot-on-prem/bakeoff.yml' >/dev/null
      wait_for docker exec bo-mongot sh -c 'exec 3<>/dev/tcp/127.0.0.1/8080 && printf "GET /health HTTP/1.0\r\n\r\n" >&3 && grep -q SERVING <&3'
      ;;
    *) echo "unknown store $1" >&2; exit 2 ;;
  esac
  echo "ready_s=$(elapsed "$t0")"
}

down() {
  case $1 in
    couch) docker rm -f bo-couch bo-nouveau >/dev/null 2>&1 || true ;;
    mongo) docker rm -f bo-mongo bo-mongot >/dev/null 2>&1 || true ;;
    *) docker rm -f "bo-$1" >/dev/null 2>&1 || true ;;
  esac
}

containers() { case $1 in couch) echo bo-couch bo-nouveau ;; mongo) echo bo-mongo bo-mongot ;; *) echo "bo-$1" ;; esac; }

"$@"
