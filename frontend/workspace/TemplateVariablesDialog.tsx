import { useState, type FormEvent } from 'react'
import {
  previewRenderedTemplateFields,
  renderTemplateFields,
  type SessionTemplate,
  type SessionTemplateFields,
} from '../../shared/sessionTemplate'
import { Dialog } from '../ui/Dialog'

/** Prompts for each auto-detected Liquid variable in a template, showing a live
 * resolved preview before filling the New Session form. */
export default function TemplateVariablesDialog({
  template,
  onApply,
  onClose,
}: {
  template: SessionTemplate
  onApply: (rendered: SessionTemplateFields) => void
  onClose: () => void
}) {
  const [values, setValues] = useState<Record<string, string>>(() =>
    Object.fromEntries(template.variables.map(name => [name, ''])),
  )
  const previews = previewRenderedTemplateFields(template.fields, values)

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    onApply(renderTemplateFields(template.fields, values))
  }

  return (
    <Dialog
      title={`Use "${template.name}"`}
      description={
        template.description ||
        `Fill in ${template.variables.length === 1 ? 'the variable' : `the ${template.variables.length} variables`} for this template.`
      }
      size="medium"
      drafts={false}
      onClose={onClose}
      footer={
        <>
          <button className="button" type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="button primary" form="template-variables-form">
            Apply template
          </button>
        </>
      }
    >
      <form id="template-variables-form" className="form" onSubmit={submit}>
        {template.variables.map((variable, index) => (
          <label key={variable} className="field">
            <span className="label">
              <code>{`{{ ${variable} }}`}</code>
            </span>
            <input
              autoFocus={index === 0}
              spellCheck={false}
              placeholder={`Value for ${variable}`}
              value={values[variable] ?? ''}
              onChange={event => setValues(current => ({ ...current, [variable]: event.target.value }))}
            />
          </label>
        ))}

        {previews.length > 0 && (
          <div className="template-preview">
            <span className="template-preview-title">Preview</span>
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
      </form>
    </Dialog>
  )
}
