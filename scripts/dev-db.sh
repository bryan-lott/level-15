#!/usr/bin/env bash
# DEV ONLY: start the local SurrealDB and provision an app user scoped to the l15 database.
# Secrets are random, generated once into .env.dev (mode 600, gitignored), never printed.
# Env: COMPOSE_PROJECT_NAME / L15_DEV_PORT (default 8000) to run a second instance.
# Usage: scripts/dev-db.sh        then:  set -a; . ./.env.dev; set +a; cargo run -p l15-api
set -euo pipefail
cd "$(dirname "$0")/.."
ENV_FILE=.env.dev

# The port is written into a file that gets sourced, so it must be a plain port number.
case "${L15_DEV_PORT:-8000}" in
  '' | *[!0-9]* | ??????*) echo "error: L15_DEV_PORT must be a port number (1-65535)" >&2; exit 1 ;;
esac
if [ "$((10#${L15_DEV_PORT:-8000}))" -lt 1 ] || [ "$((10#${L15_DEV_PORT:-8000}))" -gt 65535 ]; then
  echo "error: L15_DEV_PORT must be a port number (1-65535)" >&2
  exit 1
fi

if [ ! -f "$ENV_FILE" ]; then
  umask 077
  gen() { head -c 24 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' | head -c 32; }
  {
    echo "SURREAL_ROOT_PASS=$(gen)"
    # Persist the port: compose reads L15_DEV_PORT from this file, so the DB and the app agree.
    echo "L15_DEV_PORT=${L15_DEV_PORT:-8000}"
    echo "L15_SURREAL=127.0.0.1:${L15_DEV_PORT:-8000}"
    echo "L15_SURREAL_USER=l15_app"
    echo "L15_SURREAL_PASS=$(gen)"
  } > "$ENV_FILE"
  echo "wrote $ENV_FILE"
fi
set -a; . "./$ENV_FILE"; set +a
if [ "${L15_SURREAL##*:}" != "${L15_DEV_PORT:-8000}" ]; then
  echo "error: $ENV_FILE has L15_SURREAL=$L15_SURREAL but the DB port is ${L15_DEV_PORT:-8000}; fix or delete $ENV_FILE" >&2
  exit 1
fi

docker compose --env-file "$ENV_FILE" up -d --wait surreal
# Root is used only here, inside the container (it already has the root creds in its env),
# to create an EDITOR user limited to the l15 database. The app never sees root.
docker compose --env-file "$ENV_FILE" exec -T surreal /surreal sql \
  --endpoint http://127.0.0.1:8000 --ns l15 --db l15 --hide-welcome <<SQL
DEFINE USER OVERWRITE ${L15_SURREAL_USER} ON DATABASE PASSWORD '${L15_SURREAL_PASS}' ROLES EDITOR;
SQL
echo "ready. load credentials with: set -a; . ./$ENV_FILE; set +a"
