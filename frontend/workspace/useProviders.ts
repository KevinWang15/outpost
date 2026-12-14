import { useCallback, useEffect, useState } from 'react'
import type { ProviderView } from '../../shared/providers'
import { useWorkspace } from './useWorkspace'

/** A machine's 3rd-party providers, as its session forms and Providers panel show them. */
export function useProviders(targetId: string | null | undefined, enabled = true) {
  const { api } = useWorkspace()
  const [providers, setProviders] = useState<ProviderView[] | null>(null)
  const [error, setError] = useState('')
  const [revision, setRevision] = useState(0)
  useEffect(() => {
    if (!targetId || !enabled) return
    const controller = new AbortController()
    api<ProviderView[]>(`/targets/${targetId}/providers`, 'GET', undefined, controller.signal).then(
      list => {
        setProviders(list)
        setError('')
      },
      problem => {
        if (!controller.signal.aborted) setError((problem as Error).message)
      },
    )
    return () => controller.abort()
  }, [api, targetId, enabled, revision])
  const refresh = useCallback(() => setRevision(value => value + 1), [])
  return { providers, error, refresh }
}
