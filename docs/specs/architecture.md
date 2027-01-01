# Dispatch Map — Shared Architecture & Data Model

This document is the canonical cross-cutting reference for **dispatch-map**, covering system topology, the PostgreSQL/SQLModel data model, the API-to-TypeScript contract pipeline, and the React SPA architecture. Feature-specific requirements live in [README.md](README.md) and `docs/specs/features/`.

---

## 1. System Topology

```mermaid
flowchart LR
    Source["Richmond Active Calls HTML"] -->|"45s poll (reqwest + scraper)"| Consumer["performance/dispatch-consumer (Rust)"]
    Consumer <-->|"http://nominatim-api:8080/search"| Nominatim["nominatim-api (durid-ah/geocoder ASGI)"]
    Nominatim -->|"nominatim DB (PostGIS + hstore)"| DB[("PostgreSQL 18 + PostGIS")]
    Consumer -->|"sqlx PgPool upsert (dispatch_map)"| DB
    Consumer -.->|"Optional sync_outbox -> HTTPS POST /ingest/events"| API
    Migrations["packages/migrations (Alembic)"] -->|"Schema & revisions (dispatch_map)"| DB
    DB -->|"SQLModel queries (dispatch_map)"| API["packages/api (FastAPI)"]
    API -->|"GET /events, GET /events/{external_id}/responders"| Web["packages/web (React 19 + Leaflet)"]
    API -.->|"Production static SPA fallback"| Web
    Samples["Local audio samples (/app/samples)"] -->|"read-only mount"| Transcriber["performance/radio-transcriber (Rust)"]
    Models["Model weights (/app/models)"] <-->|"read-write mount + SHA-256"| Transcriber
    Transcriber -->|"child process (16kHz PCM)"| FFmpeg["FFmpeg"]
    Transcriber -->|"in-process ONNX (ort)"| Silero["Silero VAD v5"]
    Transcriber -->|"in-process GGML (whisper-rs)"| Whisper["Whisper STT"]
```

### Workspace Packages

| Package | Role | Key Stack |
|---|---|---|
| `packages/db` | Shared SQLModel ORM tables, domain constants (`STATUS_ORDER`), and deterministic `compute_external_id` helper | Python 3.14+, SQLModel, SQLAlchemy |
| `packages/migrations` | Authoritative PostgreSQL schema migrations | Alembic, SQLAlchemy |
| `packages/dispatch-consumer` | Legacy Python consumer retained temporarily until live Rust cutover verification completes | `httpx`, `beautifulsoup4`, SQLModel |
| `packages/api` | REST API server and production single-port SPA static host | FastAPI, SQLModel, Uvicorn |
| `packages/web` | Interactive emergency dispatch map and call/responder inspector | React 19, TypeScript, Vite, Tailwind CSS v4, Radix UI, TanStack Query, Leaflet |
| `performance/` | Rust Cargo workspace (`resolver = "3"`) containing `dispatch-consumer` (active calls worker) and `radio-transcriber` (FFmpeg PCM, Silero VAD v5, Whisper STT; see [radio-transcriber.md](features/radio-transcriber.md)) | Rust, Tokio, `sqlx`, `reqwest`, `scraper`, `ort`, `whisper-rs` |

In split deployments, `docker-compose.consumer.yml` runs the local `db` (with Nominatim), `migrations`, `nominatim-api`, and `consumer`, while `docker-compose.cloud.yml` runs a lightweight `db` (no Nominatim), `migrations`, and `api` (`ENV=PROD` behind a TLS reverse proxy) receiving deltas via `POST /ingest/events` ([cloud-ingest-api.md](features/cloud-ingest-api.md), [consumer-cloud-sync.md](features/consumer-cloud-sync.md)). All-in-one local development uses `docker-compose.yml` in single-DB mode.

---

## 2. Canonical Data Model & ERD

Schema definitions live in [models.py](../../packages/db/src/db/models.py) and evolve via Alembic revisions in [32824efe6b6b_init.py](../../packages/migrations/alembic/versions/32824efe6b6b_init.py) and [58d821ac9576_status_order.py](../../packages/migrations/alembic/versions/58d821ac9576_status_order.py) (which supersede the baseline [001_schema.sql](../../docker/postgres/init/001_schema.sql) by adding `responder_status_events.status_order`).

```mermaid
erDiagram
    locations ||--o{ events : "occurs_at"
    events ||--o{ responders : "has"
    responders ||--o{ responder_status_events : "tracks"

    locations {
        bigserial id PK
        text raw_text UK "NOT NULL"
        double_precision latitude "nullable"
        double_precision longitude "nullable"
        timestamptz created_at "NOT NULL DEFAULT now()"
        timestamptz updated_at "NOT NULL DEFAULT now()"
    }

    events {
        bigserial id PK
        char_64 external_id UK "NOT NULL SHA-256 hex"
        timestamptz time_received "NOT NULL"
        text call_type "NOT NULL"
        text location "NOT NULL"
        bigint location_id FK "nullable -> locations.id"
        timestamptz created_at "NOT NULL DEFAULT now()"
        timestamptz updated_at "NOT NULL DEFAULT now()"
    }

    responders {
        bigserial id PK
        bigint event_id FK "NOT NULL -> events.id"
        text unit "NOT NULL"
        text dispatch_area "NOT NULL"
        text agency "NOT NULL"
        timestamptz created_at "NOT NULL DEFAULT now()"
    }

    responder_status_events {
        bigserial id PK
        bigint responder_id FK "NOT NULL -> responders.id"
        text status "NOT NULL"
        integer status_order "NOT NULL"
        timestamptz created_at "NOT NULL DEFAULT now()"
    }
```

