import { useCallback, useEffect, useState } from 'react'
import type { SessionTemplate, SessionTemplateInput } from '../../shared/sessionTemplate'
import { useWorkspace } from './useWorkspace'

// Lightweight cross-component refresh bus so TemplatesPanel, SessionDialog, and ManageTemplatesDialog
// stay in sync immediately after any create/update/delete.
const listeners = new Set<() => void>()

export function notifyTemplatesChanged() {
  for (const listener of listeners) listener()
}

export function useTemplates(enabled = true) {
  const { api, accountKey } = useWorkspace()
  const [templates, setTemplates] = useState<SessionTemplate[] | null>(null)
  const [error, setError] = useState('')
  const [revision, setRevision] = useState(0)

  const refresh = useCallback(() => setRevision(value => value + 1), [])

  useEffect(() => {
    listeners.add(refresh)
    return () => {
      listeners.delete(refresh)
    }
  }, [refresh])

  useEffect(() => {
    if (!enabled) return
    const controller = new AbortController()
    api<SessionTemplate[]>('/templates', 'GET', undefined, controller.signal).then(
      list => {
        setTemplates(list)
        setError('')
      },
      problem => {
        if (!controller.signal.aborted) setError((problem as Error).message)
      },
    )
    return () => controller.abort()
  }, [api, accountKey, enabled, revision])

  const create = useCallback(
    async (input: SessionTemplateInput) => {
      const saved = await api<SessionTemplate>('/templates', 'POST', input)
      notifyTemplatesChanged()
      return saved
    },
    [api],
  )

  const update = useCallback(
    async (id: string, input: SessionTemplateInput) => {
      const saved = await api<SessionTemplate>(`/templates/${id}`, 'PATCH', input)
      notifyTemplatesChanged()
      return saved
    },
    [api],
  )

  const remove = useCallback(
    async (id: string) => {
      await api<void>(`/templates/${id}`, 'DELETE')
      notifyTemplatesChanged()
    },
    [api],
  )

  return { templates, error, refresh, create, update, remove }
}
