// What `read_session` shows an agent of another session's conversation: its
// latest turns, as plain text, within a size an agent can take in.
import { promptHeaderPattern, type Transcript, type TurnView } from '../../shared/chatTranscript'

const promptChars = 2000
const replyChars = 4000
/** The latest tool calls a turn lists, and the length of each title. */
const toolCount = 10
const toolChars = 120

const start = (text: string, limit: number) => (text.length > limit ? `${text.slice(0, limit)}…` : text)
const end = (text: string, limit: number) => (text.length > limit ? `…${text.slice(-limit)}` : text)

export interface TurnDigest {
  /** `history`: replayed from the coding tool's own transcript. */
  status: TurnView['status']
  from: string
  prompt: string
  /** The turn's last message; for a running turn, the latest one so far. */
  reply: string
  /** How many tool calls the turn made. */
  steps: number
  /** The latest of them, by title, oldest first. */
  tools: string[]
  /** A running turn's latest tool call. */
  doing?: string
  /** An approval the turn waits for. */
  waitingFor?: string
  error?: string
  startedAt: string | null
  endedAt: string | null
}

function digestTurn(turn: TurnView): TurnDigest {
  const prompt = turn.prompt
    .flatMap(block =>
      block.type === 'text' ? [block.text] : block.type === 'resource_link' ? [`[${block.name}]`] : [],
    )
    .join('')
    .replace(promptHeaderPattern, '')
    .trim()
  const texts = turn.items.flatMap(item => (item.type === 'text' && item.text.trim() ? [item.text.trim()] : []))
  const tools = turn.items.flatMap(item => (item.type === 'tool' ? [item] : []))
  const asking = turn.items.find(item => item.type === 'permission' && !item.resolved)
  const latest = tools.at(-1)
  return {
    status: turn.status,
    from: turn.label ?? 'the user',
    prompt: start(prompt, promptChars),
    reply: end(texts.at(-1) ?? '', replyChars),
    steps: tools.length,
    tools: tools.slice(-toolCount).map(tool => start(tool.title, toolChars)),
    ...(turn.status === 'running' && latest ? { doing: `${latest.title} (${latest.status})` } : {}),
    ...(asking?.type === 'permission' ? { waitingFor: `approval: ${asking.toolCall.title ?? 'a tool call'}` } : {}),
    ...(turn.error ? { error: turn.error } : {}),
    startedAt: turn.startedAt,
    endedAt: turn.endedAt,
  }
}

/** The latest `count` turns, oldest first, and how many wait to run. */
export function digest(view: Transcript, count: number) {
  const shown = view.turns.filter(turn => turn.status !== 'queued' && turn.status !== 'removed')
  return {
    turns: shown.slice(-count).map(digestTurn),
    earlier: Math.max(0, shown.length - count),
    queued: view.queue.length,
  }
}
