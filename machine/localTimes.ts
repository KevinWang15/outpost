/** Fields of Outpost tool replies that hold an instant. */
const timeFields = new Set([
  'now',
  'next',
  'at',
  'timestamp',
  'startedAt',
  'endedAt',
  'checkedAt',
  'createdAt',
  'updatedAt',
])
const instant = /\b\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(?::\d{2}(?:\.\d{1,9})?)?Z\b/g
const formats = new Map<string, Intl.DateTimeFormat>()

/** An instant written as this machine's wall-clock time with its offset, e.g.
 * 2026-11-30T13:04:05+08:00: the same moment, as the user's clock shows it. */
export function localInstant(value: string, timeZone: string) {
  const date = new Date(value)
  if (Number.isNaN(date.getTime())) return value
  let format = formats.get(timeZone)
  if (!format) {
    format = new Intl.DateTimeFormat('en-US', {
      timeZone,
      hourCycle: 'h23',
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
      timeZoneName: 'longOffset',
    })
    formats.set(timeZone, format)
  }
  const parts = Object.fromEntries(format.formatToParts(date).map(part => [part.type, part.value]))
  const offset = /^GMT([+-]\d{2}:\d{2})?$/.exec(parts.timeZoneName ?? '')
  if (!offset) return value
  return `${parts.year}-${parts.month}-${parts.day}T${parts.hour}:${parts.minute}:${parts.second}${offset[1] ?? '+00:00'}`
}

/** A tool reply with its times in this machine's time zone; text an agent or a
 * conversation wrote is left alone. The zone is named once, at the top. */
export function withLocalTimes(reply: unknown, timeZone: string): unknown {
  const convert = (value: unknown, key: string | null): unknown => {
    if (typeof value === 'string')
      return key && (timeFields.has(key) || key === 'when')
        ? value.replace(instant, match => localInstant(match, timeZone))
        : value
    if (Array.isArray(value))
      return value.map(item => convert(item, key === 'messages' || key === 'results' ? null : key))
    if (value && typeof value === 'object')
      return Object.fromEntries(Object.entries(value).map(([name, field]) => [name, convert(field, name)]))
    return value
  }
  const converted = convert(reply, null)
  return converted && typeof converted === 'object' && !Array.isArray(converted)
    ? { timeZone, ...converted }
    : converted
}

/** The first (or last) millisecond of a calendar day in a zone, as an instant. */
export function localDayBound(day: string, timeZone: string, end: boolean) {
  const [year, month, date] = day.split('-').map(Number)
  const wall = Date.UTC(year, month - 1, date, end ? 23 : 0, end ? 59 : 0, end ? 59 : 0, end ? 999 : 0)
  // The zone's offset at that wall-clock time; a second look settles a DST change.
  let at = wall
  for (let i = 0; i < 2; i++) {
    const offset = /([+-])(\d{2}):(\d{2})$/.exec(localInstant(new Date(at).toISOString(), timeZone))
    const minutes = offset ? (offset[1] === '-' ? -1 : 1) * (Number(offset[2]) * 60 + Number(offset[3])) : 0
    at = wall - minutes * 60_000
  }
  return new Date(at).toISOString()
}

/** History date filters given as a calendar day mean that day on this machine's clock. */
export function localHistoryDates(args: Record<string, unknown>, timeZone: string) {
  const day = (value: unknown) => typeof value === 'string' && /^\d{4}-\d{2}-\d{2}$/.test(value)
  return {
    ...args,
    ...(day(args.after) ? { after: localDayBound(String(args.after), timeZone, false) } : {}),
    ...(day(args.before) ? { before: localDayBound(String(args.before), timeZone, true) } : {}),
  }
}
