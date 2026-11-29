import { randomUUID } from 'node:crypto'
import {
  chatLimits,
  isoInstant,
  sessionKey,
  type ChannelMessage,
  type ChatSession,
  type Delivery,
  type DeliverySource,
  type Schedule,
  type ScheduleWhen,
  type SessionRef,
} from '../../shared/chatApi'
import { mentions } from '../../shared/chatMentions'
import { transcript } from '../../shared/chatTranscript'
import { nextScheduleRun } from '../../shared/cron'
import { harnesses, isHarnessId } from '../../shared/harnesses'
import { sessionInput } from '../../shared/schemas'
import { compileSchema, schemaErrorsText } from '../validate'
import type { ChannelManager } from './channels'
import { broadcast, findSession, linkKey, notStopped, now, type Account, type HubRuntime } from './context'
import type { DeliveryManager } from './deliveries'
import { digest } from './digest'
import type { ChatLink } from './links'
import { replyPrompt, sessionPrompt, summary } from './prompts'
import type { ScheduleManager } from './schedules'

const validSession = compileSchema(sessionInput)
/** How long `read_session` waits for a session's machine. */
const readMs = 20_000

/** What `schedule_task` asks for, as a schedule's `when`. */
function scheduleWhen(input: Record<string, unknown>): ScheduleWhen {
  const given = (['delay_minutes', 'at', 'cron'] as const).filter(key => input[key] !== undefined)
  if (given.length !== 1) throw new Error('Give exactly one of delay_minutes, at or cron.')
  if (input.time_zone !== undefined && given[0] !== 'cron') throw new Error('time_zone applies only to cron.')
  if (given[0] === 'delay_minutes') {
    const delay = input.delay_minutes
    if (typeof delay !== 'number' || !Number.isInteger(delay) || delay < 1)
      throw new Error('delay_minutes is a whole number of minutes, at least 1.')
    if (delay > 366 * 24 * 60) throw new Error('Choose a time within a year.')
    return { kind: 'once', at: new Date(Date.now() + delay * 60_000).toISOString() }
  }
  if (given[0] === 'at') {
    if (typeof input.at !== 'string' || !isoInstant.test(input.at) || Number.isNaN(Date.parse(input.at)))
      throw new Error('at is an ISO 8601 date and time with its offset, e.g. 2026-12-01T09:00:00+01:00.')
    return { kind: 'once', at: input.at }
  }
  const timeZone = input.time_zone ?? 'UTC'
  if (typeof input.cron !== 'string' || typeof timeZone !== 'string')
    throw new Error('cron is a five-field cron expression and time_zone an IANA time zone.')
  return { kind: 'repeat', cron: input.cron.trim(), timeZone }
}

/** A schedule as `list_schedules` shows it to the session's agent. */
const scheduleView = (schedule: Schedule) => ({
  id: schedule.id,
  name: schedule.name,
  message: summary(schedule.prompt),
  when:
    schedule.when.kind === 'once'
      ? `once, at ${schedule.when.at}`
      : `${schedule.when.cron} in ${schedule.when.timeZone}`,
  next: schedule.enabled ? (nextScheduleRun(schedule.when)?.toISOString() ?? null) : null,
  enabled: schedule.enabled,
  setUpBy: schedule.createdBy === 'session' ? 'this session' : 'the user',
  lastRun: schedule.lastRun,
})

export class AgentTools {
  /** Agents' calls that send messages or posts, per session: at most this many a minute. */
  private sends = new Map<string, number[]>()
  /** Sessions each session's agent started, in the last hour. */
  private starts = new Map<string, number[]>()

  constructor(
    private hub: HubRuntime,
    private deliveries: DeliveryManager,
    private channels: ChannelManager,
    private schedules: ScheduleManager,
  ) {}

  /** This session's calls in the last `windowMs`, forgetting older ones. */
  private recent(counts: Map<string, number[]>, ref: SessionRef, windowMs: number) {
    const cutoff = Date.now() - windowMs
    for (const [key, times] of counts) {
      const kept = times.filter(at => at > cutoff)
      if (kept.length) counts.set(key, kept)
      else counts.delete(key)
    }
    return counts.get(sessionKey(ref)) ?? []
  }

