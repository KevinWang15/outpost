// `outpost-terminal agent antigravity AGY`: Antigravity CLI's ACP server,
// pinning its `.gemini` store and mapping ACP `systemPrompt` append and HTTP
// MCP server capabilities onto `agy acp`'s native `_meta.antigravity` surface.
import { isRecord, relay } from './relay'

export function antigravityAgent(executable: string) {
  const geminiDir = process.env.ANTIGRAVITY_GEMINI_DIR
  const initializing = new Set<unknown>()
  let systemPromptMeta = false
  return relay(executable, geminiDir ? ['acp', '--gemini-dir', geminiDir] : ['acp'], {
    toClient(message) {
      if (initializing.has(message.id) && isRecord(message.result)) {
        initializing.delete(message.id)
        const capabilities = (message.result.agentCapabilities ??= {}) as Record<string, unknown>
        const meta =
          isRecord(capabilities._meta) && isRecord(capabilities._meta.antigravity)
            ? capabilities._meta.antigravity
            : null
        const sessionCapabilities = (capabilities.sessionCapabilities ??= {}) as Record<string, unknown>
        if (meta && isRecord(meta.systemPrompt) && meta.systemPrompt.append && !sessionCapabilities.systemPrompt) {
          systemPromptMeta = true
          sessionCapabilities.systemPrompt = {}
        }
        const mcpCapabilities = (capabilities.mcpCapabilities ??= {}) as Record<string, unknown>
        mcpCapabilities.http ??= true
      }
      return [message]
    },
    toAgent(message) {
      if (message.method === 'initialize' && 'id' in message) initializing.add(message.id)
      if ((message.method !== 'session/new' && message.method !== 'session/load') || !systemPromptMeta) return
      if (!isRecord(message.params)) return
      const system = message.params.systemPrompt
      if (!isRecord(system) || system.mode !== 'append' || !Array.isArray(system.content)) return
      const text = system.content
        .filter(
          (block): block is { type: 'text'; text: string } =>
            isRecord(block) && block.type === 'text' && typeof block.text === 'string',
        )
        .map(block => block.text)
        .join('\n')
      const meta = (isRecord(message.params._meta) ? message.params._meta : {}) as Record<string, unknown>
      const antigravity = (isRecord(meta.antigravity) ? meta.antigravity : {}) as Record<string, unknown>
      message.params._meta = { ...meta, antigravity: { ...antigravity, systemPrompt: { append: text } } }
      delete message.params.systemPrompt
    },
  })
}
