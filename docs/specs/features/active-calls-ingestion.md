---
feature: active-calls-ingestion
title: Active Calls Ingestion & Status Tracking
status: active
packages:
  - packages/db
  - packages/dispatch-consumer
  - packages/migrations
source_files:
  - packages/db/src/db/models.py
  - packages/dispatch-consumer/main.py
  - packages/dispatch-consumer/config.py
  - packages/dispatch-consumer/models.py
  - packages/dispatch-consumer/database.py
  - packages/dispatch-consumer/processor.py
  - packages/dispatch-consumer/parser/__init__.py
  - packages/dispatch-consumer/scraper/__init__.py
  - packages/dispatch-consumer/scraper/richmond_active_calls.py
tests:
  - packages/db/tests/test_models.py
  - packages/dispatch-consumer/tests/test_parser.py
---

# Active Calls Ingestion & Status Tracking

## 1. Overview

Polls Richmond's Active Calls HTML feed every 45 seconds, parses incident and unit rows, and groups responders under deterministic incident IDs. Geocodes unique locations and persists monotonic responder status progressions to PostgreSQL in one transaction per poll.

## 2. Requirements & Behavior

- Polls `ACTIVE_CALLS_URL` every `45`s (`30.0`s HTTP timeout, `USER_AGENT` header); requires a 2xx response.
- Extracts optional timestamp (`As of <timestamp> - This page will refresh every 45 seconds`) and `<table id="tblActiveCallsListing"><tbody>` rows of 7 ordered columns: `time_received` (`%m/%d/%Y %H:%M`, parsed as `America/New_York` and converted to UTC), `agency`, `dispatch_area`, `unit`, `call_type`, `location`, `status`.
- Computes `external_id` as `sha256(f"{time_received}|{call_type}|{location}")`.
- Deduplicates snapshot rows by `(external_id, unit, agency, dispatch_area, status)`, then groups by `external_id` and `(unit, agency, dispatch_area)`, sorting unique statuses ascending by `STATUS_ORDER` (`DISPATCHED=1`, `ENROUTE=2`, `ARRIVED=3`, unknown `0`).
- Executes one DB transaction per poll (commits at end, rolls back on error):
  1. Batch-fetches existing `Event` rows by `external_id`.
  2. Resolves and caches `Location` rows and coordinates ([location-geocoding.md](location-geocoding.md)) per unique location.
  3. Inserts new `Event`, `Responder`, and initial `ResponderStatusEvent` rows for unseen `external_id` values.
  4. For existing `Event` rows, inserts unseen `(unit, agency, dispatch_area)` `Responder` rows with initial statuses, and appends `ResponderStatusEvent` rows for existing responders only when incoming `status_order` exceeds their highest stored `status_order` (or none exists).

## 3. Interfaces & Contracts

- **Config**: `DB_URL`, `ACTIVE_CALLS_URL`, `USER_AGENT`.
- **DB Tables**: `Location`, `Event`, `Responder`, `ResponderStatusEvent` ([architecture.md](../architecture.md)).

## 4. Edge Cases & Failure Modes

| Scenario | System Behavior | Outcome |
|---|---|---|
| HTTP timeout, non-2xx status, or missing `#tblActiveCallsListing` / `tbody` | Logs error, aborts poll | No writes; retries in `45s` |
| Row has `!= 7` `<td>` cells | Skips row | Partial/spacer rows ignored |
| Invalid `time_received` (`%m/%d/%Y %H:%M`) or DB write error | Aborts poll, rolls back transaction | Zero partial writes; worker stays alive |
| Duplicate `(external_id, unit, agency, dispatch_area, status)` in snapshot | Filtered during grouping | No redundant status events |
| Incoming `status_order` ≤ highest stored `status_order` | Skips insert | Strictly monotonic status history |

## 5. Verification

- `./run-dev.sh spec:verify`
- `uv run python -m unittest discover packages/db/tests`
- `uv run python -m unittest discover packages/dispatch-consumer/tests`

