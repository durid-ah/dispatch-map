#!/bin/sh
set -eu

DUMP="/docker-entrypoint-initdb.d/dump/nominatim.dump"

if [ -d "$DUMP" ]; then
  echo "WARNING: $DUMP is a directory (Docker creates one if NOMINATIM_DUMP is missing on the host) — skipping restore."
  exit 0
fi

if [ ! -f "$DUMP" ]; then
  echo "No nominatim.dump found at $DUMP — skipping restore."
  exit 0
fi

echo "Restoring Nominatim database from $DUMP ..."
# Run restore as the cluster superuser so extension/schema DDL succeeds, then
# grant read/execute access to the unprivileged nominatim role.
pg_restore -U "$POSTGRES_USER" -d nominatim --no-owner "$DUMP"

psql -v ON_ERROR_STOP=1 --username "$POSTGRES_USER" --dbname nominatim <<-EOSQL
    GRANT USAGE ON SCHEMA public TO nominatim;
    GRANT SELECT ON ALL TABLES IN SCHEMA public TO nominatim;
    GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA public TO nominatim;
    ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT ON TABLES TO nominatim;
    ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT EXECUTE ON FUNCTIONS TO nominatim;
EOSQL