  private allowSend(ref: SessionRef) {
    const recent = this.recent(this.sends, ref, 60_000)
    if (recent.length >= chatLimits.sendsPerMinute) return false
    this.sends.set(sessionKey(ref), [...recent, Date.now()])
    return true
  }

  /** The thread a message from this session belongs to, and its hop: the
   * conversation between sessions its running turn is part of, or a new one. */
  private async thread(account: Account, ref: SessionRef) {
    const origin = this.runningOrigin(account, ref)
    const thread = origin && (origin.kind === 'session' || origin.kind === 'reply') ? origin.threadId : randomUUID()
    const hop = await account.store.change(['threads'], () => {
      const next = (account.store.threads.threads[thread]?.hops ?? 0) + 1
      if (next > chatLimits.threadHops)
        throw new Error('This conversation between sessions reached its limit. Report back to the user instead.')
      account.store.threads.threads[thread] = { hops: next, at: account.store.threads.threads[thread]?.at ?? now() }
      return next
    })
    return { thread, hop }
  }

  /** Send a message from this session to another; its reply comes back as a new turn. */
  private async send(
    account: Account,
    ref: SessionRef,
    recipient: SessionRef,
    { thread, hop }: { thread: string; hop: number },
    text: string,
  ) {
    const sender = findSession(account, ref)
    const from = {
      targetId: ref.targetId,
      sessionId: ref.sessionId,
      name: sender?.name ?? 'session',
      handle: sender?.handle ?? 'session',
    }
    const delivery = this.deliveries.create(
      recipient,
      { kind: 'session', threadId: thread, hop, from, reply: false },
      sessionPrompt(from.handle, text),
      {
        kind: 'session',
        from: { targetId: from.targetId, sessionId: from.sessionId, name: from.name },
        threadId: thread,
        summary: summary(text),
      },
    )
    await this.deliveries.add(account, delivery)
    void this.deliveries
      .send(account, delivery)
      .catch(error => this.deliveries.fail(account, delivery, (error as Error).message))
  }

  /** The session's chat link once it shows the conversation, without starting a
   * stopped coding tool; null when it is stopped. */
  private async view(account: Account, session: ChatSession): Promise<ChatLink | null> {
    const link = await this.hub.link(account.owner, { targetId: session.targetId, sessionId: session.id })
    if (link.state === 'live') return link
    return new Promise((resolve, reject) => {
      let done = false
      const finish = (result: ChatLink | null | Error) => {
        if (done) return
        done = true
        clearTimeout(timer)
        unsubscribe()
        if (result instanceof Error) reject(result)
        else resolve(result)
      }
      const unsubscribe = link.subscribe(event => {
        if (event.type === 'journal') finish(link)
        else if (event.type === 'link' && event.state === 'stopped') finish(null)
        else if (event.type === 'link' && event.state === 'unavailable')
          finish(new Error(event.message ?? `@${session.handle} cannot be read right now.`))
      })
      const timer = setTimeout(
        () => finish(new Error(`@${session.handle}’s machine did not answer in time. Try again shortly.`)),
        readMs,
      )
      link.ensure(false)
    })
  }

  /** The prompt origin of the turn a session is running now, if any. */
  private runningOrigin(account: Account, ref: SessionRef) {
    const entries = this.hub.links.get(linkKey(account.userId, ref))?.journal.entries ?? []
    const ended = new Set(entries.flatMap(entry => (entry.kind === 'ended' ? [entry.turn] : [])))
    const started = [...entries]
      .reverse()
      .find(
        (entry): entry is Extract<typeof entry, { kind: 'started' }> =>
          entry.kind === 'started' && !ended.has(entry.turn),
      )
    const queued = started && entries.find(entry => entry.kind === 'queued' && entry.turn === started.turn)
    if (queued?.kind === 'queued') return queued.origin
    // A terminal's turn came from the message typed into it, if any.
    return (
      account.store.deliveries.deliveries.find(
        item => item.via === 'terminal' && item.state === 'running' && sessionKey(item) === sessionKey(ref),
      )?.origin ?? null
    )
  }

