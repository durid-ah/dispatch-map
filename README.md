# Dispatch Map

Live emergency dispatch map for **Richmond, VA**. Dispatch Map polls Richmond's Active Calls feed, geocodes call locations with Nominatim, stores incident and responder status timelines in PostgreSQL, and displays everything on an interactive React + Leaflet map.

## Features

- **Live incident feed** — searchable, time-windowed sidebar of active calls with automatic polling
- **Interactive map** — category-colored Leaflet markers synced with the feed and incident details
- **Responder timelines** — unit-level status progression (`DISPATCHED` → `ENROUTE` → `ARRIVED`)
- **Self-hosted geocoding** — local Nominatim API with PostgreSQL caching and a 24-hour negative cache
- **Experimental radio transcriber** — standalone Rust pipeline for local audio ingestion, VAD, Whisper STT, and speaker diarization

## How It Works

```mermaid
flowchart LR
    Feed["Richmond Active Calls"] -->|"45s poll"| Consumer["dispatch-consumer (Rust)"]
    Consumer <--> Geocoder["Nominatim API"]
    Consumer --> DB[("PostgreSQL (PostGIS for Nominatim)")]
    DB --> API["FastAPI (packages/api)"]
    API --> Web["React + Leaflet (packages/web)"]
```

See [docs/specs/architecture.md](docs/specs/architecture.md) for the full topology, database ERD, and API-to-TypeScript contract pipeline.

---

## Quick Start (Docker Compose)

### 1. Create your `.env`

```bash
cp .env.example .env
```

### 2. Choose your Compose setup

**Option A — Full stack with local Nominatim (recommended):**  
Place a custom-format Nominatim `pg_restore` dump at `./nominatim.dump` (or point `NOMINATIM_DUMP` to it in `.env`), then run:

```bash
./run-dev.sh docker
# or: docker compose up --build
```

**Option B — Without a local `nominatim.dump`:**  
Comment out or change `NOMINATIM_URL` in `.env` (`.env.example` defaults to `http://nominatim-api:8080/search`, which does not exist in this Compose file), then run the standalone Compose stack (falls back to `http://host.docker.internal:8091/search`):

```bash
docker compose -f docker-compose.no-nominatim.yml up --build
```

> **Note:** Running `docker compose up` (or `./run-dev.sh docker`) without service names also builds and starts the experimental `radio-transcriber` container. To skip it, pass the core services explicitly (for Option A: `docker compose up --build db migrations api web nominatim-api consumer`).

Once running:

| Service | URL / Address |
|---|---|
| Web UI (Vite HMR) | http://localhost:5173 |
| API & Swagger Docs | http://localhost:8000/docs |
| PostgreSQL | `postgresql://dispatch:dispatch@localhost:5430/dispatch_map` |
| Nominatim API *(Option A)* | http://localhost:8091/search |

### Production (Single Port)

Builds the React SPA directly into FastAPI so both the UI and API are served from port `8000`:

```bash
docker compose -f docker-compose.prod.yml up --build -d
```

Open http://localhost:8000.

### Split Deployment (Cloud API + Local Consumer)

To run `nominatim-api` and `performance/dispatch-consumer` on a local device while hosting `packages/api` + `packages/web` + a lightweight PostgreSQL database in the cloud:

1. Generate a shared 32-byte key (`openssl rand -hex 32`) for `INGEST_API_KEY`.
2. **Cloud server**: set `POSTGRES_PASSWORD` and `INGEST_API_KEY`, then start the cloud stack behind a TLS-terminating reverse proxy (Caddy, Nginx, or Cloudflare):
   ```bash
   docker compose -f docker-compose.cloud.yml up --build -d
   ```
   `api` runs with `ENV=PROD` (disabling `/openapi.json`, `/docs`, and `/redoc`) and binds to `127.0.0.1:${API_PORT:-8000}` by default (`API_BIND_ADDRESS` overrides the bind IP).
3. **Local consumer device**: set `API_INGEST_URL=https://<your-cloud-host>/ingest/events` and `INGEST_API_KEY`, then start the consumer stack:
   ```bash
   docker compose -f docker-compose.consumer.yml up --build -d
   ```
   > **Note:** `docker-compose.consumer.yml` reuses `dispatch_map_pgdata` by default (`CONSUMER_PGDATA_VOLUME`), so do not run it simultaneously with `docker-compose.yml` on the same host.
4. **Secret rotation & dead-letter recovery**: Update `INGEST_API_KEY` on the cloud `api` first, restart `api`, then update `INGEST_API_KEY` and restart `consumer` (pending `sync_outbox` rows retry after the `401` backoff). Inspect or replay any `status = 'failed'` rows in `sync_outbox` if a batch was dead-lettered after `400`/`422`.

---

## Key Configuration

Common environment overrides (defined in [`.env.example`](.env.example) or as Compose defaults):

