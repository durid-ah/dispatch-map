import { useEffect, useMemo, useRef } from 'react'
import L from 'leaflet'
import { Marker } from 'react-leaflet'
import type { EventWithCoords } from '@/features/events/types/index.ts'
import {
  getMarkerCategoryInfo,
  INACTIVE_MARKER_COLOR,
  isEventInactive,
} from '@/lib/formatters.ts'

export interface EventMarkerProps {
  event: EventWithCoords & { latitude: number; longitude: number }
  isSelected?: boolean
  onSelect?: (event: EventWithCoords) => void
}

function createMarkerIcon(
  callType: string,
  isSelected: boolean,
  isInactive: boolean,
): L.DivIcon {
  const { color, category } = getMarkerCategoryInfo(callType)
  const selectedClass = isSelected ? 'marker-selected' : ''
  const inactiveClass = isInactive ? 'marker-inactive' : ''
  const dotColor = isInactive ? INACTIVE_MARKER_COLOR : color
  const pulseHtml = isInactive
    ? ''
    : `<span class="marker-pulse" style="--pulse-color: ${color};"></span>`

  return L.divIcon({
    className: `dispatch-marker-wrapper ${selectedClass} ${inactiveClass}`.trim(),
    html: `
      <div class="dispatch-marker-pin marker-${category}">
        ${pulseHtml}
        <span class="marker-dot" style="background-color: ${dotColor};"></span>
      </div>
    `,
    iconSize: [32, 32],
    iconAnchor: [16, 16],
    popupAnchor: [0, -16],
  })
}

export function EventMarker({ event, isSelected = false, onSelect }: EventMarkerProps) {
  const markerRef = useRef<L.Marker | null>(null)
  const isInactive = isEventInactive(event.time_received)

  const icon = useMemo(
    () => createMarkerIcon(event.call_type, isSelected, isInactive),
    [event.call_type, isSelected, isInactive],
  )

  useEffect(() => {
    if (isSelected && markerRef.current) {
      markerRef.current.openPopup()
    }
  }, [isSelected])

  const label = `${event.call_type} at ${event.location}`
  const zIndexOffset = isSelected ? 100 : isInactive ? -100 : 0

  return (
    <Marker
      ref={markerRef}
      position={[event.latitude, event.longitude]}
      icon={icon}
      alt={label}
      title={label}
      zIndexOffset={zIndexOffset}
      eventHandlers={{
        click: () => onSelect?.(event),
      }}
    >
    </Marker>
  )
}
