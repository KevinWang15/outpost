// `outpost-terminal agent deepseek DSH`: DeepSeek Harness's ACP server, with
// its advertised session/resume offered as the session/load the chat host
// uses. Resume does not replay the conversation, so this replays it from the
// native history, as load would. Everything else (prompts, approvals, updates,
// MCP servers) passes through.
import { DeepSeek } from '../harnesses/deepseek'
import { isRecord, relay } from './relay'
import { resumeAsLoad } from './replay'

export function deepseekAgent(executable: string) {
  const harness = new DeepSeek()
  const initializing = new Set<unknown>()
  const reopen = resumeAsLoad(sessionId => harness.messages(harness.home(process.env), sessionId), 'DeepSeek')
  let resume = false
  const patch = process.env.OUTPOST_DSH_PATCH
  const args = patch ? ['--profile', 'acp', '--patch', patch] : ['--profile', 'acp']
  return relay(executable, args, {
    toAgent(message) {
      if (message.method === 'initialize' && 'id' in message) initializing.add(message.id)
      if (resume) reopen.toAgent(message)
    },
    toClient(message) {
      if (initializing.has(message.id) && isRecord(message.result)) {
        initializing.delete(message.id)
        const capabilities = (message.result.agentCapabilities ??= {}) as Record<string, unknown>
        const session = isRecord(capabilities.sessionCapabilities) ? capabilities.sessionCapabilities : {}
        resume = Boolean(session.resume) && !capabilities.loadSession
        if (resume) capabilities.loadSession = true
      }
      return reopen.toClient(message)
    },
  })
}
