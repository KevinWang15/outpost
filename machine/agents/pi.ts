import { platformCommand } from '../windows'
// `outpost-terminal agent pi PI`: an ACP server for Outpost Chat in front of Pi,
// which has none of its own. Each session runs `pi --mode rpc` on its session
// ID: prompts, streamed text, thinking and tool calls map onto ACP, the model
// onto a config option, session instructions onto --append-system-prompt and the
// session's MCP servers onto Outpost's Pi extension. Reopening a session replays
// its messages before answering, as session/load does.
import { spawn, type ChildProcessByStdio } from 'node:child_process'
import type { Readable, Writable } from 'node:stream'
import { randomUUID } from 'node:crypto'
import { terminalService } from '../../shared/terminalService'
import { piExtension, piServers } from '../harnesses/pi'
import type { McpServer } from '../harnesses/harness'
import { isRecord } from './relay'

type Json = Record<string, unknown>
type Update = Json & { sessionUpdate: string }

/** Newline-delimited JSON split on LF only, as Pi's RPC framing asks. */
function records(stream: NodeJS.ReadableStream, each: (record: Json) => void) {
  let buffer = ''
  stream.setEncoding?.('utf8')
  stream.on('data', (chunk: string) => {
    buffer += chunk
    for (let newline = buffer.indexOf('\n'); newline >= 0; newline = buffer.indexOf('\n')) {
      const line = buffer.slice(0, newline).replace(/\r$/, '')
      buffer = buffer.slice(newline + 1)
      if (!line.trim()) continue
      try {
        const record = JSON.parse(line)
        if (isRecord(record)) each(record)
      } catch {
        /* Not a record. */
      }
    }
  })
}

const send = (message: Json) => process.stdout.write(`${JSON.stringify(message)}\n`)
const reply = (id: unknown, result: unknown) => send({ jsonrpc: '2.0', id, result })
const fail = (id: unknown, message: string, code = -32603) => send({ jsonrpc: '2.0', id, error: { code, message } })

/** A text of Pi's message content, without images, thinking or tool calls. */
const textOf = (content: unknown) =>
  typeof content === 'string'
    ? content
    : Array.isArray(content)
      ? content
          .flatMap(block => (isRecord(block) && block.type === 'text' ? [String(block.text ?? '')] : []))
          .join('\n')
      : ''

/** One Pi process in RPC mode, holding one session. */
class PiSession {
  private child: ChildProcessByStdio<Writable, Readable, null>
  private waiting = new Map<string, (response: Json) => void>()
  private turn: { id: unknown; aborted: boolean } | null = null
  /** Tool calls started in this turn, for their updates. */
  private message = randomUUID()
  models: { provider: string; id: string; name: string }[] = []
  model: string | null = null

  constructor(
    executable: string,
    readonly sessionId: string,
    cwd: string,
    mcpServers: unknown,
    systemPrompt: string | null,
  ) {
    // ACP servers, back in the neutral shape the Pi extension registers.
    const pairs = (list: unknown) =>
      Object.fromEntries(
        (Array.isArray(list) ? list : []).flatMap(item =>
          isRecord(item) ? [[String(item.name), String(item.value)]] : [],
        ),
      )
    const neutral = (Array.isArray(mcpServers) ? mcpServers : []).flatMap((server): McpServer[] =>
      !isRecord(server) || typeof server.name !== 'string'
        ? []
        : typeof server.url === 'string'
          ? [{ name: server.name, url: server.url, headers: pairs(server.headers) }]
          : [
              {
                name: server.name,
                command: String(server.command),
                args: (server.args as string[]) ?? [],
                env: pairs(server.env),
              },
            ],
    )
    const servers = piServers(neutral)
    const args = ['--mode', 'rpc', '--session-id', sessionId, '-e', piExtension()]
    try {
      const provider = JSON.parse(process.env.OUTPOST_PI_PROVIDER || 'null')
      if (isRecord(provider) && typeof provider.model === 'string' && provider.model)
        args.push('--provider', 'outpost', '--model', provider.model)
    } catch {
      /* Ignore malformed provider env. */
    }
    if (systemPrompt) args.push('--append-system-prompt', systemPrompt)
    this.child = spawn(...platformCommand(executable, args), {
      windowsHide: true,
      cwd,
      env: { ...process.env, OUTPOST_PI_MCP: JSON.stringify(servers) },
      stdio: ['pipe', 'pipe', 'inherit'],
    })
    this.child.on('exit', code => process.exit(code ?? 1))
    this.child.stdin.on('error', () => {})
    records(this.child.stdout, record => this.receive(record))
  }

