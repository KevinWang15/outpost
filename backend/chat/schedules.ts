import { randomUUID } from 'node:crypto'
import {
  chatLimits,
  scheduleInput,
  sessionKey,
  type Schedule,
  type ScheduleInput,
  type ScheduleWhen,
  type SessionRef,
} from '../../shared/chatApi'
import { cronMatches, parseCron, shortestGap, validTimeZone, zonedParts } from '../../shared/cron'
import type { Owner } from '../deployment'
import { AppError } from '../errors'
import { compileSchema } from '../validate'
import { broadcast, findSession, now, sessionOf, type Account, type HubRuntime } from './context'
import type { DeliveryManager } from './deliveries'
import { schedulePrompt } from './prompts'

const yearMs = 366 * 24 * 60 * 60_000
const validInput = compileSchema(scheduleInput)
const due = (schedule: Schedule, at = Date.now()) => schedule.when.kind === 'once' && Date.parse(schedule.when.at) <= at

/** A valid `when`, with a one-time instant in UTC. */
function checkWhen(when: ScheduleWhen, enabled: boolean): ScheduleWhen {
  if (when.kind === 'repeat') {
    try {
      parseCron(when.cron)
    } catch (error) {
      throw new AppError((error as Error).message, 400)
    }
    if (!validTimeZone(when.timeZone)) throw new AppError('Unknown time zone.', 400)
    return when
  }
  const at = Date.parse(when.at)
  if (Number.isNaN(at)) throw new AppError('Invalid time.', 400)
  if (enabled && at <= Date.now()) throw new AppError('Choose a time in the future.', 400)
  if (at - Date.now() > yearMs) throw new AppError('Choose a time within a year.', 400)
  return { kind: 'once', at: new Date(at).toISOString() }
}

const whenDetails = (when: ScheduleWhen): Record<string, string> =>
  when.kind === 'once' ? { at: when.at } : { cron: when.cron, timeZone: when.timeZone }

export class ScheduleManager {
  /** A tick in progress; the next one waits for the following interval. */
  private ticking = false

  constructor(
    private hub: HubRuntime,
    private deliveries: DeliveryManager,
  ) {}

  async saveSchedule(owner: Owner, input: ScheduleInput) {
    return this.save(await this.hub.account(owner), input, 'user')
  }

  /** A session's agent sets up a schedule that sends to the session itself. */
  async saveForSession(account: Account, ref: SessionRef, input: Omit<ScheduleInput, 'targetId' | 'sessionId'>) {
    const full = { ...input, ...ref }
    if (!validInput(full))
      throw new AppError('The schedule’s name, message, time, cron or time zone is not valid.', 400)
    return this.save(account, full, 'session')
  }

  private async save(account: Account, input: ScheduleInput, by: Schedule['createdBy']) {
    const when = checkWhen(input.when, input.enabled)
    if (by === 'session' && when.kind === 'repeat') {
      const gap = shortestGap(parseCron(when.cron), when.timeZone)
      if (gap < chatLimits.sessionScheduleMinutes)
        throw new AppError(
          `A repeating schedule runs at most every ${chatLimits.sessionScheduleMinutes} minutes; this one runs ${gap === 1 ? 'every minute' : `${gap} minutes apart`}.`,
          400,
        )
    }
    await this.hub.fresh(account)
    if (!findSession(account, input)) throw new AppError('The session was not found.', 404)
    const { schedule, edited } = await account.store.change(['schedules'], () => {
      const list = account.store.schedules.schedules
      const existing = input.id ? list.find(item => item.id === input.id) : undefined
      if (input.id && !existing) throw new AppError('Schedule not found.', 404)
      if (!existing && list.length >= chatLimits.schedules) throw new AppError('Too many schedules.', 409)
      if (
        !existing &&
        by === 'session' &&
        list.filter(item => item.createdBy === 'session' && sessionKey(item) === sessionKey(input)).length >=
          chatLimits.sessionSchedules
      )
        throw new AppError(
          `This session already set up ${chatLimits.sessionSchedules} schedules. Cancel one with cancel_schedule first.`,
          409,
        )
      const schedule: Schedule = {
        ...input,
        when,
        id: existing?.id ?? randomUUID(),
        name: input.name.trim(),
        createdAt: existing?.createdAt ?? now(),
        createdBy: existing?.createdBy ?? by,
        lastRun: existing?.lastRun ?? null,
      }
      const index = list.findIndex(item => item.id === schedule.id)
      if (index >= 0) list[index] = schedule
      else list.push(schedule)
      return { schedule, edited: Boolean(existing) }
    })
    broadcast(account, { type: 'schedule', schedule })
    this.hub.log(account, {
      kind: 'schedule',
      type: edited ? 'edited' : 'created',
      message: `Schedule ${schedule.name} was ${edited ? 'edited' : 'created'}${by === 'session' ? ' by its session' : ''}`,
      ...sessionOf(account, schedule),
      details: {
        schedule: schedule.name,
        ...whenDetails(schedule.when),
        enabled: schedule.enabled,
        createdBy: schedule.createdBy,
      },
    })
    return schedule
  }

  async deleteSchedule(owner: Owner, scheduleId: string) {
    await this.remove(await this.hub.account(owner), scheduleId, 'user')
  }

  /** The schedules that send to a session. */
  forSession(account: Account, ref: SessionRef) {
    return account.store.schedules.schedules.filter(item => sessionKey(item) === sessionKey(ref))
  }

