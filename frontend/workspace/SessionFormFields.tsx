import type { ReactNode } from 'react'
import { Download, LoaderCircle } from 'lucide-react'
import { coreSoftware, type SoftwareId } from '../../shared/model'
import type { ProviderChoice } from '../../shared/providers'
import type { ErrorField } from '../../shared/errors'
import { harnessLabel, type HarnessId } from '../../shared/harnesses'
import type { SessionFormDraft } from '../../shared/sessionTemplate'
import { ToolIcon } from '../ui/ToolIcon'
import { FieldMessage } from '../ui/FieldMessage'
import DirectoryInput, { type DirectorySource } from './DirectoryInput'
import LaunchFields from './LaunchFields'

/** Shared, controlled session configuration fields reused by both New/Fork Session
 * (`SessionDialog`) and Web Template Editing (`TemplateDialog`). */
export default function SessionFormFields({
  mode = 'session',
  draft,
  onChange,
  targetName,
  tools,
  allowAnyTool = false,
  unavailableTools = [],
  settingUpTools = [],
  setupError = null,
  onSetupTool,
  directories,
  proxies = null,
  providers = null,
  showMachineProfiles = true,
  nameAutoFocus = true,
  namePlaceholder,
  directoryPlaceholder,
  afterDirectory,
  launchKey = 0,
  errorFor = () => undefined,
}: {
  mode?: 'session' | 'template'
  draft: SessionFormDraft
  onChange: (next: SessionFormDraft) => void
  /** Machine display name for tool installation prompts. */
  targetName?: string
  tools: readonly HarnessId[]
  /** When true (template editing), offer an "Any tool" option so the template stays tool-agnostic. */
  allowAnyTool?: boolean
  unavailableTools?: readonly HarnessId[]
  settingUpTools?: readonly SoftwareId[]
  setupError?: string | null
  onSetupTool?: (tool: HarnessId) => void
  /** Live directory suggestion source when a machine is selected, or undefined for plain path entry. */
  directories?: DirectorySource
  proxies?: readonly { id: string; name: string }[] | null
  providers?: readonly ProviderChoice[] | null
  showMachineProfiles?: boolean
  nameAutoFocus?: boolean
  namePlaceholder?: string
  directoryPlaceholder?: string
  /** Optional slot rendered immediately after Project directory (e.g. Fork branch input). */
  afterDirectory?: ReactNode
  /** Remounts LaunchFields disclosure state when applying a template or copying settings. */
  launchKey?: string | number
  errorFor?: (field: ErrorField) => string | undefined
}) {
  const isTemplate = mode === 'template'
  const coreSetupRunning = settingUpTools.some(id => coreSoftware.includes(id))
  const installable = onSetupTool ? unavailableTools : []
  const available = isTemplate || Boolean(draft.tool)
  const nameErrorField: ErrorField = isTemplate ? 'sessionName' : 'name'

  const set = (patch: Partial<SessionFormDraft>) => onChange({ ...draft, ...patch })

  return (
    <>
      <label className="field" data-error-field={nameErrorField}>
        <span className="label">
          {isTemplate ? (
            <>
              Session name <span className="muted">(optional)</span>
            </>
          ) : (
            'Name'
          )}
        </span>
        <input
          name="name"
          required={!isTemplate}
          maxLength={isTemplate ? 512 : 256}
          autoFocus={nameAutoFocus}
          placeholder={
            namePlaceholder ??
            (isTemplate ? 'e.g. {{ ticket | upcase }} - {{ name | capitalCase }}' : 'Refactor billing')
          }
          value={draft.name}
          onChange={event => set({ name: event.target.value })}
          aria-invalid={errorFor(nameErrorField) ? true : undefined}
        />
        <FieldMessage text={errorFor(nameErrorField)} />
      </label>

      <fieldset className="field" data-error-field="tool">
        <legend className="label">Coding tool {allowAnyTool && <span className="muted">(optional)</span>}</legend>
        <div className="toggle-group">
          {allowAnyTool && (
            <label className="toggle">
              <input type="radio" name="tool" value="" checked={draft.tool === ''} onChange={() => set({ tool: '' })} />
              Any tool
            </label>
          )}
          {tools.map(value => (
            <label key={value} className="toggle">
              <input
                type="radio"
                name="tool"
                value={value}
                checked={draft.tool === value}
                onChange={() => set({ tool: value })}
              />
              <ToolIcon tool={value} size={15} />
              {harnessLabel(value)}
            </label>
          ))}
        </div>
        <FieldMessage text={errorFor('tool')} />
        {!available && !installable.length && (
          <small className="error">Install a coding tool on this machine first.</small>
        )}
        {installable.length > 0 && onSetupTool && (
          <div className="unavailable-tools">
            <span className="unavailable-tools-label">Not installed on {targetName ?? 'this machine'}</span>
            <div className="unavailable-tools-list">
              {installable.map(id => {
                const installing = settingUpTools.includes(id)
                return (
                  <button
                    key={id}
                    type="button"
                    className="button small unavailable-tool"
                    disabled={installing || coreSetupRunning}
                    onClick={() => {
                      set({ tool: id })
                      onSetupTool(id)
                    }}
                  >
                    {installing ? <LoaderCircle size={13} className="spin" /> : <ToolIcon tool={id} size={13} />}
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

      {directories ? (
        <DirectoryInput
          source={directories}
          value={draft.rootDir}
          onChange={rootDir => set({ rootDir })}
          required={!isTemplate}
          placeholder={
            directoryPlaceholder ?? (isTemplate ? '~/projects/{{ project | kebabCase }}' : '~/projects/my-app')
          }
          helpText={
            isTemplate
              ? 'An absolute or ~/ path. Optional Liquid variables like {{ project | kebabCase }} are supported.'
              : undefined
          }
          error={errorFor('rootDir')}
        />
      ) : (
        <label className="field" data-error-field="rootDir">
          <span className="label">Project directory {isTemplate && <span className="muted">(optional)</span>}</span>
          <input
            name="rootDir"
            required={!isTemplate}
            maxLength={4096}
            spellCheck={false}
            placeholder={directoryPlaceholder ?? '~/projects/{{ project | kebabCase }}'}
            value={draft.rootDir}
            onChange={event => set({ rootDir: event.target.value })}
            aria-invalid={errorFor('rootDir') ? true : undefined}
          />
          <FieldMessage text={errorFor('rootDir')} />
          <small>
            {isTemplate
              ? 'An absolute or ~/ path. Optional Liquid variables like {{ project | kebabCase }} are supported.'
              : 'An absolute or ~/ path on the machine.'}
          </small>
        </label>
      )}

      {afterDirectory}

      <LaunchFields
        key={launchKey}
        mode={mode}
        tool={draft.tool || undefined}
        value={draft.launch}
        onChange={launch => set({ launch })}
        proxies={proxies}
        providers={providers}
        showMachineProfiles={showMachineProfiles}
        errorFor={errorFor}
      />
    </>
  )
}
