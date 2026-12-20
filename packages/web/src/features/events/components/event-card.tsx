import { MapPin } from 'lucide-react'
import { Badge } from '@/components/ui/badge.tsx'
import { Card } from '@/components/ui/card.tsx'
import type { EventWithCoords } from '@/features/events/types/index.ts'
import {
  formatRelativeTime,
  getCallCategoryVariant,
  isEventInactive,
} from '@/lib/formatters.ts'
import { cn } from '@/lib/utils.ts'

export interface EventCardProps {
  event: EventWithCoords
  isSelected?: boolean
  onSelect?: (event: EventWithCoords) => void
}

export function EventCard({
  event,
  isSelected = false,
  onSelect,
}: EventCardProps) {
  const hasCoords = event.latitude !== null && event.longitude !== null
  const relativeTime = formatRelativeTime(event.time_received)
  const categoryVariant = getCallCategoryVariant(event.call_type)
  const isInactive = isEventInactive(event.time_received)

  const handleClick = () => {
    onSelect?.(event)
  }

  const handleKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault()
      onSelect?.(event)
    }
  }

  return (
    <Card
      role="button"
      tabIndex={0}
      aria-pressed={isSelected}
      data-event-id={event.id}
      onClick={handleClick}
      onKeyDown={handleKeyDown}
      className={cn(
        'cursor-pointer p-3 transition-all hover:bg-accent/40 hover:border-slate-600 space-y-2 select-none border-border/70 min-w-0 max-w-full overflow-hidden',
        isInactive && 'opacity-65 bg-card/50',
        isSelected &&
          'bg-accent/70 border-primary ring-1 ring-primary shadow-sm',
      )}
    >
      <div className="flex items-start justify-between gap-2 min-w-0 max-w-full">
        <Badge
          variant={isInactive ? 'outline' : categoryVariant}
          className={cn(
            'max-w-full min-w-0 text-[11px] font-semibold tracking-wide leading-snug break-words whitespace-normal',
            isInactive && 'bg-muted text-muted-foreground border-border',
          )}
        >
          <span className="min-w-0 break-words">{event.call_type}</span>
        </Badge>
        <span
          className="text-[11px] text-muted-foreground whitespace-nowrap shrink-0 mt-0.5"
          title={new Date(event.time_received).toLocaleString()}
        >
          {relativeTime}
        </span>
      </div>

      <div className="flex items-start gap-1.5 text-xs text-muted-foreground min-w-0">
        <MapPin className="h-3.5 w-3.5 shrink-0 mt-0.5 text-muted-foreground/80" />
        <span
          className={cn(
            'min-w-0 break-words font-medium leading-snug',
            isInactive ? 'text-muted-foreground' : 'text-foreground/90',
          )}
        >
          {event.location}
        </span>
      </div>

      <div className="flex items-center justify-between pt-1 border-t border-border/50 text-[10px]">
        <Badge
          variant="outline"
          className={cn(
            'text-[10px] px-1.5 py-0 font-medium',
            hasCoords && !isInactive
              ? 'text-sky-400 border-sky-500/30 bg-sky-500/10'
              : 'text-muted-foreground/80 border-border',
          )}
        >
          {hasCoords ? '📍 Mapped' : '⏳ Pending'}
        </Badge>
      </div>
    </Card>
  )
}
