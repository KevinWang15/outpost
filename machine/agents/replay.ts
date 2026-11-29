// A reopened conversation's replay for transports whose tool resumes without
// one: its latest native messages, as the session/update notifications that
// ACP session/load sends.
import { chatHost } from '../../shared/chatHost'
import type { Message } from './relay'

/** The most messages, and text, a reopened conversation replays. */
const replayMessages = 300
const replayBytes = 512 * 1024

type Spoken = { role: 'user' | 'assistant' | 'tool'; text: string }

export function replay(sessionId: string, messages: Iterable<Spoken>): Message[] {
  const all = [...messages]
    .filter(message => message.role !== 'tool')
    .map(message => ({ role: message.role, text: message.text.slice(0, chatHost.maxText) }))
  let bytes = 0
  let start = all.length
  while (start > 0 && all.length - start < replayMessages && bytes + all[start - 1].text.length <= replayBytes)
    bytes += all[--start].text.length
  return all.slice(start).map((message, index) => ({
    jsonrpc: '2.0',
    method: 'session/update',
    params: {
      sessionId,
      update: {
        sessionUpdate: message.role === 'user' ? 'user_message_chunk' : 'agent_message_chunk',
        messageId: `history-${index}`,
        content: { type: 'text', text: message.text },
      },
    },
  }))
}

/** session/load for a tool that only resumes: the request becomes session/resume,
 * and its success is preceded by the conversation's replay. */
export function resumeAsLoad(messages: (sessionId: string) => Iterable<Spoken>, label: string) {
  const resuming = new Map<unknown, string>()
  return {
    toAgent(message: Message) {
      if (message.method !== 'session/load') return
      message.method = 'session/resume'
      const params = message.params as Record<string, unknown> | undefined
      if ('id' in message && typeof params?.sessionId === 'string') resuming.set(message.id, params.sessionId)
    },
    toClient(message: Message): Message[] {
      const reopened = resuming.get(message.id)
      if (reopened === undefined || !('result' in message || 'error' in message)) return [message]
      resuming.delete(message.id)
      if (!message.result) return [message]
      try {
        return [...replay(reopened, messages(reopened)), message]
      } catch (error) {
        process.stderr.write(`Outpost could not replay the ${label} conversation: ${(error as Error).message}\n`)
        return [message]
      }
    },
  }
}
