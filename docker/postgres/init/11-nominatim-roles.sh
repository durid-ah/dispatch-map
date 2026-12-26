#!/bin/sh
set -eu

NOMINATIM_PASSWORD="${NOMINATIM_PASSWORD:-nominatim}"

psql -v ON_ERROR_STOP=1 --username "$POSTGRES_USER" --dbname "$POSTGRES_DB" \
  -v nominatim_password="$NOMINATIM_PASSWORD" <<-EOSQL
    SELECT format('CREATE ROLE nominatim WITH LOGIN PASSWORD %L', :'nominatim_password')
    WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'nominatim')\gexec
EOSQL
