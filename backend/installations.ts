import { randomUUID } from 'node:crypto'
import { PassThrough } from 'node:stream'
import {
  coreSoftware,
  softwareLabel,
  visibleSoftware,
  type Installation,
  type InstallationEvent,
  type SoftwareId,
} from '../shared/model'
import type { Owner } from './deployment'
import type { LogInput } from './logs/activity'
import { AppError } from './errors'
import type { TargetContext } from './sessions'
import type { SoftwareService } from './software'

const logLimit = 256 * 1024
const finishedHistoryLimit = 16
interface Job {
  installation: Installation
  output: string
  omitted: boolean
  subscribers: Set<PassThrough>
  controller: AbortController
  completion: Promise<void>
}
const key = (owner: Owner, targetId: string) => JSON.stringify([owner.userId, targetId])
const sameSoftware = (a: readonly SoftwareId[], b: readonly SoftwareId[]) =>
  a.length === b.length && a.every(id => b.includes(id))
const overlapsSoftware = (a: readonly SoftwareId[], b: readonly SoftwareId[]) => a.some(id => b.includes(id))
const includesCore = (ids: readonly SoftwareId[]) => ids.some(id => coreSoftware.includes(id))
const describeSoftware = (ids: readonly SoftwareId[]) => visibleSoftware(ids).map(softwareLabel).join(', ')

/** Jobs belong to the server process, not to an HTTP stream or dialog. Disjoint
 * tool setups may run concurrently on a target, while core machine setup is
 * exclusive. Bounded logs are kept for active and recent jobs per target;
 * software status is never cached. Starting a job and removing its target share
 * one critical section. */
