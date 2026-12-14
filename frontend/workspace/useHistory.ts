import { createContext, useCallback, useContext, useEffect, useRef, useState } from 'react'
import { historyIsBusy, type EmbeddingConfigInput, type HistoryStatus } from '../../shared/history'
import { uploadBinary } from '../api'
import { useWorkspace } from './useWorkspace'
import { useShowError } from '../ui/error-context'
import { useToast } from '../ui/toast-context'

export type HistoryController = ReturnType<typeof useHistory>

export const HistoryContext = createContext<HistoryController | null>(null)

export function useWorkspaceHistory(): HistoryController {
  const ctx = useContext(HistoryContext)
  if (!ctx) throw new Error('useWorkspaceHistory must be used within HistoryProvider')
  return ctx
}

export function useHistory() {
  const { api, can } = useWorkspace()
  const [status, setStatus] = useState<HistoryStatus | null>(null)
  const [loading, setLoading] = useState(true)
  const [refreshing, setRefreshing] = useState(false)
  const [saving, setSaving] = useState(false)
  const [uploadingFile, setUploadingFile] = useState<string | null>(null)
  const [error, setError] = useState('')
  const showError = useShowError()
  const toast = useToast()
  const pending = useRef<AbortController | null>(null)
  const followUp = useRef<number | null>(null)

  const load = useCallback(async () => {
    pending.current?.abort()
    const controller = new AbortController()
    pending.current = controller
    try {
      const next = await api<HistoryStatus>('/history/status', 'GET', undefined, controller.signal)
      if (!controller.signal.aborted) {
        setStatus(next)
        setError('')
      }
    } catch (problem) {
      if (!controller.signal.aborted) setError((problem as Error).message)
    } finally {
      if (pending.current === controller) pending.current = null
      if (!controller.signal.aborted) setLoading(false)
    }
  }, [api])

  const scheduleFollowUp = useCallback(() => {
    if (followUp.current !== null) window.clearTimeout(followUp.current)
    followUp.current = window.setTimeout(() => {
      followUp.current = null
      void load()
    }, 600)
  }, [load])

  useEffect(() => {
    const timer = window.setTimeout(() => void load(), 0)
    return () => {
      window.clearTimeout(timer)
      if (followUp.current !== null) {
        window.clearTimeout(followUp.current)
        followUp.current = null
      }
      pending.current?.abort()
    }
  }, [load])

  const downloading = status?.embedding?.state === 'downloading'
  const busy = historyIsBusy(status)

  useEffect(() => {
    if (!busy) return
    const intervalMs = downloading ? 2000 : 5000
    const timer = window.setInterval(() => {
      if (!document.hidden && !pending.current) void load()
    }, intervalMs)
    const onVisible = () => {
      if (!document.hidden && !pending.current) void load()
    }
    document.addEventListener('visibilitychange', onVisible)
    return () => {
      window.clearInterval(timer)
      document.removeEventListener('visibilitychange', onVisible)
    }
  }, [busy, downloading, load])

  const refresh = useCallback(async () => {
    setRefreshing(true)
    try {
      if (!can.manageIndex) return await load()
      const next = await api<HistoryStatus>('/history/refresh', 'POST')
      setStatus(next)
      setError('')
      scheduleFollowUp()
    } catch (problem) {
      showError('Could not refresh history index', problem)
    } finally {
      setRefreshing(false)
    }
  }, [api, can.manageIndex, load, scheduleFollowUp, showError])

  const retry = useCallback(async () => {
    if (!can.manageIndex) return
    setSaving(true)
    try {
      const next = await api<HistoryStatus>('/history/retry', 'POST')
      setStatus(next)
      setError('')
      toast('Retrying embedding model download')
      scheduleFollowUp()
    } catch (problem) {
      showError('Could not retry embedding model download', problem)
    } finally {
      setSaving(false)
    }
  }, [api, can.manageIndex, scheduleFollowUp, showError, toast])

  const saveConfig = useCallback(
    async (input: EmbeddingConfigInput) => {
      if (!can.manageIndex) return false
      setSaving(true)
      try {
        const next = await api<HistoryStatus>('/history/config', 'PUT', input)
        setStatus(next)
        setError('')
        toast('Updated history model download settings')
        scheduleFollowUp()
        return true
      } catch (problem) {
        showError('Could not update history model settings', problem)
        return false
      } finally {
        setSaving(false)
      }
    },
    [api, can.manageIndex, scheduleFollowUp, showError, toast],
  )

  const uploadModelFile = useCallback(
    async (rel: string, file: File) => {
      if (!can.manageIndex) return false
      setUploadingFile(rel)
      try {
        const next = await uploadBinary<HistoryStatus>(`/history/model-file?file=${encodeURIComponent(rel)}`, file)
        setStatus(next)
        setError('')
        toast(`Verified and installed ${rel}`)
        return true
      } catch (problem) {
        showError(`Could not install ${rel}`, problem)
        return false
      } finally {
        setUploadingFile(null)
      }
    },
    [can.manageIndex, showError, toast],
  )

  return {
    canManageIndex: can.manageIndex,
    status,
    loading,
    error,
    refreshing,
    saving,
    uploadingFile,
    refresh,
    retry,
    saveConfig,
    uploadModelFile,
  }
}
