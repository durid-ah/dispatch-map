import { TriangleAlert, X } from 'lucide-react'
import { Button } from '@/components/ui/button.tsx'
import { useDismissible } from '@/hooks/use-dismissible.ts'

const STORAGE_KEY = 'dispatch-map:location-estimate-banner-dismissed'

/**
 * Dismissable notice explaining that map locations are estimated because
 * addresses in the dispatch feed are masked.
 */
export function LocationEstimateBanner() {
  const { dismissed, dismiss } = useDismissible(STORAGE_KEY)
  if (dismissed) return null

  return (
    <div
      role="status"
      className="flex items-start gap-2.5 px-4 py-2 border-b border-amber-500/30 bg-amber-500/10 text-amber-200"
    >
      <TriangleAlert className="h-4 w-4 mt-0.5 shrink-0 text-amber-400" aria-hidden="true" />
      <p className="flex-1 min-w-0 text-xs leading-relaxed break-words">
        <span className="font-semibold text-amber-300">Locations are approximate.</span>{' '}
        Addresses in dispatch data are masked for privacy, so map pins are estimated and may not
        reflect the exact incident location.
      </p>
      <Button
        type="button"
        variant="ghost"
        size="icon"
        onClick={dismiss}
        aria-label="Dismiss location accuracy notice"
        title="Dismiss"
        className="h-6 w-6 shrink-0 text-amber-300 hover:bg-amber-500/20 hover:text-amber-100"
      >
        <X className="h-3.5 w-3.5" />
      </Button>
    </div>
  )
}
