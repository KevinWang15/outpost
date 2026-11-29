// `outpost-terminal agent kimi KIMI`: Kimi Code's ACP server. When it reopens a
// conversation, Kimi replays each prompt joined with the reminders it added to
// it (`<system-reminder>…</system-reminder>`, such as the date). Those are
// Kimi's own context, not the user's words, so the replay leaves them out.
import { isRecord, relay, type Message } from './relay'

const reminders = /<system-reminder>[\s\S]*?<\/system-reminder>/g

/** A replayed prompt without Kimi's reminders, or null when nothing else is left. */
export function withoutReminders(text: string) {
  const left = text.replace(reminders, '')
  return left === text ? text : left.trim() ? left.trim() : null
}

export function kimiAgent(executable: string) {
  /** Conversations being reopened, by load request ID. */
  const loading = new Map<unknown, string>()
  return relay(executable, ['acp'], {
    toAgent(message) {
      if (message.method === 'session/load' && 'id' in message && isRecord(message.params))
        loading.set(message.id, String(message.params.sessionId))
    },
    toClient(message): Message[] {
      if (loading.has(message.id) && ('result' in message || 'error' in message)) loading.delete(message.id)
      const params = message.params
      if (message.method !== 'session/update' || !isRecord(params) || !isRecord(params.update)) return [message]
      const { update } = params
      if (
        update.sessionUpdate !== 'user_message_chunk' ||
        !isRecord(update.content) ||
        update.content.type !== 'text' ||
        typeof update.content.text !== 'string' ||
        ![...loading.values()].includes(String(params.sessionId))
      )
        return [message]
      const text = withoutReminders(update.content.text)
      if (text === null) return []
      update.content.text = text
      return [message]
    },
  })
}