  /** A machine by name or ID, for an agent's tool call. */
  private machine(account: Account, wanted: unknown) {
    if (typeof wanted !== 'string' || !wanted.trim()) throw new Error('Name a machine.')
    const key = wanted.trim().toLowerCase()
    const matches = account.targets.filter(item => item.id === wanted.trim() || item.name.toLowerCase() === key)
    if (matches.length !== 1)
      throw new Error(
        matches.length
          ? `Several machines are named ${wanted}. Use a machine ID.`
          : `No machine named ${wanted}. Call list_machines to see them.`,
      )
    if (matches[0].error) throw new Error(`${matches[0].name} is not reachable: ${matches[0].error}`)
    return matches[0].id
  }

  /** A session by @handle or name, for an agent's tool call. */
  private named(account: Account, wanted: unknown): ChatSession {
    if (typeof wanted !== 'string' || !wanted.trim()) throw new Error('Name a session.')
    const key = wanted.trim().replace(/^@/, '').toLowerCase()
    const matches = account.view.filter(item => item.handle === key || item.name.toLowerCase() === key)
    if (!matches.length) throw new Error(`No session named ${wanted}. Call list_sessions to see the names.`)
    if (matches.length > 1)
      throw new Error(
        `Several sessions are named ${wanted}; use one of: ${matches.map(item => `@${item.handle}`).join(', ')}.`,
      )
    return matches[0]
  }

  async sessionReply(
    account: Account,
    delivery: Delivery,
    source: Extract<DeliverySource, { kind: 'session' }>,
    stop: { stopReason: string; error: string | null } | null,
    text: string,
  ) {
    const member = findSession(account, delivery)
    const handle = member?.handle ?? 'session'
    const body =
      stop?.stopReason === 'end_turn' || stop?.stopReason === 'max_tokens'
        ? text
        : `(@${handle} ${stop?.stopReason === 'cancelled' ? 'stopped' : 'failed'} without replying${stop?.error ? `: ${stop.error}` : ''}.)`
    const reply = this.deliveries.create(
      source.from,
      {
        kind: 'session',
        threadId: source.threadId,
        hop: source.hop,
        from: { targetId: delivery.targetId, sessionId: delivery.sessionId, name: member?.name ?? handle, handle },
        reply: true,
      },
      replyPrompt(handle, body),
      {
        kind: 'reply',
        from: { targetId: delivery.targetId, sessionId: delivery.sessionId, name: member?.name ?? handle },
        threadId: source.threadId,
        summary: summary(body),
      },
    )
    await this.deliveries.add(account, reply)
    await this.deliveries
      .send(account, reply)
      .catch(error => this.deliveries.fail(account, reply, (error as Error).message))
  }

