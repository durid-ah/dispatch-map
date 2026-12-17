import { useCallback, useState } from 'react'

/**
 * Tracks whether a UI element (e.g. a banner) has been dismissed, persisting
 * the dismissal in `sessionStorage` under `storageKey`. Falls back to in-memory
 * state when storage is unavailable (private mode, blocked storage, etc.).
 */
export function useDismissible(storageKey: string) {
  const [dismissed, setDismissed] = useState<boolean>(() => {
    try {
      return window.sessionStorage.getItem(storageKey) === '1'
    } catch {
      return false
    }
  })

  const dismiss = useCallback(() => {
    setDismissed(true)
    try {
      window.sessionStorage.setItem(storageKey, '1')
    } catch {
      // Storage unavailable – dismissal falls back to in-memory state for the current page load only.
    }
  }, [storageKey])

  return { dismissed, dismiss }
}