  command(type: string, fields: Json = {}): Promise<Json> {
    const id = randomUUID()
    return new Promise((resolve, reject) => {
      this.waiting.set(id, response =>
        response.success === false ? reject(new Error(String(response.error ?? `${type} failed`))) : resolve(response),
      )
      this.child.stdin.write(`${JSON.stringify({ id, type, ...fields })}\n`)
    })
  }

  private update(update: Update) {
    send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId: this.sessionId, update } })
  }

  private receive(record: Json) {
    if (record.type === 'response' && typeof record.id === 'string') {
      this.waiting.get(record.id)?.(record)
      this.waiting.delete(record.id)
      return
    }
    if (!this.turn) return
    switch (record.type) {
      case 'message_start':
        if (isRecord(record.message) && record.message.role === 'assistant') this.message = randomUUID()
        return
      case 'message_update': {
        const event = isRecord(record.assistantMessageEvent) ? record.assistantMessageEvent : {}
        if (event.type === 'text_delta' && typeof event.delta === 'string')
          this.update({
            sessionUpdate: 'agent_message_chunk',
            messageId: this.message,
            content: { type: 'text', text: event.delta },
          })
        else if (event.type === 'thinking_delta' && typeof event.delta === 'string')
          this.update({
            sessionUpdate: 'agent_thought_chunk',
            messageId: this.message,
            content: { type: 'text', text: event.delta },
          })
        return
      }
      case 'message_end': {
        const message = isRecord(record.message) ? record.message : {}
        if (message.role === 'assistant' && message.stopReason === 'error' && typeof message.errorMessage === 'string')
          this.update({
            sessionUpdate: 'agent_message_chunk',
            messageId: this.message,
            content: { type: 'text', text: `\n\n${message.errorMessage}` },
          })
        return
      }
      case 'tool_execution_start':
        this.update({
          sessionUpdate: 'tool_call',
          toolCallId: String(record.toolCallId),
          title: String(record.toolName),
          kind:
            record.toolName === 'bash'
              ? 'execute'
              : record.toolName === 'read'
                ? 'read'
                : record.toolName === 'edit' || record.toolName === 'write'
                  ? 'edit'
                  : 'other',
          status: 'in_progress',
          rawInput: record.args,
        })
        return
      case 'tool_execution_end': {
        const result = isRecord(record.result) ? record.result : {}
        this.update({
          sessionUpdate: 'tool_call_update',
          toolCallId: String(record.toolCallId),
          status: record.isError ? 'failed' : 'completed',
          rawOutput: result,
          content: [{ type: 'content', content: { type: 'text', text: textOf(result.content) } }],
        })
        return
      }
      case 'agent_settled': {
        const turn = this.turn
        this.turn = null
        reply(turn.id, { stopReason: record.aborted || turn.aborted ? 'cancelled' : 'end_turn' })
        return
      }
    }
  }

  async prompt(id: unknown, blocks: unknown) {
    const parts = Array.isArray(blocks) ? blocks.filter(isRecord) : []
    const text = parts
      .flatMap(block =>
        block.type === 'text'
          ? [String(block.text)]
          : block.type === 'resource_link'
            ? [`[${String(block.name ?? block.uri)}](${String(block.uri)})`]
            : block.type === 'resource' && isRecord(block.resource) && typeof block.resource.text === 'string'
              ? [block.resource.text]
              : [],
      )
      .join('\n')
    const images = parts.flatMap(block =>
      block.type === 'image' ? [{ type: 'image', data: block.data, mimeType: block.mimeType }] : [],
    )
    if (this.turn) return fail(id, 'A turn is already running.')
    this.turn = { id, aborted: false }
    try {
      const response = await this.command('prompt', { message: text, ...(images.length ? { images } : {}) })
      // A command Pi handled itself starts no run.
      if (isRecord(response.data) && response.data.disposition === 'handled' && this.turn?.id === id) {
        this.turn = null
        reply(id, { stopReason: 'end_turn' })
      }
    } catch (error) {
      if (this.turn?.id === id) this.turn = null
      fail(id, (error as Error).message)
    }
  }

  cancel() {
    if (this.turn) this.turn.aborted = true
    void this.command('abort').catch(() => {})
  }

  /** The conversation so far, as session/load replays it. */
  async replay() {
    const response = await this.command('get_messages')
    const messages = isRecord(response.data) && Array.isArray(response.data.messages) ? response.data.messages : []
    messages.filter(isRecord).forEach((message, index) => {
      const text = textOf(message.content)
      if (!text.trim() || (message.role !== 'user' && message.role !== 'assistant')) return
      this.update({
        sessionUpdate: message.role === 'user' ? 'user_message_chunk' : 'agent_message_chunk',
        messageId: `history-${index}`,
        content: { type: 'text', text },
      })
    })
  }

  async loadModels() {
    try {
      const listed = await this.command('get_available_models')
      const models =
        isRecord(listed.data) && Array.isArray(listed.data.models) ? listed.data.models.filter(isRecord) : []
      this.models = models.map(model => ({
        provider: String(model.provider),
        id: String(model.id),
        name: String(model.name ?? model.id),
      }))
      const state = await this.command('get_state')
      const current = isRecord(state.data) && isRecord(state.data.model) ? state.data.model : null
      this.model = current ? `${String(current.provider)}/${String(current.id)}` : null
    } catch {
      /* No models configured yet. */
    }
  }

  config() {
    if (!this.models.length) return []
    return [
      {
        id: 'model',
        name: 'Model',
        category: 'model',
        type: 'select',
        currentValue: this.model ?? `${this.models[0].provider}/${this.models[0].id}`,
        options: this.models.map(model => ({ value: `${model.provider}/${model.id}`, name: model.name })),
      },
    ]
  }

  async setModel(value: string) {
    const slash = value.indexOf('/')
    await this.command('set_model', { provider: value.slice(0, slash), modelId: value.slice(slash + 1) })
    this.model = value
  }

  close() {
    this.child.stdin.end()
  }
}

