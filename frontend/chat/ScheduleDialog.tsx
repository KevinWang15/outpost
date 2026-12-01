import { useMemo, useState } from 'react'
import { Play, Trash2 } from 'lucide-react'
import { describeCron, nextRun, parseCron } from '../../shared/cron'
import { chatLimits, parseSessionKey, sessionKey, type SessionRef } from '../../shared/chatApi'
import { Dialog } from '../ui/Dialog'
import { useChat } from './context'
import { DialogFooter } from './Dialogs'
import { dateTime } from './format'
import { useShowError } from '../ui/error-context'

const presets = [
  { id: 'daily', label: 'Every day', cron: (h: number, m: number) => `${m} ${h} * * *` },
  { id: 'weekdays', label: 'Weekdays', cron: (h: number, m: number) => `${m} ${h} * * 1-5` },
  { id: 'weekly', label: 'Every Monday', cron: (h: number, m: number) => `${m} ${h} * * 1` },
  { id: 'hourly', label: 'Every hour', cron: (_h: number, m: number) => `${m} * * * *` },
] as const

const pad = (value: number) => String(value).padStart(2, '0')
/** An instant as a `datetime-local` value, in the browser's time zone. */
const localInput = (date: Date) =>
  `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T${pad(date.getHours())}:${pad(date.getMinutes())}`
const nextHour = () => new Date(Math.ceil((Date.now() + 1) / 3_600_000) * 3_600_000)
const oncePreview = (at: Date) =>
  Number.isNaN(at.getTime())
    ? 'Choose a date and time.'
    : at.getTime() > Date.now()
      ? `Runs ${dateTime(at)}, then is removed.`
      : 'That time has passed.'