export class Installations {
  private jobs = new Map<string, Job[]>()
  private queues = new Map<string, Promise<void>>()
  private closed = false
  constructor(
    private software: SoftwareService,
    private log: (owner: Owner, input: LogInput) => void = () => {},
  ) {}
  latest(owner: Owner, targetId: string) {
    return this.jobs.get(key(owner, targetId))?.[0]?.installation ?? null
  }
  list(owner: Owner, targetId: string) {
    return (this.jobs.get(key(owner, targetId)) ?? []).map(job => job.installation)
  }
  hasRunning(owner: Owner, targetId: string) {
    return (this.jobs.get(key(owner, targetId)) ?? []).some(job => job.installation.status === 'running')
  }
  async waitForCore(owner: Owner, targetId: string, signal: AbortSignal) {
    signal.throwIfAborted()
    const job = this.jobs
      .get(key(owner, targetId))
      ?.find(job => job.installation.status === 'running' && includesCore(job.installation.software))
    if (!job) return
    await new Promise<void>((resolve, reject) => {
      const abort = () => reject(signal.reason)
      signal.addEventListener('abort', abort, { once: true })
      void job.completion.then(resolve, reject).finally(() => signal.removeEventListener('abort', abort))
    })
  }
  /** Dismiss a finished installation, or all failed installations for a target when no ID is given. */
  dismiss(owner: Owner, targetId: string, installationId?: string) {
    const id = key(owner, targetId)
    return this.serialize(id, async () => {
      const existing = this.jobs.get(id)
      if (!existing?.length) return
      let next: Job[]
      if (installationId) {
        const match = existing.find(job => job.installation.id === installationId)
        if (!match) return
        if (match.installation.status === 'running')
          throw new AppError('Cannot dismiss a setup while it is still running.', 409)
        next = existing.filter(job => job.installation.id !== installationId)
      } else {
        next = existing.filter(job => job.installation.status !== 'failed')
      }
      if (next.length) this.jobs.set(id, next)
      else this.jobs.delete(id)
    })
  }
  private serialize<T>(id: string, operation: () => Promise<T>): Promise<T> {
    const result = (this.queues.get(id) ?? Promise.resolve()).then(operation)
    const finished = result.then(
      () => {},
      () => {},
    )
    this.queues.set(id, finished)
    void finished.then(() => {
      if (this.queues.get(id) === finished) this.queues.delete(id)
    })
    return result
  }
  /** Cancel all in-flight setups for the target before releasing its workspace entry. */
  removeTarget(owner: Owner, targetId: string, remove: () => Promise<void>) {
    const id = key(owner, targetId)
    return this.serialize(id, async () => {
      const targetJobs = this.jobs.get(id) ?? []
      const running = targetJobs.filter(job => job.installation.status === 'running')
      for (const job of running) job.controller.abort()
      await Promise.all(running.map(job => job.completion))
      await remove()
      this.jobs.delete(id)
    })
  }
  start(context: TargetContext, requested?: readonly SoftwareId[]) {
    const id = key(context.owner, context.target.id)
    const software: SoftwareId[] = requested?.length ? [...new Set(requested)] : [...coreSoftware]
    const specific = Boolean(requested?.length)
    const isCore = includesCore(software)
    const subject = specific ? describeSoftware(software) : null
    return this.serialize(id, async () => {
      if (this.closed) throw new AppError('Outpost is shutting down. No new installations can start.', 503)
      const target = await context.workspace.get(context.target.id)
      const existing = this.jobs.get(id) ?? []
      const running = existing.filter(job => job.installation.status === 'running').map(job => job.installation)
      for (const active of running) {
        if (sameSoftware(active.software, software)) return active
      }
      if (running.some(active => includesCore(active.software)))
        throw new AppError(
          'Machine software setup is already running on this machine. Wait for it to finish first.',
          409,
        )
      if (isCore && running.length > 0)
        throw new AppError('Another setup is already running on this machine. Wait for it to finish first.', 409)
      if (running.some(active => overlapsSoftware(active.software, software)))
        throw new AppError('A setup for this software is already running on this machine.', 409)
      const installation: Installation = {
        id: randomUUID(),
        software,
        status: 'running',
        startedAt: new Date().toISOString(),
        finishedAt: null,
        exitCode: null,
        error: null,
      }
      const job: Job = {
        installation,
        output: '',
        omitted: false,
        subscribers: new Set(),
        controller: new AbortController(),
        completion: Promise.resolve(),
      }
      // Keep all running jobs plus recent finished jobs, replacing any prior finished run for the same software set.
      const keptRunning = existing.filter(item => item.installation.status === 'running')
      const keptFinished = existing
        .filter(item => item.installation.status !== 'running' && !sameSoftware(item.installation.software, software))
        .slice(0, finishedHistoryLimit)
      this.jobs.set(id, [job, ...keptRunning, ...keptFinished])
      const machine = { id: context.target.id, name: context.target.name }
      this.log(context.owner, {
        kind: 'machine',
        type: 'installing',
        message: subject ? `Setting up ${subject} on ${machine.name}` : `Setting up ${machine.name}`,
        machine,
      })
      const emit = (event: InstallationEvent) => {
        // A slow viewer must not accumulate unbounded output or block an installer.
        for (const stream of job.subscribers) if (!stream.write(`${JSON.stringify(event)}\n`)) stream.destroy()
      }
      const output = (text: string) => {
        job.omitted ||= job.output.length + text.length > logLimit
        job.output = (job.output + text).slice(-logLimit)
        emit({ type: 'output', text })
      }
      job.completion = Promise.resolve().then(async () => {
        try {
          await this.software.setup({ ...context, target }, output, job.controller.signal, requested)
          installation.status = 'succeeded'
          installation.exitCode = 0
        } catch (error) {
          installation.exitCode = 1
          installation.status = 'failed'
          installation.error = (error as Error).message
        } finally {
          installation.finishedAt = new Date().toISOString()
          this.log(context.owner, {
            level: installation.status === 'succeeded' ? 'info' : 'error',
            kind: 'machine',
            type: installation.status === 'succeeded' ? 'installed' : 'install-failed',
            message:
              installation.status === 'succeeded'
                ? subject
                  ? `${subject} ready on ${machine.name}`
                  : `${machine.name} is ready`
                : subject
                  ? `Could not set up ${subject} on ${machine.name}: ${installation.error}`
                  : `Could not set up ${machine.name}: ${installation.error}`,
            machine,
            details: { exitCode: installation.exitCode, error: installation.error, software: software.join(',') },
          })
          emit({ type: 'complete', installation })
          for (const stream of job.subscribers) stream.end()
          job.subscribers.clear()
        }
      })
      return installation
    })
  }
  events(owner: Owner, targetId: string, installationId: string) {
    const job = (this.jobs.get(key(owner, targetId)) ?? []).find(item => item.installation.id === installationId)
    if (!job) throw new AppError('Installation log is no longer available', 404)
    const stream = new PassThrough({ highWaterMark: 1024 * 1024 })
    const send = (event: InstallationEvent) => stream.write(`${JSON.stringify(event)}\n`)
    if (job.output) send({ type: 'output', text: `${job.omitted ? '[Earlier output omitted]\n' : ''}${job.output}` })
    send({ type: job.installation.status === 'running' ? 'status' : 'complete', installation: job.installation })
    if (job.installation.status === 'running') {
      job.subscribers.add(stream)
      stream.once('close', () => job.subscribers.delete(stream))
    } else stream.end()
    return stream
  }
  async close() {
    this.closed = true
    const all = [...this.jobs.values()].flat()
    for (const job of all) job.controller.abort()
    await Promise.all(all.map(job => job.completion))
    this.jobs.clear()
  }
}