  /** Outpost tools called by a session's agent (machine/mcp.ts). */
  async call(account: Account, ref: SessionRef, tool: string, args: Record<string, unknown>) {
    await this.hub.fresh(account)
    const sender = findSession(account, ref)
    const self = (item: SessionRef) => item.targetId === ref.targetId && item.sessionId === ref.sessionId

    if (tool === 'list_machines')
      return {
        machines: account.targets.map(target => ({
          machine: target.name,
          sessions: account.view.filter(item => item.targetId === target.id).length,
          reachable: target.error === null,
          ...(target.error ? { problem: target.error } : {}),
        })),
      }

    if (tool === 'list_sessions')
      return {
        sessions: account.view
          .filter(item => !self({ targetId: item.targetId, sessionId: item.id }))
          .map(item => ({
            handle: `@${item.handle}`,
            id: item.id,
            name: item.name,
            tool: item.tool,
            machine: item.target,
            directory: item.rootDir,
            activity: item.activity.state,
            runningIn: item.driver,
          })),
        channels: account.store.channels.channels
          .filter(channel => channel.members.some(member => self(member)))
          .map(channel => `#${channel.name}`),
      }

    if (tool === 'message_session') {
      const input = args as { session?: unknown; message?: unknown }
      if (typeof input.message !== 'string' || !input.message.trim()) throw new Error('Write a message.')
      if (input.message.length > chatLimits.text) throw new Error('The message is too long.')
      const recipient = this.named(account, input.session)
      if (self({ targetId: recipient.targetId, sessionId: recipient.id })) throw new Error('That is this session.')
      if (!this.allowSend(ref)) throw new Error('Too many messages this minute. Wait, or report back to the user.')
      const thread = await this.thread(account, ref)
      await this.send(account, ref, { targetId: recipient.targetId, sessionId: recipient.id }, thread, input.message)
      return {
        sent: true,
        to: `@${recipient.handle}`,
        note:
          recipient.driver === 'terminal' && recipient.delivery === 'manual'
            ? 'That session takes messages when its user delivers them. The reply arrives here as a new message.'
            : 'The reply arrives here later as a new message.',
      }
    }

    if (tool === 'read_session') {
      const input = args as { session?: unknown; turns?: unknown }
      const count = input.turns === undefined ? 3 : input.turns
      if (typeof count !== 'number' || !Number.isInteger(count) || count < 1 || count > 10)
        throw new Error('turns is a whole number from 1 to 10.')
      const session = this.named(account, input.session)
      const about = {
        session: `@${session.handle}`,
        id: session.id,
        name: session.name,
        tool: session.tool,
        machine: session.target,
        directory: session.rootDir,
      }
      const link = await this.view(account, session)
      if (!link)
        return {
          ...about,
          running: false,
          note: `@${session.handle} is stopped. Its earlier conversations are in search_history and read_context with sessionId ${session.id}.`,
        }
      return {
        ...about,
        running: true,
        activity: link.info?.activity.state ?? session.activity.state,
        runningIn: session.driver,
        ...digest(transcript(link.journal.entries, link.journal.truncated), count),
      }
    }

    if (tool === 'start_session') {
      const input = args as Record<string, unknown>
      if (typeof input.message !== 'string' || !input.message.trim()) throw new Error('Write the first message.')
      if (input.message.length > chatLimits.text) throw new Error('The message is too long.')
      const targetId = input.machine === undefined ? ref.targetId : this.machine(account, input.machine)
      const tool = input.tool ?? sender?.tool
      if (!isHarnessId(tool)) throw new Error(`tool is one of ${harnesses.map(harness => harness.id).join(', ')}.`)
      const rootDir = input.directory ?? (targetId === ref.targetId ? sender?.rootDir : undefined)
      if (rootDir === undefined) throw new Error('Give the directory on that machine.')
      const creation = {
        name: typeof input.name === 'string' ? input.name.trim() : input.name,
        rootDir,
        tool,
        ...(input.create_directory === true ? { createDirectory: true } : {}),
        ...(input.instructions !== undefined ? { instructions: input.instructions } : {}),
      }
      if (!validSession(creation))
        throw new Error(`The session settings are not valid: ${schemaErrorsText(validSession.errors)}.`)
      // Only a session that was created counts toward the hourly limit.
      const starts = this.recent(this.starts, ref, 3_600_000)
      if (starts.length >= chatLimits.sessionStartsPerHour)
        throw new Error(
          `This session started ${chatLimits.sessionStartsPerHour} sessions in the last hour. Message an existing one instead.`,
        )
      if (!this.allowSend(ref)) throw new Error('Too many messages this minute. Wait, or report back to the user.')
      const thread = await this.thread(account, ref)
      const by = sender ? `@${sender.handle}` : 'a session'
      const context = await this.hub.dependencies.resolve(account.owner, targetId)
      const created = await this.hub.dependencies.create(context, creation, by)
      this.starts.set(sessionKey(ref), [...this.recent(this.starts, ref, 3_600_000), Date.now()])
      await this.hub.refresh(account)
      const session = findSession(account, { targetId, sessionId: created.id })
      await this.send(account, ref, { targetId, sessionId: created.id }, thread, input.message)
      return {
        started: true,
        session: session ? `@${session.handle}` : created.name,
        id: created.id,
        name: created.name,
        tool: created.tool,
        machine: account.machines.get(targetId)?.name ?? targetId,
        directory: created.rootDir,
        note: 'It works on the message in its own chat, and its reply arrives here later as a new message. Follow it with read_session; the user sees it with their other sessions.',
      }
    }

    if (tool === 'post_to_channel') {
      const input = args as { channel?: unknown; message?: unknown }
      if (typeof input.message !== 'string' || !input.message.trim()) throw new Error('Write a message.')
      if (input.message.length > chatLimits.text) throw new Error('The message is too long.')
      const name = typeof input.channel === 'string' ? input.channel.trim().replace(/^#/, '').toLowerCase() : ''
      const channel = account.store.channels.channels.find(
        item => item.name.toLowerCase() === name && item.members.some(member => self(member)),
      )
      const member = channel?.members.find(item => self(item))
      if (!channel || !member)
        throw new Error(`This session is not in #${name || '?'}. list_sessions shows its channels.`)
      if (!this.allowSend(ref)) throw new Error('Too many messages this minute. Wait, or report back to the user.')
      // A post during a channel turn continues that conversation, within its limits.
      const origin = this.runningOrigin(account, ref)
      const running = account.store.deliveries.deliveries.find(
        item =>
          notStopped(item) &&
          item.source.kind === 'channel' &&
          item.source.channelId === channel.id &&
          sessionKey(item) === sessionKey(ref),
      )
      const source = running?.source.kind === 'channel' ? running.source : null
      const id = randomUUID()
      const known = channel.members.map(item => item.handle)
      const found = mentions(input.message, known)
      const message: ChannelMessage = {
        id,
        channelId: channel.id,
        at: now(),
        author: { kind: 'session', ...member },
        text: input.message.trim(),
        mentions: found.everyone ? known : found.handles,
        root: source?.root ?? id,
        hop: source ? source.hop + 1 : origin ? 1 : 0,
        turn: null,
        key: null,
        files: [],
      }
      await account.store.append(message)
      broadcast(account, { type: 'message', message })
      await this.channels.route(account, channel, message, member)
      return { posted: true, channel: `#${channel.name}` }
    }

    if (tool === 'fetch_file') {
      const input = args as { session?: unknown; file?: unknown }
      const owner = this.named(account, input.session)
      if (typeof input.file !== 'string' || !input.file.trim()) throw new Error('Name the file or give its ID.')
      const signal = AbortSignal.timeout(120_000)
      const source = await this.hub.dependencies.resolve(account.owner, owner.targetId)
      const files = await this.hub.dependencies.files.list(source, owner.id, signal)
      const wanted = input.file.trim()
      const file = files.find(item => item.id === wanted) ?? [...files].reverse().find(item => item.name === wanted)
      if (!file)
        throw new Error(
          `@${owner.handle} has no file ${wanted}. Its files: ${files.map(item => item.name).join(', ') || 'none'}.`,
        )
      const { bytes } = await this.hub.dependencies.files.read(source, owner.id, file.id, signal)
      const destination = await this.hub.dependencies.resolve(account.owner, ref.targetId)
      const stored = await this.hub.dependencies.files.receive(destination, ref.sessionId, file.name, bytes, signal)
      return { stored: true, file: stored, from: `@${owner.handle}` }
    }

    if (tool === 'schedule_task') {
      const input = args as { name?: unknown; message?: unknown }
      if (typeof input.name !== 'string' || !input.name.trim() || input.name.trim().length > 80)
        throw new Error('Name the schedule in one line of at most 80 characters.')
      if (typeof input.message !== 'string' || !input.message.trim()) throw new Error('Write the message to send.')
      if (input.message.length > chatLimits.schedulePrompt) throw new Error('The message is too long.')
      const when = scheduleWhen(args)
      if (!this.allowSend(ref)) throw new Error('Too many messages this minute. Wait, or report back to the user.')
      const schedule = await this.schedules.saveForSession(account, ref, {
        name: input.name,
        prompt: input.message,
        when,
        enabled: true,
      })
      return {
        scheduled: true,
        ...scheduleView(schedule),
        now: now(),
        note: 'Outpost sends the message to this session then, as a new turn. The user sees it under Schedules in Chat.',
      }
    }

    if (tool === 'list_schedules')
      return { now: now(), schedules: this.schedules.forSession(account, ref).map(scheduleView) }

    if (tool === 'cancel_schedule') {
      const wanted = (args as { schedule?: unknown }).schedule
      if (typeof wanted !== 'string' || !wanted.trim()) throw new Error('Name the schedule or give its ID.')
      const cancelled = await this.schedules.cancelForSession(account, ref, wanted.trim())
      return { cancelled: true, id: cancelled.id, name: cancelled.name }
    }

    throw new Error('Unknown Outpost tool.')
  }
}
