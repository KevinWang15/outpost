import { useCallback, useEffect, useState } from 'react'
import type { ProxyView } from '../../shared/proxies'
import { useWorkspace } from './useWorkspace'

/** A machine's proxies, as its session forms and Proxies panel show them. */
export function useProxies(targetId: string | null | undefined, enabled = true) {
  const { api } = useWorkspace()
  const [proxies, setProxies] = useState<ProxyView[] | null>(null)
  const [error, setError] = useState('')
  const [revision, setRevision] = useState(0)
  useEffect(() => {
    if (!targetId || !enabled) return
    const controller = new AbortController()
    api<ProxyView[]>(`/targets/${targetId}/proxies`, 'GET', undefined, controller.signal).then(
      list => {
        setProxies(list)
        setError('')
      },
      problem => {
        if (!controller.signal.aborted) setError((problem as Error).message)
      },
    )
    return () => controller.abort()
  }, [api, targetId, enabled, revision])
  const refresh = useCallback(() => setRevision(value => value + 1), [])
  return { proxies, error, refresh }
}
