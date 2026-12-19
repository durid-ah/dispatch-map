import { useEffect, useMemo } from 'react'
import { MapContainer, TileLayer, useMap } from 'react-leaflet'
import 'leaflet/dist/leaflet.css'
import type { EventWithCoords } from '@/features/events/types/index.ts'
import { EventMarker } from '@/features/map/components/event-marker.tsx'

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

type GeocodedEvent = EventWithCoords & { latitude: number; longitude: number }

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

export function DispatchMap({
  events = [],
  selectedEventId = null,
  focusRequest = null,
  onSelectEvent,
  center = DEFAULT_CENTER,
  zoom = DEFAULT_ZOOM,
  className = 'flex-1 h-full min-h-[300px] relative bg-background',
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

        {mappedEvents.map((event) => (
          <EventMarker
            key={event.id}
            event={event}
            isSelected={event.id === selectedEventId}
            onSelect={onSelectEvent}
          />
        ))}
      </MapContainer>
    </div>
  )
}
