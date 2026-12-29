import { useCallback, useMemo, useRef, useState, type FormEvent } from 'react'
import { ChevronRight } from 'lucide-react'
import type { DirectorySuggestions, Target } from '../../shared/model'
import { harnessIds } from '../../shared/harnesses'
import {
  draftToTemplateFields,
  emptySessionFormDraft,
  extractTemplateVariables,
  previewRenderedTemplateFields,
  templateFieldsToDraft,
  type SessionFormDraft,
  type SessionTemplate,
} from '../../shared/sessionTemplate'
import { Dialog } from '../ui/Dialog'
import { FieldMessage } from '../ui/FieldMessage'
import { useFormErrors } from '../ui/useFormErrors'
import SessionFormFields from './SessionFormFields'
import { useProviders } from './useProviders'
import { useProxies } from './useProxies'
import { useTemplates } from './useTemplates'
import { useWorkspace } from './useWorkspace'

/** Web-only Create / Edit template dialog, built on the shared `SessionFormFields`
 * component so template authoring stays identical to New Session. */
export default function TemplateDialog({
  template = null,
  initialDraft,
  initialTargetId = '',
  targets = [],
  onSaved,
  onClose,
}: {
  /** Existing template to edit, or null when creating a new template. */
  template?: SessionTemplate | null
  /** Optional starting draft when duplicating or creating from existing settings. */
  initialDraft?: SessionFormDraft
  initialTargetId?: string
  /** Available machines (optional preferred machine binding for live paths / proxies / providers). */
  targets?: readonly Pick<Target, 'id' | 'name'>[]
  onSaved: (template: SessionTemplate) => void
  onClose: () => void
}) {
  const { api } = useWorkspace()
  const { create, update } = useTemplates(false)
  const form = useRef<HTMLFormElement>(null)
  const errors = useFormErrors(form)

  const [name, setName] = useState(template?.name ?? '')
  const [description, setDescription] = useState(template?.description ?? '')
  const [targetId, setTargetId] = useState(template?.fields.targetId ?? initialTargetId)
  const [draft, setDraft] = useState<SessionFormDraft>(() =>
    template ? templateFieldsToDraft(template.fields) : (initialDraft ?? emptySessionFormDraft('')),
  )
  const [busy, setBusy] = useState(false)
  const [sampleValues, setSampleValues] = useState<Record<string, string>>({})

  const selectedTarget = targets.find(item => item.id === targetId) ?? null
  const proxies = useProxies(selectedTarget?.id, Boolean(selectedTarget))
  const providers = useProviders(selectedTarget?.id, Boolean(selectedTarget))

  const directories = useCallback(
    (path: string, signal: AbortSignal) =>
      api<DirectorySuggestions>(
        `/targets/${targetId}/directories?path=${encodeURIComponent(path)}`,
        'GET',
        undefined,
        signal,
      ),
    [api, targetId],
  )

  const currentFields = useMemo(() => draftToTemplateFields(draft, targetId || null), [draft, targetId])
  const variables = useMemo(() => extractTemplateVariables(currentFields), [currentFields])
  const previews = useMemo(
    () => (variables.length > 0 ? previewRenderedTemplateFields(currentFields, sampleValues) : []),
    [currentFields, sampleValues, variables.length],
  )

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (busy) return
    setBusy(true)
    errors.clear()
    try {
      const payload = {
        name: name.trim(),
        description: description.trim(),
        fields: currentFields,
      }
      const saved = template ? await update(template.id, payload) : await create(payload)
      onSaved(saved)
    } catch (problem) {
      setBusy(false)
      errors.report(template ? 'Could not save the template' : 'Could not create the template', problem)
    }
  }

  return (
    <Dialog
      title={template ? `Edit "${template.name}"` : 'New template'}
      description="Define reusable session fields. Any text field optionally supports Liquid syntax like {{ name | upcase | truncate: 10 }} or {{ repo | kebabCase }}."
      size="large"
      busy={busy}
      onClose={onClose}
      footer={
        <>
          <button className="button" type="button" disabled={busy} onClick={onClose}>
            Cancel
          </button>
          <button className="button primary" form="template-editor-form" disabled={busy || !name.trim()}>
            {busy ? 'Saving…' : template ? 'Save template' : 'Create template'}
          </button>
        </>
      }
    >
      <form id="template-editor-form" className="form" ref={form} onInput={errors.onInput} onSubmit={submit}>
        <fieldset className="session-fields" disabled={busy}>
          <div className="field-pair">
            <label className="field" data-error-field="name">
              <span className="label">Template name</span>
              <input
                name="templateName"
                required
                maxLength={80}
                autoFocus
                placeholder="e.g. Feature workflow"
                value={name}
                onChange={event => setName(event.target.value)}
                aria-invalid={errors.errorFor('name') ? true : undefined}
              />
              <FieldMessage text={errors.errorFor('name')} />
            </label>
            <label className="field" data-error-field="description">
              <span className="label">
                Description <span className="muted">(optional)</span>
              </span>
              <input
                name="description"
                maxLength={280}
                placeholder="Shown when picking this template"
                value={description}
                onChange={event => setDescription(event.target.value)}
                aria-invalid={errors.errorFor('description') ? true : undefined}
              />
              <FieldMessage text={errors.errorFor('description')} />
            </label>
          </div>

          {targets.length > 0 && (
            <label className="field">
              <span className="label">
                Preferred machine <span className="muted">(optional)</span>
              </span>
              <select
                value={targetId}
                onChange={event => {
                  const next = event.target.value
                  setTargetId(next)
                  if (!next) {
                    setDraft(current => ({
                      ...current,
                      launch: { ...current.launch, proxy: '', provider: '' },
                    }))
                  }
                }}
              >
                <option value="">Any machine</option>
                {targets.map(item => (
                  <option key={item.id} value={item.id}>
                    {item.name}
                  </option>
                ))}
                {targetId && !selectedTarget && <option value={targetId}>A removed machine</option>}
              </select>
              <small>
                Choose a machine to enable live directory suggestions and machine-specific Provider or Proxy bindings.
              </small>
            </label>
          )}

          <div className="template-variables-summary">
            {variables.length > 0 ? (
              <>
                <span className="template-variables-label">Auto-detected variables ({variables.length})</span>
                <div className="template-variables-chips">
                  {variables.map(variable => (
                    <code key={variable} className="chip">
                      {`{{ ${variable} }}`}
                    </code>
                  ))}
                </div>
                <small>Users will be prompted for these values when applying this template.</small>
              </>
            ) : (
              <small>
                No variables detected — static template. Optionally use Liquid expressions like{' '}
                <code>{'{{ name | upcase | truncate: 10 }}'}</code> or <code>{'{{ project | kebabCase }}'}</code> in any
                field below.
              </small>
            )}

            <details className="disclosure template-syntax-details">
              <summary>
                <ChevronRight size={14} />
                Syntax reference{variables.length > 0 ? ' & live preview' : ''}
              </summary>
              <div className="template-syntax-body">
                <p className="hint">
                  <strong>Case filters (change-case):</strong> <code>camelCase</code>, <code>pascalCase</code>,{' '}
                  <code>snakeCase</code>, <code>kebabCase</code>, <code>capitalCase</code>, <code>constantCase</code>,{' '}
                  <code>dotCase</code>, <code>noCase</code>, <code>pascalSnakeCase</code>, <code>pathCase</code>,{' '}
                  <code>sentenceCase</code>, <code>trainCase</code> (and snake_case aliases).
                </p>
                <p className="hint">
                  <strong>Liquid filters:</strong> <code>upcase</code>, <code>downcase</code>, <code>capitalize</code>,{' '}
                  <code>strip</code>, <code>truncate: 10</code>, <code>truncatewords: 5</code>,{' '}
                  <code>{"replace: 'a', 'b'"}</code>, <code>{"remove: 'x'"}</code>, <code>{"prepend: 'pre-'"}</code>,{' '}
                  <code>{"append: '-suf'"}</code>, <code>{"default: 'fallback'"}</code>, <code>slice: 0, 8</code>,{' '}
                  <code>{"split: '/'"}</code>, <code>{"join: '-'"}</code>, <code>first</code>, <code>last</code>,{' '}
                  <code>reverse</code>, <code>size</code>, <code>url_encode</code>, <code>json</code>.
                </p>

                {variables.length > 0 && (
                  <div className="template-test-preview">
                    <div className="template-test-inputs">
                      {variables.map(variable => (
                        <label key={variable} className="field">
                          <span className="label">
                            <code>{`{{ ${variable} }}`}</code>
                          </span>
                          <input
                            spellCheck={false}
                            placeholder={`Sample ${variable}`}
                            value={sampleValues[variable] ?? ''}
                            onChange={event =>
                              setSampleValues(current => ({ ...current, [variable]: event.target.value }))
                            }
                          />
                        </label>
                      ))}
                    </div>
                    {previews.length > 0 && (
                      <div className="template-preview">
                        <span className="template-preview-title">Resolved preview</span>
                        <dl className="template-preview-list">
                          {previews.map(item => (
                            <div key={item.label} className="template-preview-row">
                              <dt>{item.label}</dt>
                              <dd>
                                <code>{item.value || '(empty)'}</code>
                              </dd>
                            </div>
                          ))}
                        </dl>
                      </div>
                    )}
                  </div>
                )}
              </div>
            </details>
          </div>

          <SessionFormFields
            mode="template"
            draft={draft}
            onChange={setDraft}
            tools={harnessIds}
            allowAnyTool
            directories={selectedTarget ? directories : undefined}
            proxies={selectedTarget ? proxies.proxies : null}
            providers={selectedTarget ? providers.providers : null}
            showMachineProfiles={
              Boolean(selectedTarget) || Boolean(draft.launch.proxy) || Boolean(draft.launch.provider)
            }
            nameAutoFocus={false}
            errorFor={errors.errorFor}
          />
        </fieldset>
      </form>
    </Dialog>
  )
}
