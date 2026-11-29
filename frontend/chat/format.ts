import type { ActivityState } from '../../shared/activity'
import type { ChatSession, Schedule } from '../../shared/chatApi'
import { describeCron } from '../../shared/cron'

export function clock(value: string) {
  return new Date(value).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })
}

export function day(value: string) {
  const date = new Date(value)
  const today = new Date()
  const yesterday = new Date(today.getTime() - 86_400_000)
  if (date.toDateString() === today.toDateString()) return 'Today'
  if (date.toDateString() === yesterday.toDateString()) return 'Yesterday'
  return date.toLocaleDateString([], { weekday: 'long', month: 'long', day: 'numeric' })
}

export function elapsed(from: string | null, to: string | null = null) {
  if (!from) return ''
  const seconds = Math.max(
    0,
    Math.round(((to ? new Date(to).getTime() : Date.now()) - new Date(from).getTime()) / 1000),
  )
  if (seconds < 60) return `${seconds}s`
  const minutes = Math.floor(seconds / 60)
  if (minutes < 60) return `${minutes}m ${String(seconds % 60).padStart(2, '0')}s`
  return `${Math.floor(minutes / 60)}h ${String(minutes % 60).padStart(2, '0')}m`
}

type Presence = ActivityState | 'stopped'

/** One status for dots and labels: what the session is doing, or where it runs. */
export function presence(session: ChatSession): Presence {
  if (session.driver === null) return session.activity.state === 'error' ? 'error' : 'stopped'
  return session.activity.state
}

export const presenceLabel: Record<Presence, string> = {
  working: 'Working',
  waiting: 'Waiting for you',
  idle: 'Idle',
  finished: 'Replied',
  error: 'Error',
  unknown: 'Unknown',
  stopped: 'Not running',
}

export const needsYou = (session: ChatSession) => ['waiting', 'finished', 'error'].includes(presence(session))

export const dateTime = (value: string | Date) =>
  new Date(value).toLocaleString([], {
    weekday: 'short',
    month: 'short',
    day: 'numeric',
    hour: 'numeric',
    minute: '2-digit',
  })

/** When a schedule runs, as its row in the sidebar shows it. */
export function describeSchedule(schedule: Schedule) {
  const { when } = schedule
  if (when.kind === 'repeat') return schedule.enabled ? describeCron(when.cron) : 'Paused'
  if (schedule.enabled) return `Once, ${dateTime(when.at)}`
  // A one-time schedule turns off as it fires and is removed once it has run.
  if (schedule.lastRun && !schedule.lastRun.ok) return 'Did not finish'
  return new Date(when.at).getTime() <= Date.now() ? 'Running' : 'Paused'
}
