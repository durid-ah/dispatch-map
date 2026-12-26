FROM postgres:18-trixie

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        postgresql-18-postgis-3 \
        postgresql-18-postgis-3-scripts \
    && rm -rf /var/lib/apt/lists/*

ENV POSTGRES_USER=dispatch \
    POSTGRES_PASSWORD=dispatch \
    POSTGRES_DB=dispatch_map

COPY conf.d/postgres-tuning.conf /etc/postgresql/nominatim-tuning.conf
COPY init/ /docker-entrypoint-initdb.d/

RUN chmod +x \
    /docker-entrypoint-initdb.d/00-tuning.sh \
    /docker-entrypoint-initdb.d/11-nominatim-roles.sh \
    /docker-entrypoint-initdb.d/12-nominatim-database.sh \
    /docker-entrypoint-initdb.d/13-nominatim-restore.sh

HEALTHCHECK --interval=5s --timeout=5s --retries=5 \
  CMD pg_isready -h 127.0.0.1 -U "$POSTGRES_USER" -d "$POSTGRES_DB" || exit 1
