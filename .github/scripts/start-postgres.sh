#!/usr/bin/env bash
# Starts the throwaway Postgres the test jobs use, set up for speed: the data directory lives in RAM and
# durability is off (fsync, synchronous_commit, full_page_writes), because a CI database is thrown away
# with the runner. max_connections is raised because several test processes share it.
# The database is socialreins_brain_test and the user brain, as in the DATABASE_URL of ci.yml.
# Usage: .github/scripts/start-postgres.sh [database-name]
set -euo pipefail

database=${1:-socialreins_brain_test}
docker run -d --name pg -p 5432:5432 --tmpfs /var/lib/postgresql/data \
  -e POSTGRES_USER=brain -e POSTGRES_PASSWORD=brain -e "POSTGRES_DB=$database" \
  postgres:17 -c fsync=off -c synchronous_commit=off -c full_page_writes=off -c max_connections=500

# The image first starts a temporary server for initdb; only the final one answers on TCP.
for _ in $(seq 1 60); do
  if docker exec pg pg_isready -h 127.0.0.1 -U brain -d "$database" > /dev/null 2>&1; then
    echo "Postgres is ready"
    exit 0
  fi
  sleep 1
done
docker logs pg
echo "Postgres did not come up within 60 seconds" >&2
exit 1
