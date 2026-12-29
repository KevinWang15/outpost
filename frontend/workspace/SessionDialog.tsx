import { useId, useRef, useState, type FormEvent, type ReactNode } from 'react'
import { BookmarkPlus, LayoutTemplate } from 'lucide-react'
import type { Session, SessionInput, SoftwareId, Target } from '../../shared/model'
import { providerCompatibilityWarning, providerModelWarning, type ProviderChoice } from '../../shared/providers'
import { FieldError } from '../../shared/errors'
import { harnessLabel, type HarnessId } from '../../shared/harnesses'
import {
  applyRenderedTemplateToDraft,
  draftToTemplateFields,
  type SessionFormDraft,
  type SessionTemplate,
  type SessionTemplateFields,
} from '../../shared/sessionTemplate'
import { Confirm, Dialog } from '../ui/Dialog'
import { useFormErrors } from '../ui/useFormErrors'
import { FieldMessage } from '../ui/FieldMessage'
import { useToast } from '../ui/toast-context'
import type { ApiError } from '../api'
import type { DirectorySource } from './DirectoryInput'
import SaveTemplateDialog from './SaveTemplateDialog'
import SessionFormFields from './SessionFormFields'
import { ManageTemplatesDialog } from './TemplatesPanel'
import TemplateVariablesDialog from './TemplateVariablesDialog'
import { useTemplates } from './useTemplates'
import {
  forkBranchHint,
  forkDescription,
  forkName,
  launchDraft,
  newSessionInput,
  worktreePath,
} from '../../shared/sessionSettings'

/** An existing session whose settings a new one can start from. */
interface SettingsSource {
  key: string
  label: string
  session: Pick<Session, 'tool' | 'config'>
}

/** The session a fork starts from, and the names already taken on its machine. */
interface ForkSource {
  session: Pick<Session, 'id' | 'name' | 'tool' | 'rootDir' | 'config'>
  taken: readonly string[]
}

/** Create a session, or fork one: New session filled in from it, with a fresh
 * conversation and optionally a new Git branch in its own worktree. Outpost
 * Desktop's form forks the same way. */
