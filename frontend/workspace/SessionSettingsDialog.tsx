import { useId, useRef, useState, type FormEvent } from 'react'
import { Braces, ListChecks, RotateCcw, X } from 'lucide-react'
import type { Session, SessionSettings, SessionUpdate } from '../../shared/model'
import { providerCompatibilityWarning, providerModelWarning, type ProviderChoice } from '../../shared/providers'
import { FieldError } from '../../shared/errors'
import { harnessIds, harnessLabel, previewStartCommand, supportsTerminal, type HarnessId } from '../../shared/harnesses'
import { Dialog } from '../ui/Dialog'
import { useShowError } from '../ui/error-context'
import { FieldMessage } from '../ui/FieldMessage'
import { useFormErrors } from '../ui/useFormErrors'
import { ToolIcon } from '../ui/ToolIcon'
import DirectoryInput, { type DirectorySource } from './DirectoryInput'
import LaunchFields from './LaunchFields'
import {
  formSettings,
  launchDraft,
  parseOptContextWindow,
  parseOptReasoningEffort,
  parseSource,
  readDraft,
  settingsChange,
} from '../../shared/sessionSettings'

const latestRemembered = (session: Session, tool: HarnessId) => {
  for (let i = session.conversations.length - 1; i >= 0; i--) {
    const item = session.conversations[i]!
    if (item.tool === tool && !item.movedTo) return item.id
  }
  return ''
}

/** Edit any parameter of a session (harness, name, directory, conversation/resume ID,
 * and launch settings). When a running session's startup parameters change, prompts
 * the user to close and restart it immediately. */