export function piAgent(executable: string) {
  let session: PiSession | null = null
  const open = async (id: unknown, params: Json, load: boolean) => {
    if (session) return fail(id, 'This Pi bridge already has a session.')
    const sessionId = load ? String(params.sessionId) : randomUUID()
    const system =
      isRecord(params.systemPrompt) && Array.isArray(params.systemPrompt.content)
        ? params.systemPrompt.content
            .flatMap(block => (isRecord(block) && block.type === 'text' ? [String(block.text)] : []))
            .join('\n')
        : null
    session = new PiSession(
      executable,
      sessionId,
      String(params.cwd ?? process.cwd()),
      params.mcpServers,
      system || null,
    )
    try {
      await session.loadModels()
      if (load) await session.replay()
      reply(id, { ...(load ? {} : { sessionId }), configOptions: session.config() })
    } catch (error) {
      fail(id, (error as Error).message)
    }
  }
  records(process.stdin, message => {
    const { id, method } = message
    const params = isRecord(message.params) ? message.params : {}
    switch (method) {
      case 'initialize':
        return reply(id, {
          protocolVersion: 1,
          agentCapabilities: {
            loadSession: true,
            promptCapabilities: { image: true },
            mcpCapabilities: { http: true },
            sessionCapabilities: { systemPrompt: {} },
          },
          agentInfo: { name: 'pi', title: 'Pi', version: terminalService.version },
          authMethods: [],
        })
      case 'session/new':
        return void open(id, params, false)
      case 'session/load':
        return void open(id, params, true)
      case 'session/prompt':
        if (!session || params.sessionId !== session.sessionId) return fail(id, 'Unknown session.', -32602)
        return void session.prompt(id, params.prompt)
      case 'session/cancel':
        return session?.cancel()
      case 'session/set_config_option':
        if (!session || params.configId !== 'model' || typeof params.value !== 'string')
          return fail(id, 'Unknown configuration option.', -32602)
        return void session.setModel(params.value).then(
          () => reply(id, { configOptions: session!.config() }),
          error => fail(id, (error as Error).message),
        )
      case 'session/close':
        session?.close()
        return reply(id, {})
      default:
        if (id !== undefined) return fail(id, `Method not found: ${String(method)}`, -32601)
    }
  })
  process.stdin.on('end', () => (session ? session.close() : process.exit(0)))
  return new Promise<never>(() => {})
}
