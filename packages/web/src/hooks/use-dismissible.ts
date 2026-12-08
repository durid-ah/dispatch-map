import { useCallback, useState } from 'react'

/**
 * Tracks whether a UI element (e.g. a banner) has been dismissed, persisting
 * the dismissal in `localStorage` under `storageKey`. Falls back to in-memory
 * state when storage is unavailable (private mode, blocked storage, etc.).
 */
export function useDismissible(storageKey: string) {
  const [dismissed, setDismissed] = useState<boolean>(() => {
    try {
      return window.localStorage.getItem(storageKey) === '1'
    } catch {
      return false
    }
  })

  const dismiss = useCallback(() => {
    setDismissed(true)
    try {
      window.localStorage.setItem(storageKey, '1')
    } catch {
      // Storage unavailable – dismissal lasts for this session only.
    }
  }, [storageKey])

  return { dismissed, dismiss }
}