| Variable | Default | Purpose |
|---|---|---|
| `POSTGRES_PORT` | `5430` | Host port mapped to PostgreSQL |
| `API_PORT` | `8000` | Host port mapped to FastAPI *(Compose default)* |
| `WEB_PORT` | `5173` | Host port mapped to the Vite dev server *(Compose default)* |
| `NOMINATIM_PORT` | `8091` | Host port mapped to Nominatim *(Option A)* |
| `NOMINATIM_DUMP` | `./nominatim.dump` | Path to the Nominatim `pg_restore` dump |
| `GEOCODE_CITY` | `Richmond, VA` | City context appended to geocoding queries |
| `POLL_INTERVAL_SECONDS` | `45` | Seconds between Active Calls polls *(Compose default)* |

See [`.env.example`](.env.example) for database URLs, scraper headers, and transcriber options.

---

## Local Development (Without Docker)

**Prerequisites:** [uv](https://docs.astral.sh/uv/) (Python 3.14+), Node.js 20+, Rust (`cargo`), and a running PostgreSQL instance.

If you copied `.env.example` to `.env`, uncomment the host-side values for `DB_URL`, `NOMINATIM_URL`, and `VITE_API_URL` (the defaults use Docker-internal hostnames `db`, `nominatim-api`, and `api`, which fail on the host):

```bash
./run-dev.sh api       # FastAPI dev server (packages/api)
./run-dev.sh web       # React/Vite frontend (packages/web)
./run-dev.sh consumer  # Rust active-calls worker (performance/dispatch-consumer)
```

To run database migrations directly:

```bash
uv run --directory packages/migrations alembic upgrade head
```

---

## Experimental: Radio Transcriber

`performance/radio-transcriber` is a standalone Rust service (no database or API dependency) that runs **FFmpeg PCM ingestion → Silero VAD v5 → Whisper STT + WeSpeaker ONNX speaker diarization**.

Requires `cargo` and `ffmpeg` on `PATH` (or Docker). Place an audio file at `performance/radio-transcriber/samples/sample_dispatch.mp3` (or set `AUDIO_FILE_PATH`) before running:

```bash
./run-dev.sh transcriber:models   # Download & SHA-256-verify default models
./run-dev.sh transcriber          # Run against AUDIO_FILE_PATH
```

See [docs/specs/features/radio-transcriber.md](docs/specs/features/radio-transcriber.md) for environment variables and pipeline details.

---

## Troubleshooting

| Issue | Fix |
|---|---|
| Geocoding fails / empty `nominatim` DB (or stray `./nominatim.dump/` directory) | If `nominatim.dump` is missing, Docker mounts an empty directory and `db` still starts after logging a warning. Remove the empty directory, place the dump file at `./nominatim.dump` (or set `NOMINATIM_DUMP`), and reset the volume with `docker compose down -v` — or switch to Option B. |
| Port already in use (`5430`, `5173`, `8000`, `8091`) | Override `POSTGRES_PORT`, `WEB_PORT`, `API_PORT`, or `NOMINATIM_PORT` in `.env`. |
| Need to inspect service logs | Run `docker compose logs -f consumer api db`. |
| Clean database reset | Run `docker compose down -v` to remove the `dispatch_map_pgdata` volume, then start again. |
| Frontend types out of sync with API | Run `./run-dev.sh spec:types`. |

---

## Contributing & Living Specs

Dispatch Map uses **Living Spec-Driven Development** — every feature has one present-tense spec under `docs/specs/features/` indexed in [docs/specs/README.md](docs/specs/README.md).

Before committing:

```bash
./run-dev.sh spec:check    # Validate specs, catalog sync, and links
./run-dev.sh spec:types    # Regenerate TypeScript types from FastAPI OpenAPI
./run-dev.sh spec:verify   # Run full gate (specs, Python & dispatch-consumer Rust tests, typegen, build, lint)
```

---

## Repository Structure

```text
├── docker/postgres/            # PostgreSQL Dockerfile & init scripts
├── docs/specs/                 # Living feature specs, catalog & architecture.md
├── packages/
│   ├── api/                    # FastAPI REST API & production SPA host
│   ├── db/                     # Shared SQLModel models & helpers
│   ├── dispatch-consumer/      # Legacy Python consumer (replaced by Rust worker)
│   ├── migrations/             # Alembic database migrations
│   └── web/                    # React 19 + Vite + Leaflet frontend
├── performance/
│   ├── dispatch-consumer/      # Active Rust scraper & geocoder worker
│   └── radio-transcriber/      # Experimental Rust VAD, Whisper & diarization service
├── scripts/                    # Spec checker & model fetch scripts
├── docker-compose.yml          # Dev Compose stack (with Nominatim)
├── docker-compose.no-nominatim.yml  # Dev Compose stack (external Nominatim)
├── docker-compose.prod.yml     # Single-port production Compose stack
├── docker-compose.cloud.yml    # Cloud API + lightweight PostgreSQL stack
├── docker-compose.consumer.yml # Local consumer + Nominatim + outbox sync stack
└── run-dev.sh                  # Task runner for dev, models & verification
```
