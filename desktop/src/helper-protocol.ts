import type { HarnessId } from '../../shared/harnesses'
import type { SessionSettings } from '../../shared/model'
import type { ProxyForm } from '../../shared/proxies'
import type { LaunchDraftValues } from '../../shared/sessionSettings'
import type { ImagePasteMode } from '../../shared/terminalFiles'

export type Emit = (event: string, payload?: object) => void

export const errorMessage = (error: unknown) => (error instanceof Error ? error.message : String(error))

export type PaneCommand =
  | { op: 'ack'; pane: number; seq: number }
  | { op: 'input'; pane: number; data: string }
  | { op: 'resize'; pane: number; cols: number; rows: number }
  | { op: 'focus'; pane: number; active: boolean }
  | { op: 'observe'; pane: number }
  | { op: 'resume'; pane: number }
  | { op: 'reconnect'; pane: number }
  | { op: 'close'; pane: number }
  | { op: 'draft'; pane: number; active: boolean }
  | { op: 'submit'; pane: number; text: string }
  | { op: 'clear'; pane: number }
  | { op: 'deliver'; pane: number }
  | { op: 'image'; pane: number; data: string; mime: string; mode: ImagePasteMode }
  | { op: 'files'; pane: number }
  | { op: 'preview'; pane: number; file: unknown }
  | { op: 'inlineImage'; pane: number; id: unknown }
  | { op: 'saveFile'; pane: number; file: unknown; path: string }
  | { op: 'deleteFile'; pane: number; file: unknown }
  /** Remove all the session files the panel showed. */
  | { op: 'deleteFiles'; pane: number; files: unknown[] }
  /** Upload files dropped on the pane to its machine and paste their paths there. */
  | { op: 'upload'; pane: number; files: string[] }
  | { op: 'cancelUpload'; pane: number }

/** A session form as the native app sends it: fields as typed, and its launch draft. */
interface SessionForm {
  name: string
  tool: HarnessId
  rootDir: string
  draft: LaunchDraftValues
}
/** The machine on a server account whose proxies a form manages. */
interface ProxyScope {
  window: number
  origin: string
  accountId: string
  target: string
}
/** Edit session's form: a session form with its conversation and message delivery. */
export type EditForm = SessionForm & { conversation: string; delivery: SessionSettings['delivery'] }

export type HelperCommand =
  | PaneCommand
  | { op: 'answer'; id: number; answer: boolean }
  | { op: 'link'; value: string; window?: number }
  | { op: 'login'; origin: string }
  | { op: 'cancel'; origin: string }
  | { op: 'logout'; origin: string }
  | { op: 'refresh' }
  | { op: 'forget' }
  | { op: 'choose'; value: string; window?: number }
  /** Reopen all tabs from last session: attach the session a saved pane showed, by its
   * `desktopSessionId`. `slot` names the pane in the tab being rebuilt; the answer is
   * `opened` or `reopened` (already open) with that slot, or an `error` carrying it. */
  | { op: 'reopen'; session: string; slot: number; window: number }
  | {
      op: 'openSession'
      window?: number
      sessionId?: string
      origin?: string
      targetId?: string
      hostname?: string
      name?: string
      paneServer?: string
    }
  | {
      op: 'prefs'
      fontSize: number
      sound: boolean
      scrollbackLines: number
      unlimitedScrollback: boolean
      localShell: string | null
    }
  | { op: 'targets'; window: number; origin: string; accountId: string }
  | { op: 'options'; window: number; origin: string; accountId: string; target: string }
  | { op: 'directories'; window: number; id: number; origin: string; accountId: string; target: string; path?: string }
  | {
      op: 'create'
      window: number
      origin: string
      accountId: string
      target: string
      /** `fork`: a new session from the session in that pane, optionally on a new Git branch. */
      form: SessionForm & { createDirectory: boolean; fork?: { pane: number; branch: string } }
    }
  /** Edit session: read the pane's session for the form, save the form (or, from Edit
   * source, its settings as JSON), restart its coding tool. */
  | { op: 'editSession'; pane: number }
  | { op: 'saveSession'; pane: number; form: EditForm; source?: string }
  | { op: 'restartSession'; pane: number }
  /** The command the session's next start runs, with the form as it is now. Answered as
   * `startCommand` with the same `seq`, so a slower answer never replaces a newer one. */
  | {
      op: 'startCommand'
      pane: number
      seq: number
      tool: HarnessId
      conversation: string
      draft: Pick<LaunchDraftValues, 'instructions' | 'model' | 'args'>
    }
  /** Edit source: the form as one JSON document (`sessionSource`), and the document
   * read back into the form (`sessionSourceRead`). */
  | { op: 'sessionSource'; pane: number; form: EditForm }
  | { op: 'readSessionSource'; pane: number; source: string }
  /** A machine's proxies, managed from the session form's Proxy field. Each answers
   * with the machine's list (`proxies`); a save also says which proxy it saved. */
  | ({ op: 'proxies' } & ProxyScope)
  | ({ op: 'saveProxy'; id?: string; form: ProxyForm } & ProxyScope)
  | ({ op: 'removeProxy'; id: string } & ProxyScope)
  | ({ op: 'testProxy'; id: string; name: string } & ProxyScope)
