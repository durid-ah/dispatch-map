---
feature: interactive-map
title: Interactive Leaflet Dispatch Map & Markers
status: active
packages:
  - packages/web
source_files:
  - packages/web/src/features/map/components/dispatch-map.tsx
  - packages/web/src/features/map/components/event-marker.tsx
  - packages/web/src/pages/dispatch-page.tsx
  - packages/web/src/lib/formatters.ts
  - packages/web/src/index.css
tests: []
---

# Interactive Leaflet Dispatch Map & Markers

## 1. Overview

The interactive map plots geocoded dispatch incidents on an OpenStreetMap Leaflet map centered on Richmond, Virginia. Color-coded pulsing markers reflect call types and stay synchronized with sidebar event selection and camera focus.

## 2. Requirements & Behavior

- `DispatchPage` places `DispatchMap` above `EventList` on mobile (`50%`/`50%` vertical split so both remain visible, including when tapping `"Zoom to event"`) and to its right on `md`+ (`flex-col-reverse md:flex-row`).
- `DispatchMap` initializes `MapContainer` at `[37.5407, -77.436]`, zoom `12`, `scrollWheelZoom={true}`, using OpenStreetMap tiles (`https://{s}.tile.openstreetmap.org/{z}/{x}/{y}.png`).
- `DispatchMap` filters `events` to finite numeric coordinates (`typeof === 'number'`, `!Number.isNaN`).
- `EventMarker` renders a `32x32` `L.divIcon` hit target (`iconAnchor: [16, 16]`, `popupAnchor: [0, -16]`) with a pulsing ring and dot colored by `call_type`:
  - `fire` (`fire`, `alarm`, `smoke`): `#ef4444`
  - `medical` (`med`, `ems`, `cardiac`, `injury`): `#10b981`
  - `traffic` (`traffic`, `accident`, `crash`): `#f59e0b`
  - `police` (fallback): `#3b82f6`
- At zoom `<= 16`, nearby unselected markers of the same rendered color (`fire`, `medical`, `traffic`, `police`, or inactive `#64748b`) within `34px` are grouped into a `34x34` count cluster marker colored to match that zooms in (`+2`, capped at `18`) on click. Inactive clusters use `zIndexOffset: -100` so active clusters sit on top. Leaflet zoom controls and the search clear button use `>= 32px` touch targets.
- Clicking a marker calls `onSelectEvent`, updating `selectedEventId` in `DispatchPage` and opening the incident detail view ([event-details-and-responders.md](event-details-and-responders.md)).
- Events older than 1 hour (`isEventInactive`, `EVENT_INACTIVE_THRESHOLD_MS = 60 * 60 * 1000` in `formatters.ts`) add `marker-inactive`, omit/disable the pulsing ring, render a muted grey dot (`#64748b`), and use a lower `zIndexOffset` (`-100`) so active markers (`0`) render on top. Inactivity recomputes on each 30s poll/re-render with no extra timer.
- Selected markers add `marker-selected` (`zIndexOffset: 100`) without automatically panning or zooming the map viewport; selected inactive markers remain non-blinking and grey while keeping the selection highlight ring.
- `MapController` runs `map.flyTo([latitude, longitude], 15, { duration: 1.2 })` only when given an explicit `focusRequest` (`{ latitude, longitude, nonce }`), triggered by the `"Zoom to event"` button in `EventDetailCard`. Incrementing `nonce` allows repeated clicks to re-trigger the fly-to after panning or zooming away.

## 3. Interfaces & Contracts

- Consumes `EventWithCoords` (`packages/web/src/features/events/types/index.ts`).
- `DispatchMap` (`DispatchMapProps`) passes mapped events to `EventMarker` (`EventMarkerProps`).

## 4. Edge Cases & Failure Modes

| Scenario | Behavior | Outcome |
|---|---|---|
| `null` or `NaN` coordinates | Excluded from `mappedEvents` | Omitted from map without errors; stays in `EventList` |
| Ungeocoded event selected | No `focusRequest` emitted | Viewport unchanged; sidebar shows `⏳ Pending Geocoding` and hides `"Zoom to event"` |
| Empty `events` | `mappedEvents` is `[]` | Renders base tiles centered on Richmond, VA |

## 5. Verification

- `./run-dev.sh spec:verify`
- `./run-dev.sh web`
