FROM postgis/postgis:18-3.7-alpine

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
  CMD pg_isready -U "$POSTGRES_USER" -d "$POSTGRES_DB" || exit 1
