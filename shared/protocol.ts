// Terminal protocol between clients (web, desktop and mobile) and the
// broker. Binary WebSocket frames carry raw terminal bytes; text frames carry
// these JSON messages. See docs/ARCHITECTURE.md → "Terminal protocol".
import { terminalService, type Scrollback } from './terminalService'
import type {
  FileCancel,
  FileCommit,
  FileRead,
  FileWrite,
  ImagePaste,
  ImagePasteDelivery,
  ImageWrite,
  InlineImageRead,
} from './terminalFiles'
import type { SessionFile } from './sessionFiles'
import type { SessionActivity } from './activity'
import type { HarnessId } from './harnesses'
import type { Checkpoint } from '../frontend/types/generated/Checkpoint'

// Clients send ?protocol=<version>. The server accepts only its own version and
// closes others with `outdated`. Only the current protocol is supported;
// a stale terminal page must reload after a breaking server update.
export const protocolVersion = terminalService.protocol
export const maxInputMessage = 64 * 1024
// Interactive input queue. Files use bounded transfer requests on the attachment.
export const maxInputQueue = 2 * 1024 * 1024
export const terminalConnectionPolicy = {
  attachMs: 60_000,
  clientAttachMs: 75_000,
  heartbeatMs: 15_000,
  probeMs: 30_000,
  wakeProbeMs: 5_000,
  retryMaxMs: 30_000,
  stableMs: 30_000,
  outputStallMs: 60_000,
} as const

export type ClientMessage =
  | FileRead
  | InlineImageRead
  | ImageWrite
  | ImagePaste
  | FileWrite
  | FileCommit
  | FileCancel
  | { type: 'file-list'; id: string }
  | { type: 'file-remove'; id: string; file: string }
  | { type: 'ping'; id: string }
  | { type: 'activate'; id: string; token: string }
  | { type: 'acknowledge'; id: string; completionId: string }
  | { type: 'resize'; cols: number; rows: number }
  | { type: 'scrollback'; lines: Scrollback }
  | { type: 'focus'; active: boolean }
  | { type: 'ack'; bytes: number }
  | { type: 'send'; id: string; data: string }
  | { type: 'paste'; id: string; data: string }
  | { type: 'clear'; id: string }
  /** The message box has text: messages from other sessions wait until it is sent or cleared. */
  | { type: 'draft'; active: boolean }
  /** Type the next waiting message in once the agent is idle. */
  | { type: 'deliver-now' }
  /** List waiting messages in delivery order (most imminent first). */
  | { type: 'delivery-list'; id: string }
  /** Cancel one waiting message by key. */
  | { type: 'delivery-delete'; id: string; key: string }

// Only `error` is transient. Other reasons require an explicit user action.
export type CloseReason = 'ended' | 'expired' | 'outdated' | 'unavailable' | 'error'
interface SignalMessage {
  type: string
  payload: unknown
}
export type DeliveryWaitReason = 'manual' | 'busy' | 'draft' | 'typing'

export interface PendingDelivery {
  key: string
  text: string
  forced: boolean
}

export type ServerMessage =
  | {
      type: 'hello'
      resume: string
      session: { id: string; name: string; tool: HarnessId }
      target: { id: string; name: string }
    }
  | { type: 'ready' }
  | { type: 'restore'; checkpoint: Checkpoint }
  | { type: 'geometry'; cols: number; rows: number }
  | { type: 'clear' }
  | { type: 'activity'; activity: SessionActivity }
  /** Messages from other sessions, channels or schedules waiting to be typed in. */
  | { type: 'deliveries'; waiting: number; reason?: DeliveryWaitReason | null }
  | {
      type: 'result'
      id: string
      ok: boolean
      message?: string
      chunk?: string
      size?: number
      mime?: string
      files?: SessionFile[]
      deliveries?: PendingDelivery[]
      delivery?: ImagePasteDelivery
      /** `file-commit`: the stored file and its path on the machine. */
      file?: SessionFile
      path?: string
    }
  | { type: 'signal'; signal: SignalMessage }
  | { type: 'closed'; reason: CloseReason; message: string }

export interface TerminalTicket {
  id: string
  token: string
  expiresAt: string
}
