import { useId, useState, type FormEvent, type ReactNode } from 'react'
import { Download, LoaderCircle } from 'lucide-react'
import type { ConversationMatch, Session, SessionInput, SoftwareId, Target } from '../../shared/model'
import { harnessLabel, type HarnessId } from '../../shared/harnesses'
import { ToolIcon } from '../ui/ToolIcon'
import { Confirm, Dialog } from '../ui/Dialog'
import type { ApiError } from '../api'
import DirectoryInput, { type DirectorySource } from './DirectoryInput'
import LaunchFields from './LaunchFields'
import {
  forkBranchHint,
  forkDescription,
  forkName,
  launchDraft,
  newSessionInput,
  worktreePath,
} from '../../shared/sessionSettings'

/** An existing session whose settings a new one can start from. */
export interface SettingsSource {
  key: string
  label: string
  session: Pick<Session, 'tool' | 'config'>
}

/** The session a fork starts from, and the names already taken on its machine. */
export interface ForkSource {
  session: Pick<Session, 'id' | 'name' | 'tool' | 'rootDir' | 'config'>
  taken: readonly string[]
}

/** Create a session, link an existing conversation found by Find conversations, or fork
 * a session: New session filled in from it, with a fresh conversation and optionally a
 * new Git branch in its own worktree. Outpost Desktop's form forks the same way. */