export default function SessionSettingsDialog({
  session,
  tools,
  directories,
  proxies = null,
  providers = null,
  onSave,
  onRestart,
  onClose,
}: {
  session: Session
  /** The machine's proxies for the Proxy field, or null while they load. */
  proxies?: readonly { id: string; name: string }[] | null
  /** The machine's 3rd-party providers for the Provider field, or null while they load. */
  providers?: readonly ProviderChoice[] | null
  /** Installed coding tools on the machine (all harnesses shown when omitted). */
  tools?: HarnessId[]
  /** Live directory suggestions on the machine, if available. */
  directories?: DirectorySource
  onSave: (update: SessionUpdate) => Promise<Session>
  /** Close and restart the running session with its updated settings. */
  onRestart: (updated: Session) => Promise<void>
  onClose: () => void
}) {
  const [busy, setBusy] = useState(false)
  const form = useRef<HTMLFormElement>(null)
  const errors = useFormErrors(form)
  const showError = useShowError()
  const [name, setName] = useState(session.name)
  const [tool, setTool] = useState<HarnessId>(session.tool)
  const [rootDir, setRootDir] = useState(session.rootDir)
  const [conversation, setConversation] = useState(session.conversation ?? '')
  const [delivery, setDelivery] = useState(session.delivery)
  const [launch, setLaunch] = useState(() => launchDraft(session.config))
  const [source, setSource] = useState<string | null>(null)
  const [restartPrompt, setRestartPrompt] = useState<Session | null>(null)
  // Remounts the form's fields with what the source said.
  const [generation, setGeneration] = useState(0)
  const datalistId = useId()
  const running = session.driver !== null
  const selectableTools = tools?.length
    ? ([...new Set<HarnessId>([session.tool, ...tools])] as HarnessId[])
    : [...harnessIds]
  const rememberedForTool = [...session.conversations].reverse().filter(item => item.tool === tool)

  const fields = () => ({
    name: name.trim(),
    tool,
    rootDir: rootDir.trim(),
    conversation: conversation.trim() || null,
    delivery,
  })
  const fromForm = (): SessionSettings => ({ ...fields(), ...readDraft(launch) })

  let previewContextWindow: number | null
  try {
    previewContextWindow = parseOptContextWindow(launch.contextWindow)
  } catch {
    previewContextWindow = null
  }

  let previewReasoningEffort: string | null
  try {
    previewReasoningEffort = parseOptReasoningEffort(launch.reasoningEffort)
  } catch {
    previewReasoningEffort = null
  }

  const preview = previewStartCommand(
    tool,
    {
      instructions: launch.instructions.trim() || null,
      model: launch.model.trim() || null,
      contextWindow: previewContextWindow,
      reasoningEffort: previewReasoningEffort,
      args: launch.args,
    },
    conversation.trim() || null,
  )

  function selectTool(next: HarnessId) {
    if (next === tool) return
    setTool(next)
    setConversation(next === session.tool ? (session.conversation ?? '') : latestRemembered(session, next))
  }

  function toggleSource() {
    try {
      if (source === null) return setSource(JSON.stringify(fromForm(), null, 2))
      const settings = parseSource(source)
      setName(settings.name)
      setTool(settings.tool)
      setRootDir(settings.rootDir)
      setConversation(settings.conversation ?? '')
      setDelivery(settings.delivery)
      setLaunch(launchDraft(settings))
      setGeneration(value => value + 1)
      setSource(null)
      errors.clear()
    } catch (problem) {
      // The source stays as typed; the fields the error names are not on screen.
      if (source === null) errors.report('Could not show the settings source', problem)
      else showError('Could not read the settings', problem)
    }
  }

  const chosenProvider = (providers ?? []).find(provider => provider.id === launch.provider)
  const providerProblem = source === null && chosenProvider ? providerCompatibilityWarning(chosenProvider, tool) : null
  const modelProblem =
    source === null && chosenProvider && !providerProblem
      ? providerModelWarning(chosenProvider, tool, launch.model)
      : null

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (busy) return
    errors.clear()
    try {
      if (providerProblem) throw new FieldError(providerProblem, 'provider')
      if (modelProblem) throw new FieldError(modelProblem, 'model')
      const settings = source === null ? formSettings(fields(), launch) : parseSource(source)
      const { update, restart } = settingsChange(session, settings)
      if (!update) {
        onClose()
        return
      }
      setBusy(true)
      const saved = await onSave(update)
      if (running && restart) {
        setRestartPrompt(saved)
        setBusy(false)
        return
      }
      onClose()
    } catch (problem) {
      setBusy(false)
      if (source === null) errors.report('Could not save the session', problem)
      else showError('Could not save the session', problem)
    }
  }

  async function confirmRestart() {
    if (!restartPrompt || busy) return
    setBusy(true)
    try {
      await onRestart(restartPrompt)
      onClose()
    } catch (problem) {
      showError('Could not restart the session', problem)
      setBusy(false)
    }
  }

  if (restartPrompt) {
    const working = ['working', 'waiting'].includes(session.activity.state)
    const nextPreview = previewStartCommand(restartPrompt.tool, restartPrompt.config, restartPrompt.conversation)
    return (
      <Dialog
        title={`Restart ${restartPrompt.name}?`}
        description="Your changes have been saved. This session is still running with its previous settings. Close and restart it now so the changes take effect?"
        busy={busy}
        onClose={onClose}
        footer={
          <>
            <button className="button" type="button" disabled={busy} onClick={onClose}>
              Later
            </button>
            <button className="button primary" type="button" disabled={busy} onClick={() => void confirmRestart()}>
              <RotateCcw size={14} />
              {busy ? 'Restarting…' : 'Close and restart now'}
            </button>
          </>
        }
      >
        <div className="form">
          {working && (
            <p className="warning" role="status">
              This session is working right now; restarting will interrupt the current turn.
            </p>
          )}
          <div className="start-command-preview">
            <span className="label">Next start command</span>
            <code>{nextPreview.command}</code>
            <small>
              {harnessLabel(restartPrompt.tool)} in <code>{restartPrompt.rootDir}</code>
            </small>
          </div>
        </div>
      </Dialog>
    )
  }

  return (
    <Dialog
      title={`Edit ${session.name}`}
      description="Change the coding harness, directory, resume conversation ID, or any launch parameter."
      size={source === null ? 'medium' : 'large'}
      busy={busy}
      onClose={onClose}
      footer={
        <>
          <button className="button push-left" type="button" disabled={busy} onClick={toggleSource}>
            {source === null ? <Braces size={14} /> : <ListChecks size={14} />}
            {source === null ? 'Edit source' : 'Edit as form'}
          </button>
          <button className="button" type="button" disabled={busy} onClick={onClose}>
            Cancel
          </button>
          <button className="button primary" form="session-settings" disabled={busy || Boolean(providerProblem)}>
            {busy ? 'Saving…' : 'Save'}
          </button>
        </>
      }
    >
      <form
        id="session-settings"
        className="form"
        ref={form}
        onInput={errors.onInput}
        onSubmit={event => void submit(event)}
      >
        {source === null ? (
          <fieldset className="session-fields" disabled={busy} key={generation}>
            <label className="field" data-error-field="name">
              <span className="label">Name</span>
              <input
                name="name"
                required
                maxLength={80}
                autoFocus
                value={name}
                onChange={event => setName(event.target.value)}
                aria-invalid={errors.errorFor('name') ? true : undefined}
              />
              <FieldMessage text={errors.errorFor('name')} />
              <small>Yours to choose; it also sets the session’s @handle in chat.</small>
            </label>
            <fieldset className="field" data-error-field="tool">
              <legend className="label">Coding tool</legend>
              <div className="toggle-group">
                {selectableTools.map(value => (
                  <label key={value} className="toggle">
                    <input
                      type="radio"
                      name="tool"
                      value={value}
                      checked={tool === value}
                      onChange={() => selectTool(value)}
                    />
                    <ToolIcon tool={value} size={15} />
                    {harnessLabel(value)}
                  </label>
                ))}
              </div>
              <FieldMessage text={errors.errorFor('tool')} />
              {tool !== session.tool && (
                <small>
                  Switching from {harnessLabel(session.tool)} to {harnessLabel(tool)} preserves earlier{' '}
                  {harnessLabel(session.tool)} conversation IDs on this session.
                </small>
              )}
            </fieldset>
            {directories ? (
              <DirectoryInput
                source={directories}
                value={rootDir}
                onChange={setRootDir}
                error={errors.errorFor('rootDir')}
              />
            ) : (
              <label className="field" data-error-field="rootDir">
                <span className="label">Project directory</span>
                <input
                  name="rootDir"
                  required
                  maxLength={4096}
                  spellCheck={false}
                  value={rootDir}
                  onChange={event => setRootDir(event.target.value)}
                  aria-invalid={errors.errorFor('rootDir') ? true : undefined}
                />
                <FieldMessage text={errors.errorFor('rootDir')} />
                <small>An absolute or ~/ path on the machine.</small>
              </label>
            )}
            <div className="field" data-error-field="conversation">
              <label className="label" htmlFor={`${datalistId}-input`}>
                Resume conversation ID
              </label>
              <div className="conversation-id-row">
                <input
                  id={`${datalistId}-input`}
                  name="conversation"
                  maxLength={128}
                  spellCheck={false}
                  list={rememberedForTool.length ? datalistId : undefined}
                  placeholder="Auto: start a fresh conversation"
                  value={conversation}
                  onChange={event => setConversation(event.target.value)}
                  aria-invalid={errors.errorFor('conversation') ? true : undefined}
                />
                {conversation.trim() && (
                  <button
                    type="button"
                    className="button small"
                    title="Clear to start a fresh conversation on next start"
                    onClick={() => setConversation('')}
                  >
                    <X size={13} />
                    Start fresh
                  </button>
                )}
              </div>
              <FieldMessage text={errors.errorFor('conversation')} />
              {rememberedForTool.length > 0 && (
                <datalist id={datalistId}>
                  {rememberedForTool.map(item => (
                    <option key={item.id} value={item.id} />
                  ))}
                </datalist>
              )}
              <div className="start-command-preview">
                <span className="preview-label">Start command</span>
                <code>{preview.command}</code>
                <small>{preview.note}</small>
              </div>
            </div>
            {supportsTerminal(tool) && (
              <label className="check">
                <input
                  type="checkbox"
                  name="delivery"
                  checked={delivery === 'auto'}
                  onChange={event => setDelivery(event.target.checked ? 'auto' : 'manual')}
                />
                <span>
                  Type messages from other sessions into the terminal
                  <small className="hint">
                    When the agent is idle and you are not typing. Otherwise they wait until you choose Deliver now.
                  </small>
                </span>
              </label>
            )}
            <LaunchFields
              tool={tool}
              value={launch}
              onChange={setLaunch}
              proxies={proxies}
              providers={providers}
              existingConversation={Boolean(conversation.trim())}
              errorFor={errors.errorFor}
            />
          </fieldset>
        ) : (
          <label className="field">
            <span className="label">Settings</span>
            <textarea
              className="source-editor"
              aria-label="Settings source"
              autoFocus
              spellCheck={false}
              disabled={busy}
              value={source}
              onChange={event => setSource(event.target.value)}
            />
            <small>
              JSON with name, tool, rootDir, conversation (or null), delivery ("auto" or "manual"), instructions, model,
              mode, mcpServers, args, env, proxy (or null) and provider (or null).
            </small>
          </label>
        )}
        {running && (
          <p className="hint">
            Changes to harness, directory, conversation ID, or launch settings require closing and restarting the
            running session; you’ll be asked whether to restart right after saving.
          </p>
        )}
      </form>
    </Dialog>
  )
}
