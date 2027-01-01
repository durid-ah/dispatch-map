---
feature: consumer-cloud-sync
title: Consumer Transactional Outbox & Cloud Sync
status: active
packages:
  - performance/dispatch-consumer
source_files:
  - performance/dispatch-consumer/migrations/0001_sync_outbox.sql
  - performance/dispatch-consumer/src/config.rs
  - performance/dispatch-consumer/src/outbox.rs
  - performance/dispatch-consumer/src/processor.rs
  - performance/dispatch-consumer/src/sync_worker.rs
  - performance/dispatch-consumer/src/main.rs
tests:
  - performance/dispatch-consumer/tests/http_config_tests.rs
  - performance/dispatch-consumer/tests/outbox_delta_tests.rs
  - performance/dispatch-consumer/tests/outbox_tests.rs
  - performance/dispatch-consumer/tests/sync_worker_tests.rs
---

# Consumer Transactional Outbox & Cloud Sync

## 1. Overview

Extends `performance/dispatch-consumer` with opt-in cloud synchronization. When `API_INGEST_URL` and `INGEST_API_KEY` are configured, the consumer maintains a consumer-owned `sync_outbox` table and atomically enqueues each poll cycle's self-contained JSON delta in the same PostgreSQL transaction as its local dispatch writes.

## 2. Requirements & Behavior

- **Opt-in configuration**:
  - When neither `API_INGEST_URL` nor `INGEST_API_KEY` is set, the consumer runs in single-DB mode without creating `sync_outbox` or enqueueing deltas.
  - Setting only one of the two fails fast at startup (`PartialSyncConfig`).
  - `API_INGEST_URL` must be a valid `http://` or `https://` URL with a host; when `ENV=PROD`, `https://` is required.
  - `INGEST_API_KEY` is wrapped in a redacted type (`[REDACTED]` in `Debug`) and never logged or stored in `sync_outbox`.
- **Consumer-owned schema**: On startup with sync enabled, `outbox::ensure_schema` executes `0001_sync_outbox.sql` (`CREATE TABLE IF NOT EXISTS sync_outbox` and `ix_sync_outbox_status_next_id`). Shared Alembic migrations (`packages/migrations`) are untouched so cloud databases and Alembic autogenerate never see `sync_outbox`.
- **Transactional delta enqueue**: `process_grouped_events_with_sync` captures newly geocoded/updated location coordinates, created events, created responders, and appended status events into a self-contained `SyncDelta`, inserting one row into `sync_outbox` before `tx.commit()`. No-op poll cycles skip enqueueing.
- **Background FIFO drain worker**: When sync is enabled, a dedicated Tokio task (`sync_worker::run`) drains `sync_outbox` (`status = 'pending' ORDER BY id ASC LIMIT 1`) on `Notify` wakeup or a `60s` idle timer without blocking the `45s` scrape/geocode loop:
  - Strict head-of-line FIFO: if the head row's `next_attempt_at` is in the future, the worker waits rather than skipping ahead, preserving monotonic status ordering.
  - `2xx`: deletes the outbox row immediately.
  - `429`, `5xx`, or network/timeout errors: increments `attempt_count` and reschedules with capped exponential backoff (`min(2s * 2^attempt, 300s)`) plus jitter.
  - `401`/`403` (auth) or `404`/`405`/`3xx` (misconfig): logs a loud error without the token and retries slowly (`300s` + jitter).
  - `400`/`413`/`422` (non-retryable `4xx`): marks `status = 'failed'` (dead-letter) so newer rows continue draining.
  - Stores only sanitized, truncated (`<= 200` chars) `last_error` summaries (`HTTP <code>` or `network: timeout|connect|request`).

## 3. Interfaces & Contracts

- **Config**: `API_INGEST_URL` (full endpoint URL, e.g. `https://host/ingest/events`), `INGEST_API_KEY`.
- **Table**: `sync_outbox(id, payload, status, attempt_count, next_attempt_at, last_error, created_at)` indexed on `(status, next_attempt_at, id)`.
- **Payload**: Matches `IngestBatch` in [cloud-ingest-api.md](cloud-ingest-api.md).

## 4. Edge Cases & Failure Modes

| Scenario | System Behavior | Outcome |
|---|---|---|
| Only one sync env var set | Startup config validation fails | Exits with `PartialSyncConfig` |
| `ENV=PROD` with `http://` ingest URL | Startup config validation fails | Exits with `InsecureIngestUrl` |
| Poll cycle produces no DB changes | `SyncDeltaBuilder::is_changed()` is false | No `sync_outbox` row inserted |
| Poll transaction fails and rolls back | Outbox insert is in the same transaction | Zero partial dispatch or outbox rows |

## 5. Verification

- `cargo test --manifest-path performance/Cargo.toml -p dispatch-consumer`
- `TEST_DATABASE_URL=... cargo test --manifest-path performance/Cargo.toml -p dispatch-consumer -- --ignored`
- `./run-dev.sh spec:verify`
