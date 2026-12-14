import { useCallback, useEffect, useRef, useState } from 'react'
import { coreSoftware, type Installation, type SoftwareId, type SoftwareReport } from '../../shared/model'
import { ApiError } from '../api'
import { useWorkspace } from './useWorkspace'
import { useShowError } from '../ui/error-context'
import { getCachedSoftware, setCachedSoftware } from './cache'

interface InstallationsResponse {
  installation: Installation | null
  installations?: Installation[]
}

function normalizeInstallations(data: InstallationsResponse): Installation[] {
  if (Array.isArray(data.installations)) return data.installations
  return data.installation ? [data.installation] : []
}

export function useSoftware(targetId: string, enabled = true) {
  const { api, accountKey } = useWorkspace()
  const cached = enabled ? getCachedSoftware(accountKey, targetId) : null
  const [report, setReport] = useState<SoftwareReport | null>(cached)
  const [jobs, setJobs] = useState<Installation[]>([])
  const [checking, setChecking] = useState(!cached)
  const [error, setError] = useState<Error>()
  const showError = useShowError()
  const pending = useRef<AbortController | null>(null)
  // Only acknowledge finished jobs once their software report has been fetched.
  const inspectedJobs = useRef<string | null>(null)
  const base = '/targets/' + targetId
  const refresh = useCallback(
    async (forceSoftware = false) => {
      if (!enabled) return
      pending.current?.abort()
      const controller = new AbortController()
      pending.current = controller
      if (!getCachedSoftware(accountKey, targetId)) setChecking(true)
      setError(undefined)
      let nextJobs: Installation[] | undefined
      try {
        const data = await api<InstallationsResponse>(base + '/installations', 'GET', undefined, controller.signal)
        if (controller.signal.aborted) return
        nextJobs = normalizeInstallations(data)
        const running = nextJobs.filter(item => item.status === 'running')
        const finished = JSON.stringify(nextJobs.filter(item => item.status !== 'running').map(item => item.id))
        const coreRunning = running.some(item => item.software.some(id => coreSoftware.includes(id)))
        if (coreRunning && !forceSoftware) return
        if (!forceSoftware && running.length > 0 && finished === inspectedJobs.current) return
        const result = await api<SoftwareReport>(base + '/software', 'GET', undefined, controller.signal)
        if (!controller.signal.aborted) {
          setCachedSoftware(accountKey, targetId, result)
          inspectedJobs.current = finished
          setReport(result)
        }
      } catch (problem) {
        if (!controller.signal.aborted) setError(problem as Error)
      } finally {
        if (pending.current === controller) pending.current = null
        if (!controller.signal.aborted) {
          if (nextJobs) setJobs(nextJobs)
          setChecking(false)
        }
      }
    },
    [api, accountKey, base, enabled, targetId],
  )
  useEffect(() => {
    inspectedJobs.current = null
    const timer = setTimeout(() => void refresh(), 0)
    return () => {
      clearTimeout(timer)
      pending.current?.abort()
    }
  }, [accountKey, refresh, targetId])
  const anyRunning = jobs.some(item => item.status === 'running')
  // A disconnect during the first read can leave New session disabled even
  // after the server comes back. Poll only the status reads, never setup.
  const unavailable = error instanceof ApiError && error.status === 503
  useEffect(() => {
    if (!enabled || (!anyRunning && !unavailable)) return
    const timer = setInterval(
      () => {
        if (!pending.current && (anyRunning || !document.hidden)) void refresh()
      },
      anyRunning ? 2000 : 5000,
    )
    return () => clearInterval(timer)
  }, [enabled, anyRunning, unavailable, refresh])
  async function setup(software?: readonly SoftwareId[]) {
    try {
      const started = await api<Installation>(base + '/installations', 'POST', software?.length ? { software } : {})
      setJobs(current => [started, ...current.filter(item => item.id !== started.id)])
      void refresh(started.status !== 'running')
    } catch (problem) {
      showError('Could not start the setup', problem)
    }
  }
  async function dismiss(installationId?: string) {
    setJobs(current =>
      installationId
        ? current.filter(item => item.id !== installationId)
        : current.filter(item => item.status !== 'failed'),
    )
    try {
      await api(installationId ? `${base}/installations/${installationId}` : `${base}/installations`, 'DELETE')
    } catch (problem) {
      showError('Could not dismiss the setup error', problem)
      void refresh()
    }
  }
  return { report, checking, error: error?.message ?? '', refresh, setup, dismiss, jobs }
}
