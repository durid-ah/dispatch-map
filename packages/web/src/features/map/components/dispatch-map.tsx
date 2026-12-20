import { useEffect, useMemo, useState } from 'react'
import L from 'leaflet'
import { MapContainer, Marker, TileLayer, useMap, useMapEvents } from 'react-leaflet'
import 'leaflet/dist/leaflet.css'
import type { EventWithCoords } from '@/features/events/types/index.ts'
import { EventMarker } from '@/features/map/components/event-marker.tsx'
import {
  getMarkerCategoryInfo,
  INACTIVE_MARKER_COLOR,
  isEventInactive,
} from '@/lib/formatters.ts'

export interface MapFocusRequest {
  latitude: number
  longitude: number
  nonce: number
}

export interface DispatchMapProps {
  events?: EventWithCoords[]
  selectedEventId?: number | null
  focusRequest?: MapFocusRequest | null
  onSelectEvent?: (event: EventWithCoords) => void
  center?: [number, number]
  zoom?: number
  className?: string
}

const DEFAULT_CENTER: [number, number] = [37.5407, -77.436] // Richmond, VA
const DEFAULT_ZOOM = 12
const CLUSTER_RADIUS_PX = 34
const MAX_CLUSTER_ZOOM = 16

type GeocodedEvent = EventWithCoords & { latitude: number; longitude: number }

interface EventCluster {
  key: string
  color: string
  latitude: number
  longitude: number
  events: GeocodedEvent[]
}

function createClusterIcon(count: number, color: string): L.DivIcon {
  return L.divIcon({
    className: 'dispatch-marker-wrapper',
    html: `<div class="dispatch-cluster-marker" style="background-color: ${color};">${count}</div>`,
    iconSize: [34, 34],
    iconAnchor: [17, 17],
  })
}

function MapController({ focusRequest }: { focusRequest?: MapFocusRequest | null }) {
  const map = useMap()

  useEffect(() => {
    if (focusRequest) {
      map.flyTo([focusRequest.latitude, focusRequest.longitude], 15, {
        duration: 1.2,
      })
    }
  }, [map, focusRequest])

  // Leaflet only listens for window resizes; keep tiles filling the container
  // when surrounding layout changes (e.g. a banner being dismissed).
  useEffect(() => {
    const container = map.getContainer()
    const observer = new ResizeObserver(() => map.invalidateSize())
    observer.observe(container)
    return () => observer.disconnect()
  }, [map])

  return null
}

function ClusteredMarkers({
  events,
  selectedEventId,
  onSelectEvent,
}: {
  events: GeocodedEvent[]
  selectedEventId: number | null
  onSelectEvent?: (event: EventWithCoords) => void
}) {
  const map = useMap()
  const [zoom, setZoom] = useState(() => map.getZoom())

  useMapEvents({
    zoomend: () => setZoom(map.getZoom()),
  })

  const clusters = useMemo<EventCluster[]>(() => {
    if (zoom > MAX_CLUSTER_ZOOM) {
      return events.map((event) => {
        const color = isEventInactive(event.time_received)
          ? INACTIVE_MARKER_COLOR
          : getMarkerCategoryInfo(event.call_type).color
        return {
          key: `event-${event.id}`,
          color,
          latitude: event.latitude,
          longitude: event.longitude,
          events: [event],
        }
      })
    }

    const result: Array<EventCluster & { px: number; py: number }> = []
    for (const event of events) {
      const color = isEventInactive(event.time_received)
        ? INACTIVE_MARKER_COLOR
        : getMarkerCategoryInfo(event.call_type).color
      if (event.id === selectedEventId) {
        const pt = map.project([event.latitude, event.longitude], zoom)
        result.push({
          key: `event-${event.id}`,
          color,
          latitude: event.latitude,
          longitude: event.longitude,
          events: [event],
          px: pt.x,
          py: pt.y,
        })
        continue
      }

      const pt = map.project([event.latitude, event.longitude], zoom)
      const match = result.find(
        (c) =>
          c.color === color &&
          !(c.events.length === 1 && c.events[0].id === selectedEventId) &&
          Math.hypot(c.px - pt.x, c.py - pt.y) < CLUSTER_RADIUS_PX,
      )

      if (match) {
        const n = match.events.length
        match.latitude = (match.latitude * n + event.latitude) / (n + 1)
        match.longitude = (match.longitude * n + event.longitude) / (n + 1)
        match.px = (match.px * n + pt.x) / (n + 1)
        match.py = (match.py * n + pt.y) / (n + 1)
        match.events.push(event)
        match.key = `cluster-${match.color}-${match.events[0].id}-${match.events.length}`
      } else {
        result.push({
          key: `event-${event.id}`,
          color,
          latitude: event.latitude,
          longitude: event.longitude,
          events: [event],
          px: pt.x,
          py: pt.y,
        })
      }
    }

    return result
  }, [events, map, selectedEventId, zoom])

  return (
    <>
      {clusters.map((cluster) =>
        cluster.events.length === 1 ? (
          <EventMarker
            key={cluster.events[0].id}
            event={cluster.events[0]}
            isSelected={cluster.events[0].id === selectedEventId}
            onSelect={onSelectEvent}
          />
        ) : (
          <Marker
            key={cluster.key}
            position={[cluster.latitude, cluster.longitude]}
            icon={createClusterIcon(cluster.events.length, cluster.color)}
            zIndexOffset={cluster.color === INACTIVE_MARKER_COLOR ? -100 : 0}
            eventHandlers={{
              click: () => {
                map.flyTo([cluster.latitude, cluster.longitude], Math.min(zoom + 2, 18), {
                  duration: 0.6,
                })
              },
            }}
          />
        ),
      )}
    </>
  )
}

export function DispatchMap({
  events = [],
  selectedEventId = null,
  focusRequest = null,
  onSelectEvent,
  center = DEFAULT_CENTER,
  zoom = DEFAULT_ZOOM,
  className = 'flex-1 min-h-0 h-full relative bg-background',
}: DispatchMapProps) {
  const mappedEvents = useMemo(() => {
    return events.filter(
      (ev): ev is GeocodedEvent =>
        typeof ev.latitude === 'number' &&
        typeof ev.longitude === 'number' &&
        !Number.isNaN(ev.latitude) &&
        !Number.isNaN(ev.longitude),
    )
  }, [events])

  return (
    <div className={className}>
      <MapContainer
        center={center}
        zoom={zoom}
        scrollWheelZoom={true}
        className="h-full w-full bg-background"
      >
        <TileLayer
          attribution='&copy; <a href="https://www.openstreetmap.org/copyright">OpenStreetMap</a>'
          url="https://{s}.tile.openstreetmap.org/{z}/{x}/{y}.png"
        />

        <MapController focusRequest={focusRequest} />

        <ClusteredMarkers
          events={mappedEvents}
          selectedEventId={selectedEventId}
          onSelectEvent={onSelectEvent}
        />
      </MapContainer>
    </div>
  )
}