### Indexes

| Index Name | Table | Definition |
|---|---|---|
| `idx_events_external_id` | `events` | `(external_id)` |
| `idx_events_time_received` | `events` | `(time_received DESC)` |
| `idx_responders_event_id` | `responders` | `(event_id)` |
| `idx_responder_status_events_responder_id` | `responder_status_events` | `(responder_id, created_at DESC)` |

### Domain Invariants

- **Event Identity (`compute_external_id`)**:
  `events.external_id` is a 64-character lowercase hex SHA-256 digest computed in [models.py](../../packages/db/src/db/models.py) as:
  ```python
  sha256(f"{time_received}|{call_type}|{location}".encode()).hexdigest()
  ```
  Because `unit` and `agency` are excluded from the hash, multiple responding units for the same incident share a single `events` row (`1:N` `events` -> `responders`).
- **Status Ordering (`STATUS_ORDER`)**:
  Canonical progression order in [models.py](../../packages/db/src/db/models.py):
  - `DISPATCHED` -> `1`
  - `ENROUTE` -> `2`
  - `ARRIVED` -> `3`
  - Unrecognized status strings default to `0`.
- **Append-Only Status Timeline**: Responder status transitions are appended as new `responder_status_events` rows rather than overwriting prior state.
- **Consumer-Only Outbox Table**: When cloud sync is enabled, `performance/dispatch-consumer` creates and manages a consumer-only `sync_outbox` table outside `packages/migrations` so cloud databases and Alembic autogenerate remain clean.

---

## 3. API Contract & Type Generation Pipeline

`packages/api` is the single source of truth for REST contracts consumed by `packages/web`. Never hand-author duplicate TypeScript interfaces representing backend response schemas.

```mermaid
flowchart LR
    Schemas["packages/api/schemas.py & routers/"] -->|"`./run-dev.sh spec:export`"| OpenAPI["packages/api/openapi.json"]
    OpenAPI -->|"`./run-dev.sh spec:types` (openapi-typescript)"| GeneratedTS["packages/web/src/types/api.generated.ts"]
    GeneratedTS --> FeatureTypes["packages/web/src/features/events/types/index.ts"]
```

1. Define or update SQLModel response models in [schemas.py](../../packages/api/schemas.py) and route handlers in `packages/api/routers/`.
2. Run `./run-dev.sh spec:types` to invoke [export_openapi.py](../../packages/api/export_openapi.py) (writing [openapi.json](../../packages/api/openapi.json)) and regenerate [api.generated.ts](../../packages/web/src/types/api.generated.ts) via `openapi-typescript`.
3. Import generated types in `packages/web` through feature type aliases (such as `packages/web/src/features/events/types/index.ts`).
4. Contract drift is rejected by `./run-dev.sh spec:verify` (`openapi-typescript --check`).
5. When `ENV=PROD`, FastAPI disables `/openapi.json`, `/docs`, and `/redoc` at runtime (returning `404`), while offline `./run-dev.sh spec:export` remains unaffected in dev/CI.

---

## 4. Frontend Architecture & Unified SPA Hosting

### Web Directory Structure

The frontend follows a feature-sliced layout under `packages/web/src/`:

- `pages/`: Page-level state orchestration ([dispatch-page.tsx](../../packages/web/src/pages/dispatch-page.tsx)).
- `features/events/`: Dispatch feed and responder timeline domain (`api/`, `components/`, `types/`).
- `features/map/`: Leaflet map and incident marker domain (`components/`).
- `components/layout/`: Application shell (`app-layout.tsx`, `app-header.tsx`).
- `components/ui/`: Tailwind CSS v4 + Radix UI primitives (`badge`, `button`, `card`, `input`, `scroll-area`, `select`).
- `lib/`: Shared TanStack Query client ([query-client.ts](../../packages/web/src/lib/query-client.ts)), time/category formatters (`formatters.ts`), and class-name helper (`utils.ts`).
- `types/`: Generated OpenAPI types ([api.generated.ts](../../packages/web/src/types/api.generated.ts)) and generic `ApiError` (`api.ts`).

### Development Proxy vs. Production SPA Hosting

- **Development**: Vite serves on port `5173` and proxies `/events` requests to `VITE_API_URL` (default `http://127.0.0.1:8000` locally or `http://api:8000` in Docker Compose), configured in [vite.config.ts](../../packages/web/vite.config.ts).
- **Production**: `npm run build --prefix packages/web` outputs bundled static assets to `packages/api/static/app`. FastAPI mounts `/static` and registers [spa.py](../../packages/api/routers/spa.py) after API routers:
  - `GET /{full_path:path}` resolves requested asset paths safely inside `APP_DIR` (`candidate.relative_to(APP_DIR.resolve())` rejects traversal with `404`).
  - Reserved OpenAPI/docs paths (`/openapi.json`, `/docs`, `/docs/oauth2-redirect`, `/redoc`) are explicitly rejected with `404` by the SPA catch-all so they never fall back to `index.html` when `ENV=PROD`.
  - Existing files are served via `FileResponse`; unknown client routes fall back to `index.html`.
  - If the frontend bundle has not been built (`index.html` missing), FastAPI returns `404` (`"Frontend not built. Run: npm run build --prefix packages/web"`).