export default function SessionDialog({
  target,
  targets,
  onSelectTarget,
  tools,
  unavailableTools = [],
  settingUpTools = [],
  setupError = null,
  onSetupTool,
  directories,
  beforeFields,
  description,
  copyFrom = [],
  fork,
  proxies = null,
  providers = null,
  onSave,
  onClose,
}: {
  target: Pick<Target, 'id' | 'name'> | null
  /** Optional machine list for Manage templates and preferred-machine switching (e.g. in Chat). */
  targets?: readonly Pick<Target, 'id' | 'name'>[]
  /** Called when a chosen template specifies a preferred machine that the caller can switch to. */
  onSelectTarget?: (targetId: string) => void
  tools: HarnessId[]
  unavailableTools?: HarnessId[]
  settingUpTools?: SoftwareId[]
  setupError?: string | null
  onSetupTool?: (tool: HarnessId) => void
  directories: DirectorySource
  beforeFields?: ReactNode
  description?: string
  /** Sessions to offer under Copy settings from. */
  copyFrom?: SettingsSource[]
  fork?: ForkSource
  /** The machine's proxies for the Proxy field, or null while they load. */
  proxies?: readonly { id: string; name: string }[] | null
  /** The machine's 3rd-party providers for the Provider field, or null while they load. */
  providers?: readonly ProviderChoice[] | null
  onSave: (input: SessionInput) => Promise<void>
  onClose: () => void
}) {
  const toast = useToast()
  const { templates } = useTemplates(!fork)
  const [draft, setDraft] = useState<SessionFormDraft>(() => ({
    name: fork ? forkName(fork.session.name, fork.taken) : '',
    tool: fork?.session.tool ?? '',
    rootDir: '',
    launch: launchDraft(fork?.session.config),
  }))
  const effectiveTool: HarnessId | undefined = draft.tool && tools.includes(draft.tool) ? draft.tool : tools[0]
  const [busy, setBusy] = useState(false)
  const form = useRef<HTMLFormElement>(null)
  const errors = useFormErrors(form)
  const failure = fork ? 'Could not fork the session' : 'Could not create the session'

  // A fork's directory follows its branch: the source's own, or a worktree beside it,
  // until the user types one.
  const [branch, setBranch] = useState('')
  const [chosenDirectory, setChosenDirectory] = useState<string | null>(null)
  const suggestedDirectory = fork
    ? branch.trim()
      ? worktreePath(fork.session.rootDir, branch)
      : fork.session.rootDir
    : ''
  const effectiveDraft: SessionFormDraft = {
    ...draft,
    tool: effectiveTool ?? '',
    rootDir: fork ? (chosenDirectory ?? suggestedDirectory) : draft.rootDir,
  }

  const branchId = useId()
  const [copied, setCopied] = useState('')
  const copyId = useId()
  const templateId = useId()
  const [appliedTemplate, setAppliedTemplate] = useState<{ name: string; warnings: string[] } | null>(null)
  const [launchKey, setLaunchKey] = useState(0)
  const [pendingTemplate, setPendingTemplate] = useState<SessionTemplate | null>(null)
  const [savingTemplate, setSavingTemplate] = useState(false)
  const [managingTemplates, setManagingTemplates] = useState(false)

  const chosenProvider = (providers ?? []).find(provider => provider.id === effectiveDraft.launch.provider)
  const providerProblem =
    chosenProvider && effectiveTool ? providerCompatibilityWarning(chosenProvider, effectiveTool) : null
  const modelProblem =
    chosenProvider && effectiveTool && !providerProblem
      ? providerModelWarning(chosenProvider, effectiveTool, effectiveDraft.launch.model)
      : null
  const available = target && Boolean(effectiveTool)

  // A new session's directory is created only once the user confirms it is new.
  const [missingDirectory, setMissingDirectory] = useState<SessionInput | null>(null)

  function applyRenderedTemplate(template: SessionTemplate, rendered: SessionTemplateFields) {
    if (rendered.targetId && onSelectTarget && targets?.some(item => item.id === rendered.targetId)) {
      onSelectTarget(rendered.targetId)
    }
    const { draft: nextDraft, warnings } = applyRenderedTemplateToDraft(effectiveDraft, rendered, {
      availableTools: tools.length > 0 ? tools : undefined,
      availableProxyIds: proxies ? proxies.map(item => item.id) : null,
      availableProviderIds: providers ? providers.map(item => item.id) : null,
    })
    setDraft(nextDraft)
    setCopied('')
    setLaunchKey(value => value + 1)
    setAppliedTemplate({ name: template.name, warnings })
    errors.clear()
  }

  function pickTemplate(selectedId: string) {
    if (!selectedId) return
    const template = (templates ?? []).find(item => item.id === selectedId)
    if (!template) return
    if (template.variables.length > 0) {
      setPendingTemplate(template)
    } else {
      applyRenderedTemplate(template, template.fields)
    }
  }

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (busy || !available) return
    setBusy(true)
    errors.clear()
    let input: SessionInput | null = null
    try {
      if (!effectiveTool) throw new Error('Install a coding tool on this machine first.')
      if (providerProblem) throw new FieldError(providerProblem, 'provider')
      if (modelProblem) throw new FieldError(modelProblem, 'model')
      input = newSessionInput(
        {
          tool: effectiveTool,
          name: effectiveDraft.name.trim(),
          rootDir: effectiveDraft.rootDir,
          ...(fork ? { fork: { session: fork.session.id, ...(branch.trim() ? { branch: branch.trim() } : {}) } } : {}),
        },
        effectiveDraft.launch,
      )
      await onSave(input)
    } catch (problem) {
      setBusy(false)
      if (input && (problem as ApiError).code === 'directory-missing') setMissingDirectory(input)
      else errors.report(failure, problem)
    }
  }

  const targetChoices = targets ?? (target ? [target] : [])

  return (
    <Dialog
      title={fork ? `Fork ${fork.session.name}` : 'New session'}
      busy={busy}
      onClose={onClose}
      description={
        fork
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
          <button
            className="button primary"
            form="session-form"
            disabled={busy || !available || Boolean(providerProblem)}
          >
            {busy ? 'Creating…' : fork ? 'Fork session' : 'Create session'}
          </button>
          {!fork && (
            <button
              className="link template-save-link"
              type="button"
              disabled={busy}
              onClick={() => setSavingTemplate(true)}
            >
              <BookmarkPlus size={13} />
              Save as template
            </button>
          )}
        </>
      }
    >
      <form id="session-form" className="form" ref={form} onInput={errors.onInput} onSubmit={submit}>
        <fieldset className="session-fields" disabled={busy}>
          {!fork && (
            <div className="field template-picker-field">
              <div className="template-picker-header">
                <label className="label template-picker-label" htmlFor={templateId}>
                  <LayoutTemplate size={14} />
                  Use a template
                </label>
                <button type="button" className="link template-manage-link" onClick={() => setManagingTemplates(true)}>
                  Manage templates
                </button>
              </div>
              <select
                id={templateId}
                value=""
                disabled={templates === null}
                onChange={event => pickTemplate(event.target.value)}
              >
                <option value="">
                  {templates === null
                    ? 'Loading templates…'
                    : templates.length === 0
                      ? 'No saved templates yet'
                      : appliedTemplate
                        ? `Applied: ${appliedTemplate.name} (pick another…)`
                        : 'Choose a template…'}
                </option>
                {(templates ?? []).map(item => {
                  const toolSuffix = item.fields.tool ? ` · ${harnessLabel(item.fields.tool)}` : ''
                  const varsSuffix =
                    item.variables.length > 0
                      ? ` (${item.variables.length} ${item.variables.length === 1 ? 'var' : 'vars'})`
                      : ''
                  return (
                    <option key={item.id} value={item.id}>
                      {item.name}
                      {toolSuffix}
                      {varsSuffix}
                    </option>
                  )
                })}
              </select>
              {appliedTemplate && appliedTemplate.warnings.length > 0 && (
                <small className="warning">{appliedTemplate.warnings.join(' ')}</small>
              )}
            </div>
          )}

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
                      setAppliedTemplate(null)
                      setDraft(current => ({
                        ...current,
                        tool: source && tools.includes(source.session.tool) ? source.session.tool : current.tool,
                        launch: launchDraft(source?.session.config),
                      }))
                      setLaunchKey(value => value + 1)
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
                    Its instructions, model, max context window, reasoning effort, mode, MCP servers, arguments and
                    environment, and its coding tool if this machine has it.
                  </small>
                </div>
              )}

              <SessionFormFields
                mode="session"
                draft={effectiveDraft}
                onChange={next => {
                  if (fork && next.rootDir !== effectiveDraft.rootDir) {
                    setChosenDirectory(next.rootDir)
                  }
                  setDraft(next)
                }}
                targetName={target.name}
                tools={tools}
                unavailableTools={unavailableTools}
                settingUpTools={settingUpTools}
                setupError={setupError}
                onSetupTool={onSetupTool}
                directories={directories}
                proxies={proxies}
                providers={providers}
                launchKey={launchKey}
                errorFor={errors.errorFor}
                afterDirectory={
                  fork && (
                    <div className="field" data-error-field="branch">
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
                        aria-invalid={errors.errorFor('branch') ? true : undefined}
                      />
                      <FieldMessage text={errors.errorFor('branch')} />
                      <small>{forkBranchHint}</small>
                      {chosenDirectory !== null && chosenDirectory !== suggestedDirectory && (
                        <button className="button small" type="button" onClick={() => setChosenDirectory(null)}>
                          Use suggested directory
                        </button>
                      )}
                    </div>
                  )
                }
              />
            </>
          )}
        </fieldset>
      </form>

      {pendingTemplate && (
        <TemplateVariablesDialog
          template={pendingTemplate}
          onApply={rendered => {
            const tpl = pendingTemplate
            setPendingTemplate(null)
            applyRenderedTemplate(tpl, rendered)
          }}
          onClose={() => setPendingTemplate(null)}
        />
      )}

      {savingTemplate && (
        <SaveTemplateDialog
          fields={draftToTemplateFields(effectiveDraft, target?.id ?? null)}
          onSaved={saved => {
            setSavingTemplate(false)
            toast(`Saved template "${saved.name}"`)
          }}
          onClose={() => setSavingTemplate(false)}
        />
      )}

      {managingTemplates && (
        <ManageTemplatesDialog targets={targetChoices} onClose={() => setManagingTemplates(false)} />
      )}

      {missingDirectory && (
        <Confirm
          title="Create the directory?"
          description={`${missingDirectory.rootDir} doesn’t exist on ${target?.name ?? 'this machine'}. Create it and start the session there?`}
          action="Create directory"
          failure={failure}
          danger={false}
          onClose={() => setMissingDirectory(null)}
          onConfirm={async () => {
            setBusy(true)
            try {
              await onSave({ ...missingDirectory, createDirectory: true })
            } catch (problem) {
              // A field to fix: back to the form, with the field marked.
              if (!(problem as ApiError).field) throw problem
              setMissingDirectory(null)
              errors.report(failure, problem)
            } finally {
              setBusy(false)
            }
          }}
        />
      )}
    </Dialog>
  )
}
