// The node protocol: everything between the Outpost server and one machine,
// over the single connection the server keeps to it (docs/ARCHITECTURE.md,
// "Machines"). Frames are length-prefixed, as everywhere in Outpost:
//   C  control message (JSON)
//   D  stream data: a 4-byte stream number, then bytes

import type { Scrollback } from './terminalService'
import type { ActivityState } from './activity'
import type { SessionFile } from './sessionFiles'

export const machineProtocol = 8
export interface OutboundEnrollmentReply {
  targetId: string
  socket: string
}
/** Printed by the node before its first frame; login shells may print before it. */
export const nodeMagic = '\0OUTPOST-NODE-1\0'
/** Bytes a stream may send before the receiver grants more. */
export const streamWindow = 4 * 1024 * 1024

export type StreamKind = 'terminal' | 'chat' | 'file-read' | 'file-receive'

/** Durable receipt for a prompt queued in a native terminal. */
export interface TerminalDelivery {
  key: string
  state: 'waiting' | 'typed' | 'done' | 'failed'
  reply: string | null
  error: string | null
  files: SessionFile[]
}

export interface RemoteError {
  message: string
  status: number
  code?: RemoteErrorCode
}

/** Reasons a client can act on, carried with a machine's error to the server and its clients. */
export const remoteErrorCodes = ['directory-missing'] as const
export type RemoteErrorCode = (typeof remoteErrorCodes)[number]
export const remoteErrorCode = (value: unknown): value is RemoteErrorCode =>
  (remoteErrorCodes as readonly unknown[]).includes(value)

export type MachineMessage =
  /** node → server, once, before anything else. */
  | { type: 'hello'; version: string; protocol: number; pid: number }
  | { type: 'call'; id: string; op: string; args: unknown }
  | { type: 'result'; id: string; ok: true; data: unknown }
  | { type: 'result'; id: string; ok: false; error: RemoteError }
  /** server → node: open a stream; the node answers `opened` or `close`. */
  | { type: 'open'; stream: number; kind: StreamKind; args: unknown }
  | { type: 'opened'; stream: number; data: unknown }
  /** Either side ends a stream. A receiver's final answer travels with it. */
  | { type: 'close'; stream: number; error?: RemoteError; data?: unknown }
  | { type: 'credit'; stream: number; bytes: number }
  /** node → server: the machine's event log grew; read it with the `events` call. */
  | { type: 'events' }

/** What sessions' drivers did on a machine, from its event log (machine/events.ts). */
export type MachineEvent =
  | {
      type: 'activity'
      at: string
      session: string
      state: ActivityState
      previous: ActivityState | null
      detail: string | null
    }
  | { type: 'started'; at: string; session: string; driver: 'terminal' | 'chat' }
  /** The session's coding tool moved to another conversation (docs/CONVERSATIONS.md). */
  | {
      type: 'conversation'
      at: string
      session: string
      driver: 'terminal' | 'chat'
      conversation: string
      previous: string | null
    }
  /** `code` is the tool's exit status; null when Outpost stopped it. */
  | { type: 'exited'; at: string; session: string; driver: 'terminal' | 'chat'; code: number | null }
/** Events after a cursor; `cursor` continues from the last one returned. */
export interface MachineEvents {
  events: MachineEvent[]
  cursor: string
  more: boolean
}

/** An Outpost MCP tool call an agent made on this machine, answered by the server.
 * `session` is null for standalone SSH-wrapped agents (restricted to account/machine read tools). */
export interface AgentCall {
  session: string | null
  tool: string
  arguments: Record<string, unknown>
}

export interface TerminalStreamArgs {
  /** Desktop can request retention. Other viewers restore the default window. */
  scrollback?: Scrollback
  session: string
  cols: number
  rows: number
  start: boolean
}
export interface ChatStreamArgs {
  session: string
  start: boolean
}
export interface FileReadArgs {
  session: string
  file: string
}
export interface FileReceiveArgs {
  session: string
  name: string
  size: number
}
