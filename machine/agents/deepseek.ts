// `outpost-terminal agent deepseek DSH`: DeepSeek Harness's ACP server, with
// its advertised session/resume offered as the session/load the chat host
// uses. Resume does not replay the conversation, so this replays it from the
// native history, as load would. Everything else (prompts, approvals, updates,
// MCP servers) passes through.
import { chatHost } from '../../shared/chatHost'
import { DeepSeek } from '../harnesses/deepseek'
import { isRecord, relay, type Message } from './relay'

/** The most messages, and text, a reopened conversation replays. */
const replayMessages = 300
const replayBytes = 512 * 1024

/** The conversation's latest messages, as the session/update notifications of a load. */
function replay(sessionId: string): Message[] {
  const harness = new DeepSeek()
  const messages = [...harness.messages(harness.home(process.env), sessionId)].map(message => ({
    role: message.role,
    text: message.text.slice(0, chatHost.maxText),
  }))
  let bytes = 0
  let start = messages.length
  while (
    start > 0 &&
    messages.length - start < replayMessages &&
    bytes + messages[start - 1].text.length <= replayBytes
  )
    bytes += messages[--start].text.length
  return messages.slice(start).map((message, index) => ({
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

export function deepseekAgent(executable: string) {
  const initializing = new Set<unknown>()
  /** Resume requests in flight, by request ID: the conversation each reopens. */
  const resuming = new Map<unknown, string>()
  let resume = false
  return relay(executable, ['--profile', 'acp'], {
    toAgent(message) {
      if (message.method === 'initialize' && 'id' in message) initializing.add(message.id)
      if (message.method === 'session/load' && resume) {
        message.method = 'session/resume'
        if ('id' in message && isRecord(message.params) && typeof message.params.sessionId === 'string')
          resuming.set(message.id, message.params.sessionId)
      }
    },
    toClient(message) {
      if (initializing.has(message.id) && isRecord(message.result)) {
        initializing.delete(message.id)
        const capabilities = (message.result.agentCapabilities ??= {}) as Record<string, unknown>
        const session = isRecord(capabilities.sessionCapabilities) ? capabilities.sessionCapabilities : {}
        resume = Boolean(session.resume) && !capabilities.loadSession
        if (resume) capabilities.loadSession = true
      }
      const reopened = resuming.get(message.id)
      if (reopened === undefined || !('result' in message || 'error' in message)) return [message]
      resuming.delete(message.id)
      if (!message.result) return [message]
      try {
        return [...replay(reopened), message]
      } catch (error) {
        process.stderr.write(`Outpost could not replay the DeepSeek conversation: ${(error as Error).message}\n`)
        return [message]
      }
    },
  })
}
