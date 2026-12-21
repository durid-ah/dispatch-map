---
feature: events-feed
title: Dispatch Events API & Searchable Live Feed
status: active
packages:
  - packages/api
  - packages/web
  - packages/db
source_files:
  - packages/api/routers/events.py
  - packages/api/services/event_service.py
  - packages/api/schemas.py
  - packages/web/src/pages/dispatch-page.tsx
  - packages/web/src/components/layout/app-header.tsx
  - packages/web/src/components/layout/app-layout.tsx
  - packages/web/src/features/events/api/get-events.ts
  - packages/web/src/features/events/api/use-events-query.ts
  - packages/web/src/features/events/api/query-keys.ts
  - packages/web/src/features/events/types/index.ts
  - packages/web/src/features/events/components/event-list.tsx
  - packages/web/src/features/events/components/event-card.tsx
  - packages/web/src/lib/formatters.ts
  - packages/web/src/lib/query-client.ts
tests:
  - packages/api/tests/test_api.py
---

# Dispatch Events API & Searchable Live Feed

## 1. Overview

The events feed exposes recent CAD calls via `GET /events` and renders a live-polling, searchable sidebar. Unmapped incidents show pending geocoding status.

## 2. Requirements & Behavior

- **Query & Ordering**: Outer-joins `Event` and `Location` (`Event.location_id == Location.id`), filters `time_received >= now(UTC) - hours` (float, default `1`, `0.5–168`), sorts `time_received DESC`, and retains `null` coordinates when unmapped.
- **Polling & Header**: `DispatchPage` defaults `hours=1`; `useEventsQuery` polls every `30s` (`refetchInterval: 30_000`, `staleTime: 30_000`, `refetchOnWindowFocus: false`, `retry: 2`). `AppHeader` shows `911 Dispatch` / `Active Emergency CAD Calls`, pulsing `LIVE` and `<count> Calls` badges, lookback `<Select>` (`0.5`: `Past 30 Minutes`, `1`: `Past 1 Hour`, `6`: `Past 6 Hours`, `12`: `Past 12 Hours`, `24`: `Past 24 Hours`, `48`: `Past 48 Hours`, `168`: `Past 7 Days`; changing updates `hours` and clears `selectedEventId`), and refresh button (`refetch()`, disabled/spinning while `isFetching`).
- **Sidebar & Cards**: `EventList` (`320–440px`; `390px` at `md`) offers case-insensitive substring search (`aria-label="Search dispatch events"`) over `call_type` and `location`, `X` clear button, count (`"{filtered} of {total} calls"` or `"{total} calls recorded"`), and scrollable `EventCard` list (`searchQuery` persists across [event-details-and-responders.md](event-details-and-responders.md) navigation).
- **Card Rendering**: `EventCard` (`role="button"`, `tabIndex={0}`, `Enter`/`Space`, `aria-pressed={isSelected}`, `data-event-id={event.id}`) renders a wrapping category badge (`fire`, `medical`, `traffic`, `police`), relative timestamp (`toLocaleString()` tooltip), `location`, and `📍 Mapped` (both coords non-null) or `⏳ Pending`. Events older than 1 hour (`isEventInactive`) stay in chronological order with muted/greyed-out card, category badge, location, and mapped badge styling (no extra `"Inactive"` label), while retaining the selection border/ring highlight when selected.

## 3. Interfaces & Contracts

- **API**: `GET /events?hours=1` -> `200 OK` (`list[EventWithCoords]`) | `422 Unprocessable Entity`.
- **Schemas**: `EventWithCoords` (`packages/api/schemas.py` -> `packages/web/src/types/api.generated.ts`).
- **DB**: `Event`, `Location` ([architecture.md](../architecture.md)).
- **Query Key**: `eventKeys.list({ hours })` (`['events', 'list', { hours }]`).

## 4. Edge Cases & Failure Modes

| Scenario | Behavior | Outcome / UX |
|---|---|---|
| `hours` outside `0.5..168` | `Query(ge=0.5, le=168)` rejects | `422 Unprocessable Entity` |
| Initial load (`isLoading`) | Query pending | Spinner, `"Fetching dispatch events..."` |
| Request fails (`isError`) | Retries twice, then fails | Error, `"Retry"` (`refetch()`) |
| Empty window | Returns `[]` | `"No incidents recorded in this timeframe"` |
| No search matches | Filter yields `[]` | `No calls matching "<query>"` |
| Missing coordinates | Outer join keeps row | `⏳ Pending` badge |

## 5. Verification

```bash
uv run python -m unittest discover packages/api/tests
./run-dev.sh spec:verify
```