  /** A session's agent cancels a schedule it set up for itself. */
  async cancelForSession(account: Account, ref: SessionRef, wanted: string) {
    const mine = this.forSession(account, ref)
    const named = mine.filter(item => item.name.toLowerCase() === wanted.toLowerCase())
    const found = mine.find(item => item.id === wanted) ?? (named.length === 1 ? named[0] : undefined)
    if (!found)
      throw new Error(
        named.length
          ? `Several schedules are named ${wanted}; use an ID from list_schedules.`
          : `This session has no schedule ${wanted}. list_schedules shows them.`,
      )
    if (found.createdBy !== 'session') throw new Error(`The user set up ${found.name}. Ask them to change it in Chat.`)
    await this.remove(account, found.id, 'session')
    return found
  }

  private async remove(account: Account, scheduleId: string, by: Schedule['createdBy']) {
    const removed = await account.store.change(['schedules'], () => {
      const found = account.store.schedules.schedules.find(item => item.id === scheduleId) ?? null
      account.store.schedules.schedules = account.store.schedules.schedules.filter(item => item.id !== scheduleId)
      delete account.store.schedules.fired[scheduleId]
      return found
    })
    broadcast(account, { type: 'schedule-removed', scheduleId })
    if (removed)
      this.hub.log(account, {
        kind: 'schedule',
        type: 'deleted',
        message: `Schedule ${removed.name} was deleted${by === 'session' ? ' by its session' : ''}`,
        ...sessionOf(account, removed),
        details: { schedule: removed.name },
      })
  }

  async runSchedule(owner: Owner, scheduleId: string) {
    const account = await this.hub.account(owner)
    const schedule = account.store.schedules.schedules.find(item => item.id === scheduleId)
    if (!schedule) throw new AppError('Schedule not found.', 404)
    await this.fire(account, schedule)
  }

  private async fire(account: Account, schedule: Schedule) {
    this.hub.log(account, {
      kind: 'schedule',
      type: 'fired',
      message: `Schedule ${schedule.name} ran`,
      ...sessionOf(account, schedule),
      details: { schedule: schedule.name },
    })
    const delivery = this.deliveries.create(
      schedule,
      { kind: 'schedule', scheduleId: schedule.id },
      schedulePrompt(schedule),
      {
        kind: 'schedule',
        scheduleId: schedule.id,
        name: schedule.name,
      },
    )
    await this.deliveries.add(account, delivery)
    void this.deliveries
      .send(account, delivery)
      .catch(error => this.deliveries.fail(account, delivery, (error as Error).message))
  }

  /** A run finished. A one-time schedule whose time has come is done once it
   * has run; one that failed stays, turned off, to show why. */
  async ran(account: Account, scheduleId: string, ok: boolean, message: string | null) {
    const result = await account.store.change(['schedules'], () => {
      const found = account.store.schedules.schedules.find(item => item.id === scheduleId)
      if (!found) return null
      if (ok && due(found)) {
        account.store.schedules.schedules = account.store.schedules.schedules.filter(item => item !== found)
        return { removed: true, schedule: found }
      }
      found.lastRun = { at: now(), ok, message }
      return { removed: false, schedule: found }
    })
    if (result?.removed) broadcast(account, { type: 'schedule-removed', scheduleId })
    else if (result) broadcast(account, { type: 'schedule', schedule: result.schedule })
  }

  /** Fire each enabled schedule while the server runs: a repeating one once in
   * each matching minute, a one-time one at the first tick at or after its time. */
  async tick() {
    if (this.hub.stopped || this.ticking) return
    this.ticking = true
    try {
      await this.check(new Date())
    } finally {
      this.ticking = false
    }
  }

  private async check(at: Date) {
    for (const [userId, pending] of [...this.hub.accounts.entries()]) {
      const account = await pending.catch(() => null)
      if (!account) continue
      if (!this.hub.dependencies.deployment.account(userId)) {
        this.hub.evictAccount(userId)
        continue
      }
      for (const schedule of [...account.store.schedules.schedules]) {
        if (!schedule.enabled) continue
        if (schedule.when.kind === 'once') {
          if (!due(schedule, at.getTime())) continue
          // Off before it fires, so a restart cannot run it twice.
          const firing = await account.store.change(['schedules'], () => {
            const found = account.store.schedules.schedules.find(item => item.id === schedule.id)
            if (!found?.enabled) return null
            found.enabled = false
            return found
          })
          if (!firing) continue
          broadcast(account, { type: 'schedule', schedule: firing })
          await this.fire(account, firing).catch(error => this.ran(account, firing.id, false, (error as Error).message))
          continue
        }
        const { cron, timeZone } = schedule.when
        let matches: boolean
        try {
          matches = cronMatches(parseCron(cron), at, timeZone)
        } catch {
          continue
        }
        const zoned = zonedParts(at, timeZone)
        const minute = `${zoned.year}-${zoned.month}-${zoned.day} ${zoned.hour}:${zoned.minute}`
        if (!matches || account.store.schedules.fired[schedule.id] === minute) continue
        await account.store.change(['schedules'], () => {
          account.store.schedules.fired[schedule.id] = minute
        })
        await this.fire(account, schedule).catch(error =>
          this.ran(account, schedule.id, false, (error as Error).message),
        )
      }
    }
  }
}
