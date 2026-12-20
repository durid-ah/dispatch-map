---
feature: event-details-and-responders
title: Event Details View & Responders Timeline
status: active
packages:
  - packages/api
  - packages/web
  - packages/db
source_files:
  - packages/api/routers/events.py
  - packages/api/services/event_service.py
  - packages/api/schemas.py
  - packages/web/src/features/events/api/get-event-responders.ts
  - packages/web/src/features/events/api/use-event-responders-query.ts
  - packages/web/src/features/events/api/query-keys.ts
  - packages/web/src/features/events/types/index.ts
  - packages/web/src/features/events/components/event-detail-card.tsx
  - packages/web/src/features/events/components/responder-card.tsx
  - packages/web/src/features/events/components/event-list.tsx
  - packages/web/src/pages/dispatch-page.tsx
  - packages/web/src/lib/formatters.ts
tests:
  - packages/api/tests/test_api.py
---

# Event Details View & Responders Timeline

## 1. Overview

Selecting an incident from the feed or map transitions the sidebar to a full-height detail view showing incident metadata and chronological responder status timelines. Responder history loads on demand and polls periodically; closing restores the filtered feed.

## 2. Requirements & Behavior

- **Backend Lookup & Ordering**: Looks up incidents by 64-character SHA-256 `external_id` (not surrogate `events.id`). Single outer join orders by `Responder.created_at ASC`, `Responder.id ASC`, `ResponderStatusEvent.created_at ASC`, `ResponderStatusEvent.status_order ASC`. Excludes surrogate keys (`id`, `event_id`, `responder_id`) and computed `current_status`.
- **View Transitions & Polling**: `EventList` renders `EventDetailCard` when `activeEvent` is non-null, retaining `searchQuery`. Top bar shows `"All calls"` (`aria-label="Back to all calls"`, left arrow) and relative timestamp (no `'✕'` close or external ID copy). Changing `AppHeader` `hours` clears `selectedEventId`. `useEventRespondersQuery` runs when `externalId` is truthy (`staleTime: 15_000`, `refetchInterval: 30_000`).
- **Incident & Responder Cards**:
  - Overview card: uppercase category-colored call-type badge, full street `location`, `formatFullDateTime`, coordinate badge (`📍 <lat.toFixed(4)>, <lng.toFixed(4)>` or `⏳ Pending Geocoding`), and a small `"Zoom to event"` button opposite the coordinate badge when the event has valid coordinates (calls `onCenterOnMap` to fly the map to `[latitude, longitude]` at zoom `15`, duration `1.2s`; hidden for ungeocoded events). Events older than 1 hour (`isEventInactive`) apply muted/greyed-out styling to the overview card, call-type badge, location, and coordinate badge (no extra `"Inactive"` label).
  - Units header: `"{count} Unit"` / `"{count} Units"` once loaded.
  - `ResponderCard`: `unit`, `agency`, optional `dispatch_area` badges; sorts `statuses` by `status_order ASC`, `created_at ASC`; current status badge from last entry (default `ASSIGNED`): `ARRIVED` (emerald), `ENROUTE` (amber), `DISPATCHED` (sky), muted fallback.
  - Vertical stepper: status label, exact local timestamp (`formatExactTime`), step-to-step elapsed duration (`formatElapsedDuration`: `+Xs` or `+Xm Ys`).

## 3. Interfaces & Contracts

- **API**: `GET /events/{external_id}/responders` -> `200 OK` (`EventRespondersEnvelope`, `ResponderRead`, `ResponderStatusRead`), `404 Not Found` (`{"detail": "Event not found"}`), `422 Unprocessable Entity`.
- **DB**: Reads `Event`, `Responder`, `ResponderStatusEvent` (`packages/db/src/db/models.py`; [architecture.md](../architecture.md)).
- **Frontend**: Query key `['events', 'responders', externalId]` (`eventKeys.responders(externalId)`); `getEventResponders` throws `"Event not found: <externalId>"` on 404.

## 4. Edge Cases & Failure Modes

| Scenario | System Behavior | Expected UX |
|---|---|---|
| Unknown `external_id` | HTTP `404` | Throws `"Event not found: <externalId>"` |
| Zero responders | `200 OK`, `responders: []` | `"No units dispatched"` card |
| Zero `status_events` | Empty `statuses: []` | `ASSIGNED` badge; `"No status progression recorded"` |
| Query loading | `isLoading: true` | Spinner + `"Fetching responding units…"` |
| Query error | `isError: true` | Error panel + `"Retry"` (`refetch()`) |
| Global `Escape` or `"All calls"` | Clears `selectedEventId` | Restores `EventList` with `searchQuery` |

## 5. Verification

- `uv run python -m unittest discover packages/api/tests`
- `./run-dev.sh spec:verify`
