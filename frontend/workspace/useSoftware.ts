import { useCallback, useEffect, useRef, useState } from 'react'
import { coreSoftware, type Installation, type SoftwareId, type SoftwareReport } from '../../shared/model'
import { api } from '../api'
import { useAuth } from '../auth/useAuth'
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
  const { user } = useAuth()
  const accountKey = user?.id ?? 'local'
  const cached = enabled ? getCachedSoftware(accountKey, targetId) : null
  const [report, setReport] = useState<SoftwareReport | null>(cached)
  const [jobs, setJobs] = useState<Installation[]>([])
  const [checking, setChecking] = useState(!cached)
  /** Why the software report could not be loaded. */
  const [error, setError] = useState('')
  const showError = useShowError()
  const pending = useRef<AbortController | null>(null)
  const runningIds = useRef<Set<string>>(new Set())
  const hasReport = useRef(Boolean(cached))
  const base = '/targets/' + targetId
  const refresh = useCallback(
    async (forceSoftware = false) => {
      if (!enabled) return
      pending.current?.abort()
      const controller = new AbortController()
      pending.current = controller
      if (!getCachedSoftware(accountKey, targetId)) setChecking(true)
      setError('')
      try {
        const data = await api<InstallationsResponse>(base + '/installations', 'GET', undefined, controller.signal)
        if (controller.signal.aborted) return
        const nextJobs = normalizeInstallations(data)
        setJobs(nextJobs)
        const nextRunning = new Set(nextJobs.filter(item => item.status === 'running').map(item => item.id))
        let completedSinceLast = false
        for (const id of runningIds.current) {
          if (!nextRunning.has(id)) completedSinceLast = true
        }
        runningIds.current = nextRunning
        const coreRunning = nextJobs.some(
          item => item.status === 'running' && item.software.some(id => coreSoftware.includes(id)),
        )
        if (coreRunning && !forceSoftware) return
        if (nextRunning.size > 0 && !completedSinceLast && !forceSoftware && hasReport.current) return
        const result = await api<SoftwareReport>(base + '/software', 'GET', undefined, controller.signal)
        if (!controller.signal.aborted) {
          setCachedSoftware(accountKey, targetId, result)
          hasReport.current = true
          setReport(result)
        }
      } catch (problem) {
        if (!controller.signal.aborted) setError((problem as Error).message)
      } finally {
        if (!controller.signal.aborted) setChecking(false)
      }
    },
    [accountKey, base, enabled, targetId],
  )
  useEffect(() => {
    hasReport.current = Boolean(getCachedSoftware(accountKey, targetId))
    runningIds.current = new Set()
    const timer = setTimeout(() => void refresh(), 0)
    return () => {
      clearTimeout(timer)
      pending.current?.abort()
    }
  }, [accountKey, refresh, targetId])
  const anyRunning = jobs.some(item => item.status === 'running')
  useEffect(() => {
    if (!anyRunning) return
    const timer = setInterval(() => void refresh(), 2000)
    return () => clearInterval(timer)
  }, [anyRunning, refresh])
  async function setup(software?: readonly SoftwareId[]) {
    try {
      const started = await api<Installation>(base + '/installations', 'POST', software?.length ? { software } : {})
      setJobs(current => [started, ...current.filter(item => item.id !== started.id)])
      if (started.status === 'running') runningIds.current.add(started.id)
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
  return { report, checking, error, refresh, setup, dismiss, jobs, job: jobs[0] ?? null }
}
