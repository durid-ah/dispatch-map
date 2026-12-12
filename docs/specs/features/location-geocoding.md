---
feature: location-geocoding
title: Location Normalization & Nominatim Geocoding
status: active
packages:
  - packages/db
  - packages/dispatch-consumer
source_files:
  - packages/dispatch-consumer/geocoder.py
  - packages/dispatch-consumer/processor.py
  - packages/dispatch-consumer/database.py
  - packages/dispatch-consumer/config.py
  - packages/db/src/db/models.py
tests: []
---

# Location Normalization & Nominatim Geocoding

## 1. Overview

The pipeline normalizes Richmond CAD street and intersection strings and resolves WGS84 coordinates via Nominatim. Coordinates cache in PostgreSQL; unresolved locations persist without coordinates.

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
`GET` `NOMINATIM_URL` (`15.0`s timeout): params `q=<normalized_query>`, `format=json`, `limit=1`, `countrycodes=us`, `viewbox=-77.65,37.65,-77.25,37.40`, `bounded=1`; headers `User-Agent` (`USER_AGENT` or `"dispatch-map/0.1"`), `Accept-Language: en`.

### Three-Tier Caching
Ingestion ([active-calls-ingestion.md](active-calls-ingestion.md)) deduplicates lookups across three tiers:
1. **Batch map**: Deduplicates per poll.
2. **PostgreSQL `locations`**: Looks up/inserts `raw_text`; skips Nominatim if coordinates exist, else saves them and refreshes `updated_at`.
3. **Negative cache**: Process-lifetime set records `[]` queries, skipping them on 45s polls.

## 3. Interfaces & Contracts

- **Config**: `NOMINATIM_URL` (default `http://localhost:8091/search`; Docker: `http://host.docker.internal:8091/search`), `GEOCODE_CITY` (default `"Richmond, VA"`), `USER_AGENT`.
- **Database**: `locations` ([architecture.md](../architecture.md)): `raw_text` (`UNIQUE`), nullable `latitude`/`longitude` (`double precision`), `created_at`, `updated_at`.

## 4. Edge Cases & Failure Modes

| Scenario | Behavior | Outcome / UX |
|---|---|---|
| Empty/whitespace normalized query | Skips Nominatim | Null coordinates; UI: `⏳ Pending` |
| Nominatim returns `[]` | Negative-cached | Skipped until restart; null coordinates |
| HTTP error, timeout, invalid JSON | Logged; not negative-cached | Retried on future polls |
| Missing/non-numeric `lat`/`lon` | Logged | Remains ungeocoded; poll continues |

## 5. Verification

No automated tests (`tests: []`). Verify manually against local Nominatim (`locations` coordinates, `⏳ Pending` / `📍 Mapped` UI).
