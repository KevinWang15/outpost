import { useRef, useState, type FormEvent } from 'react'
import {
  extractTemplateVariables,
  type SessionTemplate,
  type SessionTemplateFields,
} from '../../shared/sessionTemplate'
import { Dialog } from '../ui/Dialog'
import { FieldMessage } from '../ui/FieldMessage'
import { useFormErrors } from '../ui/useFormErrors'
import { useTemplates } from './useTemplates'

/** Compact modal opened from "Save as template" in New Session. Captures the template
 * name & optional description and previews auto-detected Liquid variables before saving. */
export default function SaveTemplateDialog({
  fields,
  onSaved,
  onClose,
}: {
  fields: SessionTemplateFields
  onSaved: (template: SessionTemplate) => void
  onClose: () => void
}) {
  const { create } = useTemplates(false)
  const form = useRef<HTMLFormElement>(null)
  const errors = useFormErrors(form)
  const initialName =
    fields.sessionName && !fields.sessionName.includes('{{') && fields.sessionName.length <= 80
      ? fields.sessionName
      : ''
  const [name, setName] = useState(initialName)
  const [description, setDescription] = useState('')
  const [busy, setBusy] = useState(false)
  const variables = extractTemplateVariables(fields)

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (busy) return
    setBusy(true)
    errors.clear()
    try {
      const saved = await create({ name: name.trim(), description: description.trim(), fields })
      onSaved(saved)
    } catch (problem) {
      setBusy(false)
      errors.report('Could not save the template', problem)
    }
  }

  return (
    <Dialog
      title="Save as template"
      description="Reuse these session settings in one click on the web and in Outpost Desktop."
      size="small"
      busy={busy}
      onClose={onClose}
      footer={
        <>
          <button className="button" type="button" disabled={busy} onClick={onClose}>
            Cancel
          </button>
          <button className="button primary" form="save-template-form" disabled={busy || !name.trim()}>
            {busy ? 'Saving…' : 'Save template'}
          </button>
        </>
      }
    >
      <form id="save-template-form" className="form" ref={form} onInput={errors.onInput} onSubmit={submit}>
        <label className="field" data-error-field="name">
          <span className="label">Template name</span>
          <input
            name="name"
            required
            maxLength={80}
            autoFocus
            placeholder="e.g. Feature branch workflow"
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
            placeholder="Short note shown when choosing a template"
            value={description}
            onChange={event => setDescription(event.target.value)}
            aria-invalid={errors.errorFor('description') ? true : undefined}
          />
          <FieldMessage text={errors.errorFor('description')} />
        </label>

        <div className="template-variables-summary">
          {variables.length > 0 ? (
            <>
              <span className="template-variables-label">Detected variables ({variables.length})</span>
              <div className="template-variables-chips">
                {variables.map(variable => (
                  <code key={variable} className="chip">
                    {`{{ ${variable} }}`}
                  </code>
                ))}
              </div>
              <small>When using this template, Outpost will prompt for these values automatically.</small>
            </>
          ) : (
            <small>
              No template variables detected — this will save as a static template. You can optionally add{' '}
              <code>{'{{ name | kebabCase }}'}</code> placeholders in any field when editing templates on the web.
            </small>
          )}
        </div>
      </form>
    </Dialog>
  )
}