export function ScheduleDialog({
  scheduleId,
  session,
  onClose,
}: {
  scheduleId: string | null
  session: SessionRef | null
  onClose: () => void
}) {
  const { client } = useChat()
  const existing = scheduleId ? client.schedules.get(scheduleId) : undefined
  const [name, setName] = useState(existing?.name ?? '')
  const [target, setTarget] = useState(
    existing
      ? sessionKey(existing)
      : session
        ? sessionKey(session)
        : client.sessions[0]
          ? sessionKey({ targetId: client.sessions[0].targetId, sessionId: client.sessions[0].id })
          : '',
  )
  const [prompt, setPrompt] = useState(existing?.prompt ?? '')
  const repeat = existing?.when.kind === 'repeat' ? existing.when : null
  const [once, setOnce] = useState(existing?.when.kind === 'once')
  const [at, setAt] = useState(localInput(existing?.when.kind === 'once' ? new Date(existing.when.at) : nextHour()))
  const [cron, setCron] = useState(repeat?.cron ?? '0 9 * * 1-5')
  const [timeZone, setTimeZone] = useState(repeat?.timeZone ?? Intl.DateTimeFormat().resolvedOptions().timeZone)
  const [enabled, setEnabled] = useState(existing?.enabled ?? true)
  const [custom, setCustom] = useState(false)
  const [busy, setBusy] = useState(false)
  const showError = useShowError()
  const time = cron.match(/^(\d+) (\d+|\*) /)
  const [hour, minute] = [time && time[2] !== '*' ? Number(time[2]) : 9, time ? Number(time[1]) : 0]
  const preset = presets.find(item => item.cron(hour, minute) === cron)?.id ?? 'custom'
  const preview = useMemo(() => {
    try {
      const next = nextRun(parseCron(cron), timeZone)
      return next ? `Next: ${dateTime(next)}` : 'Never runs.'
    } catch (problem) {
      return (problem as Error).message
    }
  }, [cron, timeZone])
  const onceAt = new Date(at)
  async function submit(event: React.FormEvent) {
    event.preventDefault()
    setBusy(true)
    try {
      const ref = parseSessionKey(target)
      if (!ref) throw new Error('Choose a target session.')
      if (once && Number.isNaN(onceAt.getTime())) throw new Error('Choose a date and time.')
      await client.call({
        type: 'schedule-save',
        schedule: {
          ...(existing ? { id: existing.id } : {}),
          name,
          targetId: ref.targetId,
          sessionId: ref.sessionId,
          prompt,
          when: once ? { kind: 'once', at: onceAt.toISOString() } : { kind: 'repeat', cron, timeZone },
          enabled,
        },
      })
      onClose()
    } catch (problem) {
      setBusy(false)
      showError(existing ? 'Could not save the schedule' : 'Could not create the schedule', problem)
    }
  }
  return (
    <Dialog
      title={existing ? existing.name : 'New schedule'}
      description="Sends a message to a session once or at set times, while Outpost is running. Replies appear in that session’s chat."
      busy={busy}
      onClose={onClose}
      footer={
        <DialogFooter
          busy={busy}
          onClose={onClose}
          action={existing ? 'Save' : 'Create schedule'}
          form="schedule-form"
          danger={
            existing && (
              <>
                <button
                  className="button push-left"
                  type="button"
                  disabled={busy}
                  onClick={async () => {
                    setBusy(true)
                    try {
                      await client.call({ type: 'schedule-delete', scheduleId: existing.id })
                      onClose()
                    } catch (problem) {
                      setBusy(false)
                      showError('Could not delete the schedule', problem)
                    }
                  }}
                >
                  <Trash2 size={14} /> Delete
                </button>
                <button
                  className="button"
                  type="button"
                  disabled={busy}
                  onClick={() =>
                    void client
                      .call({ type: 'schedule-run', scheduleId: existing.id })
                      .catch(problem => showError('Could not run the schedule', problem))
                  }
                >
                  <Play size={14} /> Run now
                </button>
              </>
            )
          }
        />
      }
    >
      <form id="schedule-form" className="form" onSubmit={submit}>
        <label className="field">
          <span className="label">Name</span>
          <input
            required
            autoFocus
            maxLength={80}
            value={name}
            placeholder="Morning summary"
            onChange={event => setName(event.target.value)}
          />
        </label>
        <label className="field">
          <span className="label">Session</span>
          <select required value={target} onChange={event => setTarget(event.target.value)}>
            {client.sessions.map(item => (
              <option key={item.id} value={sessionKey({ targetId: item.targetId, sessionId: item.id })}>
                {item.name} · {item.target}
              </option>
            ))}
          </select>
        </label>
        <label className="field">
          <span className="label">Message</span>
          <textarea
            required
            rows={4}
            maxLength={chatLimits.schedulePrompt}
            value={prompt}
            placeholder="Summarize what changed on main since yesterday and flag anything risky."
            onChange={event => setPrompt(event.target.value)}
          />
        </label>
        <div className="form-row">
          <label className="field grow">
            <span className="label">When</span>
            <select
              value={once ? 'once' : custom ? 'custom' : preset}
              onChange={event => {
                const chosen = presets.find(item => item.id === event.target.value)
                setOnce(event.target.value === 'once')
                setCustom(event.target.value === 'custom')
                if (chosen) setCron(chosen.cron(hour, minute))
              }}
            >
              <option value="once">Once</option>
              {presets.map(item => (
                <option key={item.id} value={item.id}>
                  {item.label}
                </option>
              ))}
              <option value="custom">Custom (cron)</option>
            </select>
          </label>
          {once && (
            <label className="field">
              <span className="label">Date and time</span>
              <input type="datetime-local" required value={at} onChange={event => setAt(event.target.value)} />
            </label>
          )}
          {!once && !custom && preset !== 'custom' && (
            <label className="field">
              <span className="label">{preset === 'hourly' ? 'Minute' : 'Time'}</span>
              {preset === 'hourly' ? (
                <input
                  type="number"
                  min={0}
                  max={59}
                  value={minute}
                  onChange={event => setCron(presets[3].cron(hour, Number(event.target.value)))}
                />
              ) : (
                <input
                  type="time"
                  value={`${String(hour).padStart(2, '0')}:${String(minute).padStart(2, '0')}`}
                  onChange={event => {
                    const [h, m] = event.target.value.split(':').map(Number)
                    setCron(presets.find(item => item.id === preset)!.cron(h, m))
                  }}
                />
              )}
            </label>
          )}
        </div>
        {!once && (custom || preset === 'custom') && (
          <label className="field">
            <span className="label">Cron expression</span>
            <input
              value={cron}
              spellCheck={false}
              pattern="[0-9*,\/ \-]+"
              onChange={event => setCron(event.target.value)}
            />
            <small>minute hour day month weekday: {describeCron(cron)}</small>
          </label>
        )}
        {once ? (
          <p className="hint">{oncePreview(onceAt)}</p>
        ) : (
          <label className="field">
            <span className="label">Time zone</span>
            <input value={timeZone} spellCheck={false} onChange={event => setTimeZone(event.target.value)} />
            <small>{preview}</small>
          </label>
        )}
        <label className="check">
          <input type="checkbox" checked={enabled} onChange={event => setEnabled(event.target.checked)} />
          Enabled
        </label>
        {existing?.createdBy === 'session' && <p className="hint">The session set this up for itself.</p>}
        {existing?.lastRun && (
          <p className={existing.lastRun.ok ? 'hint' : 'error'}>
            Last run {new Date(existing.lastRun.at).toLocaleString()}:{' '}
            {existing.lastRun.ok ? 'replied' : existing.lastRun.message}
          </p>
        )}
      </form>
    </Dialog>
  )
}
