---
feature: active-calls-ingestion
title: Active Calls Ingestion & Status Tracking
status: active
packages:
  - packages/db
  - performance/dispatch-consumer
  - packages/migrations
source_files:
  - packages/db/src/db/models.py
  - performance/dispatch-consumer/src/main.rs
  - performance/dispatch-consumer/src/config.rs
  - performance/dispatch-consumer/src/models.rs
  - performance/dispatch-consumer/src/db.rs
  - performance/dispatch-consumer/src/processor.rs
  - performance/dispatch-consumer/src/parser.rs
  - performance/dispatch-consumer/src/scraper.rs
tests:
  - packages/db/tests/test_models.py
  - performance/dispatch-consumer/tests/domain_tests.rs
  - performance/dispatch-consumer/tests/http_config_tests.rs
  - performance/dispatch-consumer/tests/db_processor_tests.rs
---

# Active Calls Ingestion & Status Tracking

## 1. Overview

Polls Richmond's Active Calls HTML feed every `45` seconds (configurable via `POLL_INTERVAL_SECONDS`), parses incident and unit rows in Rust (`performance/dispatch-consumer`), and groups responders under deterministic incident IDs. Geocodes unique locations outside any open DB transaction and persists monotonic responder status progressions to PostgreSQL in one atomic transaction per poll.

## 2. Requirements & Behavior

- Polls `ACTIVE_CALLS_URL` every `POLL_INTERVAL_SECONDS` (default `45`s; `30`s HTTP timeout, `USER_AGENT` header); requires a 2xx response. Handles `SIGINT`/`SIGTERM` gracefully and isolates per-poll errors.
- Extracts optional timestamp (`As of <timestamp> - This page will refresh every 45 seconds`) and `<table id="tblActiveCallsListing"><tbody>` rows of 7 ordered columns: `time_received` (`%m/%d/%Y %H:%M`, parsed as `America/New_York` and converted to UTC), `agency`, `dispatch_area`, `unit`, `call_type`, `location`, `status`.
- Computes `external_id` as `sha256(f"{time_received}|{call_type}|{location}")`.
- Deduplicates snapshot rows by `(external_id, unit, agency, dispatch_area, status)`, then groups by `external_id` and `(unit, agency, dispatch_area)`, sorting unique statuses ascending by `STATUS_ORDER` (`DISPATCHED=1`, `ENROUTE=2`, `ARRIVED=3`, unknown `0`).
- Uses a persistent `sqlx::PgPool` per worker process:
  1. Batch-fetches existing `events` by `external_id` and existing `locations` by `raw_text` outside any transaction.
  2. Resolves missing location coordinates via Nominatim ([location-geocoding.md](location-geocoding.md)) **outside** any open DB transaction.
  3. Opens a single transaction per poll to upsert `locations`, insert new `events`/`responders`/initial `responder_status_events` for unseen `external_id` values, and for existing `events` insert unseen `(unit, agency, dispatch_area)` `responders` or append `responder_status_events` only when incoming `status_order` exceeds the highest stored `status_order` (or none exists). When cloud sync is enabled ([consumer-cloud-sync.md](consumer-cloud-sync.md)), any non-empty delta is enqueued into `sync_outbox` in the same transaction.

## 3. Interfaces & Contracts

- **Config**: `DB_URL`, `ACTIVE_CALLS_URL`, `USER_AGENT` (fallback `dispatch-map/0.1`), `POLL_INTERVAL_SECONDS` (default `45`), `RUST_LOG` (default `info`), and optional cloud sync vars (`API_INGEST_URL`, `INGEST_API_KEY`).
- **DB Tables**: `Location`, `Event`, `Responder`, `ResponderStatusEvent` ([architecture.md](../architecture.md)).

## 4. Edge Cases & Failure Modes

| Scenario | System Behavior | Outcome |
|---|---|---|
| HTTP timeout, non-2xx status, or missing `#tblActiveCallsListing` / `tbody` | Logs error, aborts poll | No writes; retries after `POLL_INTERVAL_SECONDS` |
| Row has `!= 7` `<td>` cells | Skips row | Partial/spacer rows ignored |
| Invalid `time_received` (`%m/%d/%Y %H:%M`) | Logs warning, skips event | Other valid events still commit |
| DB write error | Rolls back transaction, logs error | Zero partial writes; worker stays alive |
| Duplicate `(external_id, unit, agency, dispatch_area, status)` in snapshot | Filtered during grouping | No redundant status events |
| Incoming `status_order` ≤ highest stored `status_order` | Skips insert | Strictly monotonic status history |

## 5. Verification

- `./run-dev.sh spec:verify`
- `uv run python -m unittest discover packages/db/tests`
- `cargo test --manifest-path performance/Cargo.toml -p dispatch-consumer`
- `TEST_DATABASE_URL=... cargo test --manifest-path performance/Cargo.toml -p dispatch-consumer -- --ignored`