export default function SessionDialog({
  target,
  tools,
  unavailableTools = [],
  settingUpTools = [],
  setupError = null,
  onSetupTool,
  conversation,
  directories,
  beforeFields,
  description,
  copyFrom = [],
  fork,
  onSave,
  onClose,
}: {
  target: Pick<Target, 'name'> | null
  tools: HarnessId[]
  unavailableTools?: HarnessId[]
  settingUpTools?: SoftwareId[]
  setupError?: string | null
  onSetupTool?: (tool: HarnessId) => void
  conversation: ConversationMatch | null
  directories: DirectorySource
  beforeFields?: ReactNode
  description?: string
  /** Sessions to offer under Copy settings from. */
  copyFrom?: SettingsSource[]
  fork?: ForkSource
  onSave: (input: SessionInput) => Promise<void>
  onClose: () => void
}) {
  const [selectedTool, setTool] = useState<HarnessId | undefined>(fork?.session.tool)
  const tool = conversation?.tool ?? (selectedTool && tools.includes(selectedTool) ? selectedTool : tools[0])
  const [busy, setBusy] = useState(false),
    [error, setError] = useState('')
  const [launch, setLaunch] = useState(() => launchDraft(fork?.session.config))
  // A fork's directory follows its branch: the source's own, or a worktree beside it,
  // until the user types one.
  const [branch, setBranch] = useState('')
  const [chosenDirectory, setChosenDirectory] = useState<string | null>(null)
  const suggestedDirectory = fork
    ? branch.trim()
      ? worktreePath(fork.session.rootDir, branch)
      : fork.session.rootDir
    : ''
  const directory = chosenDirectory ?? suggestedDirectory
  const branchId = useId()
  const [copied, setCopied] = useState('')
  const copyId = useId()
  const available = target && (conversation ? tools.includes(conversation.tool) : Boolean(tool))
  const setupRunning = settingUpTools.length > 0
  const installable = conversation
    ? !tools.includes(conversation.tool) && onSetupTool
      ? [conversation.tool]
      : []
    : onSetupTool
      ? unavailableTools
      : []

  // A new session's directory is created only once the user confirms it is new.
  const [missingDirectory, setMissingDirectory] = useState<SessionInput | null>(null)

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (busy || !available) return
    const data = new FormData(event.currentTarget)
    setBusy(true)
    setError('')
    let input: SessionInput | null = null
    try {
      if (!tool) throw new Error('Install a coding tool on this machine first.')
      input = newSessionInput(
        {
          tool,
          name: String(data.get('name')).trim(),
          rootDir: fork ? directory : String(data.get('rootDir')),
          ...(conversation ? { conversation: conversation.conversation, storage: conversation.storage } : {}),
          ...(fork ? { fork: { session: fork.session.id, ...(branch.trim() ? { branch: branch.trim() } : {}) } } : {}),
        },
        launch,
      )
      await onSave(input)
    } catch (problem) {
      if (input && !conversation && (problem as ApiError).code === 'directory-missing') {
        setMissingDirectory(input)
        setBusy(false)
        return
      }
      setError((problem as Error).message)
      setBusy(false)
    }
  }

  return (
    <Dialog
      title={conversation ? 'Link a conversation' : fork ? `Fork ${fork.session.name}` : 'New session'}
      busy={busy}
      onClose={onClose}
      description={
        conversation
          ? `Resume this ${harnessLabel(conversation.tool)} conversation as an Outpost session.`
          : fork
            ? forkDescription
            : target
              ? (description ?? `On ${target.name}. It starts when you first connect.`)
              : 'Choose where the session runs.'
      }
      footer={
        <>
          <button className="button" type="button" disabled={busy} onClick={onClose}>
            Cancel
          </button>
          <button className="button primary" form="session-form" disabled={busy || !available}>
            {busy ? 'Creating…' : conversation ? 'Link session' : fork ? 'Fork session' : 'Create session'}
          </button>
        </>
      }
    >
      <form id="session-form" className="form" onSubmit={submit}>
        <fieldset className="session-fields" disabled={busy}>
          {beforeFields}
          {target && (
            <>
              {copyFrom.length > 0 && !fork && (
                <div className="field">
                  <label className="label" htmlFor={copyId}>
                    Copy settings from
                  </label>
                  <select
                    id={copyId}
                    value={copied}
                    onChange={event => {
                      const source = copyFrom.find(item => item.key === event.target.value)
                      setCopied(event.target.value)
                      setLaunch(launchDraft(source?.session.config))
                      if (source && !conversation && tools.includes(source.session.tool)) setTool(source.session.tool)
                    }}
                  >
                    <option value="">Nothing; start empty</option>
                    {copyFrom.map(item => (
                      <option key={item.key} value={item.key}>
                        {item.label}
                      </option>
                    ))}
                  </select>
                  <small>
                    Its instructions, model, mode, MCP servers, arguments and environment
                    {conversation ? '' : ', and its coding tool if this machine has it'}.
                  </small>
                </div>
              )}
              <label className="field">
                <span className="label">Name</span>
                <input
                  name="name"
                  required
                  maxLength={80}
                  autoFocus
                  placeholder="Refactor billing"
                  defaultValue={fork ? forkName(fork.session.name, fork.taken) : undefined}
                />
              </label>
              <fieldset className="field">
                <legend className="label">Coding tool</legend>
                <div className="toggle-group">
                  {(conversation ? [conversation.tool] : tools).map(value => (
                    <label key={value} className="toggle">
                      <input
                        type="radio"
                        name="tool"
                        value={value}
                        checked={tool === value}
                        disabled={Boolean(conversation)}
                        onChange={() => setTool(value)}
                      />
                      <ToolIcon tool={value} size={15} />
                      {harnessLabel(value)}
                    </label>
                  ))}
                </div>
                {!available && !installable.length && (
                  <small className="error">
                    Install {conversation ? harnessLabel(conversation.tool) : 'a coding tool'} on this machine first.
                  </small>
                )}
                {installable.length > 0 && onSetupTool && (
                  <div className="unavailable-tools">
                    <span className="unavailable-tools-label">Not installed on {target.name}</span>
                    <div className="unavailable-tools-list">
                      {installable.map(id => {
                        const installing = settingUpTools.includes(id)
                        return (
                          <button
                            key={id}
                            type="button"
                            className="button small unavailable-tool"
                            disabled={setupRunning}
                            onClick={() => {
                              setTool(id)
                              onSetupTool(id)
                            }}
                          >
                            {installing ? (
                              <LoaderCircle size={13} className="spin" />
                            ) : (
                              <ToolIcon tool={id} size={13} />
                            )}
                            <span>{harnessLabel(id)}</span>
                            <span className="unavailable-tool-action">
                              {installing ? (
                                'Setting up…'
                              ) : (
                                <>
                                  <Download size={12} />
                                  Set up
                                </>
                              )}
                            </span>
                          </button>
                        )
                      })}
                    </div>
                    {setupError && (
                      <small className="error" role="alert">
                        {setupError}
                      </small>
                    )}
                  </div>
                )}
              </fieldset>
              {conversation ? (
                <label className="field">
                  <span className="label">Project directory</span>
                  <input name="rootDir" value={conversation.rootDir} readOnly />
                </label>
              ) : (
                <>
                  {fork ? (
                    <DirectoryInput source={directories} value={directory} onChange={setChosenDirectory} />
                  ) : (
                    <DirectoryInput source={directories} />
                  )}
                  {fork && (
                    <div className="field">
                      <label className="label" htmlFor={branchId}>
                        New Git branch <span className="muted">(optional)</span>
                      </label>
                      <input
                        id={branchId}
                        maxLength={256}
                        spellCheck={false}
                        placeholder="feature/new-login"
                        value={branch}
                        onChange={event => setBranch(event.target.value)}
                      />
                      <small>{forkBranchHint}</small>
                      {chosenDirectory !== null && chosenDirectory !== suggestedDirectory && (
                        <button className="button small" type="button" onClick={() => setChosenDirectory(null)}>
                          Use suggested directory
                        </button>
                      )}
                    </div>
                  )}
                </>
              )}
              <LaunchFields key={copied} tool={tool} value={launch} onChange={setLaunch} />
            </>
          )}
        </fieldset>
        {error && (
          <p className="error" role="alert">
            {error}
          </p>
        )}
      </form>
      {missingDirectory && (
        <Confirm
          title="Create the directory?"
          description={`${missingDirectory.rootDir} doesn’t exist on ${target?.name ?? 'this machine'}. Create it and start the session there?`}
          action="Create directory"
          danger={false}
          onClose={() => setMissingDirectory(null)}
          onConfirm={async () => {
            setBusy(true)
            try {
              await onSave({ ...missingDirectory, createDirectory: true })
            } finally {
              setBusy(false)
            }
          }}
        />
      )}
    </Dialog>
  )
}
