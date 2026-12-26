---
feature: location-geocoding
title: Location Normalization & Nominatim Geocoding
status: active
packages:
  - packages/db
  - performance/dispatch-consumer
source_files:
  - performance/dispatch-consumer/src/geocoder.rs
  - performance/dispatch-consumer/src/processor.rs
  - performance/dispatch-consumer/src/db.rs
  - performance/dispatch-consumer/src/config.rs
  - packages/db/src/db/models.py
tests:
  - performance/dispatch-consumer/tests/domain_tests.rs
  - performance/dispatch-consumer/tests/http_config_tests.rs
---

# Location Normalization & Nominatim Geocoding

## 1. Overview

The Rust consumer normalizes Richmond CAD street and intersection strings and resolves WGS84 coordinates via Nominatim outside any open database transaction. Coordinates cache in PostgreSQL; unresolved locations persist without coordinates.

## 2. Requirements & Behavior

### CAD Location Normalization
Transforms raw CAD text sequentially:
1. Trims whitespace.
2. Strips trailing `RICH` (case-insensitive).
3. Strips block markers (`2600-BLK`, `2600 BLK`) to street number (`2600`).
4. Replaces `/` with ` and `.
5. Lowercases ordinals (`1ST`, `2ND`, `3RD`, `4TH` -> `1st`–`4th`).
6. Expands directionals (`N`, `S`, `E`, `W`, `NE`, `NW`, `SE`, `SW`) and suffixes (`ST`, `AVE`, `RD`, `BLVD`, `DR`, `LN`, `CT`, `PL`, `CIR`, `TER`, `PKWY`, `HWY`, `TPKE`, `TP`, `EXPY`, `ALY`).
7. Appends `GEOCODE_CITY` if absent.

### Bounded Nominatim Search
`GET` `NOMINATIM_URL` (`15`s timeout): params `q=<normalized_query>`, `format=json`, `limit=1`, `countrycodes=us`, `viewbox=-77.65,37.65,-77.25,37.40`, `bounded=1`; headers `User-Agent` (`USER_AGENT` or `"dispatch-map/0.1"`), `Accept-Language: en`.

### Three-Tier Caching
Ingestion ([active-calls-ingestion.md](active-calls-ingestion.md)) deduplicates lookups across three tiers:
1. **Batch set**: Deduplicates unique `raw_text` values per poll.
2. **PostgreSQL `locations`**: Batch-reads `raw_text` before geocoding; skips Nominatim if coordinates exist, else upserts the row and saves resolved coordinates in the poll transaction.
3. **Bounded TTL negative cache**: In-memory cache (`24h` TTL, `10,000` max entries, oldest-entry eviction) records empty HTTP `200 OK` (`[]`) queries only, skipping them until expiry.

## 3. Interfaces & Contracts

- **Config**: `NOMINATIM_URL` (default `http://localhost:8091/search`; Docker: `http://nominatim-api:8080/search`), `GEOCODE_CITY` (default `"Richmond, VA"`), `USER_AGENT` (fallback `"dispatch-map/0.1"`).
- **Docker Compose (`nominatim-api` + shared `db`)**: `NOMINATIM_PASSWORD` (default `nominatim`; unprivileged login role), `NOMINATIM_VERSION` (default `5.3`), `NOMINATIM_PORT` (default `8091`), `NOMINATIM_DUMP` (default `./nominatim.dump`, gitignored custom-format `pg_restore` dump mounted read-only on first-time init).
- **Database**: `locations` ([architecture.md](../architecture.md)): `raw_text` (`UNIQUE`), nullable `latitude`/`longitude` (`double precision`), `created_at`, `updated_at`. Shared PostgreSQL 18 + PostGIS container hosts both `dispatch_map` and `nominatim` (`postgis`, `hstore`).

## 4. Edge Cases & Failure Modes

| Scenario | Behavior | Outcome / UX |
|---|---|---|
| Empty/whitespace normalized query | Skips Nominatim | Null coordinates; UI: `⏳ Pending` |
| Nominatim returns `200 OK` with `[]` | Stored in 24h TTL negative cache | Skipped until TTL expiry or eviction; null coordinates |
| HTTP error, timeout, invalid JSON | Logged; **not** negative-cached | Retried on future polls |
| Missing/non-numeric `lat`/`lon` | Logged | Remains ungeocoded; poll continues |
| `NOMINATIM_DUMP` missing on first boot | Docker creates an empty directory; `13-nominatim-restore.sh` logs a warning and skips restore | `nominatim` DB starts empty until volume is recreated with a valid dump |
| Existing Postgres volume on upgrade | `/docker-entrypoint-initdb.d/` scripts do not re-run | Requires `docker compose down -v` so `nominatim` role, DB, and dump initialize |

## 5. Verification

- `cargo test --manifest-path performance/Cargo.toml -p dispatch-consumer`
- Verify against local Nominatim (`locations` coordinates, `⏳ Pending` / `📍 Mapped` UI).
