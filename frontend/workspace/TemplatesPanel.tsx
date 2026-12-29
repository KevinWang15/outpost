import { useState } from 'react'
import { ChevronDown, Copy, LayoutTemplate, Pencil, Plus, Trash2 } from 'lucide-react'
import type { Target } from '../../shared/model'
import { harnessLabel } from '../../shared/harnesses'
import { templateFieldsToDraft, type SessionTemplate } from '../../shared/sessionTemplate'
import { Confirm, Dialog } from '../ui/Dialog'
import { ToolIcon } from '../ui/ToolIcon'
import { useToast } from '../ui/toast-context'
import TemplateDialog from './TemplateDialog'
import { useTemplates } from './useTemplates'

function templateMeta(template: SessionTemplate, targets: readonly Pick<Target, 'id' | 'name'>[]) {
  const parts: string[] = []
  if (template.description) parts.push(template.description)
  if (template.fields.targetId) {
    const machine = targets.find(item => item.id === template.fields.targetId)
    if (machine) parts.push(`On ${machine.name}`)
  }
  if (template.fields.rootDir) parts.push(template.fields.rootDir)
  return parts.join(' · ')
}

function TemplatesList({
  templates,
  error,
  targets,
  onEdit,
  onDuplicate,
  onDelete,
}: {
  templates: SessionTemplate[] | null
  error: string
  targets: readonly Pick<Target, 'id' | 'name'>[]
  onEdit: (template: SessionTemplate) => void
  onDuplicate: (template: SessionTemplate) => void
  onDelete: (template: SessionTemplate) => void
}) {
  const count = templates?.length ?? 0
  return (
    <>
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}
      <p className="hint">
        Templates pre-fill New session on both the web and Outpost Desktop. Optional Liquid variables like{' '}
        <code>{'{{ name | upcase | truncate: 10 }}'}</code> or <code>{'{{ repo | kebabCase }}'}</code> prompt for values
        when applied.
      </p>
      {count > 0 && (
        <ul>
          {templates!.map(template => {
            const meta = templateMeta(template, targets)
            return (
              <li key={template.id} className="template-row">
                <div className="template-row-main">
                  <div className="template-row-title">
                    <strong>{template.name}</strong>
                    {template.fields.tool && (
                      <span className="chip">
                        <ToolIcon tool={template.fields.tool} size={11} />
                        {harnessLabel(template.fields.tool)}
                      </span>
                    )}
                    {template.variables.length > 0 ? (
                      <span className="chip template-var-chip" title={`Variables: ${template.variables.join(', ')}`}>
                        {template.variables.length === 1
                          ? `1 variable: ${template.variables[0]}`
                          : `${template.variables.length} variables`}
                      </span>
                    ) : (
                      <span className="chip">Static</span>
                    )}
                  </div>
                  {meta && <small>{meta}</small>}
                </div>
                <button
                  type="button"
                  className="icon-button"
                  aria-label={`Edit ${template.name}`}
                  title="Edit template"
                  onClick={() => onEdit(template)}
                >
                  <Pencil size={15} />
                </button>
                <button
                  type="button"
                  className="icon-button"
                  aria-label={`Duplicate ${template.name}`}
                  title="Duplicate template"
                  onClick={() => onDuplicate(template)}
                >
                  <Copy size={15} />
                </button>
                <button
                  type="button"
                  className="icon-button"
                  aria-label={`Delete ${template.name}`}
                  title="Delete template"
                  onClick={() => onDelete(template)}
                >
                  <Trash2 size={15} />
                </button>
              </li>
            )
          })}
        </ul>
      )}
    </>
  )
}

/** Account-wide collapsible Templates card on the Machines page (Web-only editing). */
export default function TemplatesPanel({ targets = [] }: { targets?: readonly Pick<Target, 'id' | 'name'>[] }) {
  const toast = useToast()
  const { templates, error, remove } = useTemplates()
  const [open, setOpen] = useState(() => new URLSearchParams(window.location.search).has('templates'))
  const [editing, setEditing] = useState<
    | { kind: 'new' }
    | { kind: 'edit'; template: SessionTemplate }
    | { kind: 'duplicate'; template: SessionTemplate }
    | null
  >(null)
  const [removing, setRemoving] = useState<SessionTemplate | null>(null)
  const count = templates?.length ?? 0

  return (
    <section className="card software templates-panel" aria-label="Session templates">
      <div className="software-summary">
        <button className="software-toggle" aria-expanded={open} onClick={() => setOpen(!open)}>
          <LayoutTemplate size={16} />
          <strong>Session templates</strong>
          <span>
            {templates === null && !error
              ? 'Loading…'
              : count === 0
                ? 'None · save from New session or add one'
                : count === 1
                  ? '1 template'
                  : `${count} templates`}
          </span>
          <ChevronDown size={15} className="chevron" />
        </button>
        <button
          className="icon-button"
          aria-label="New template"
          title="New template"
          onClick={() => {
            setOpen(true)
            setEditing({ kind: 'new' })
          }}
        >
          <Plus size={15} />
        </button>
      </div>
      {open && (
        <div className="software-details">
          <TemplatesList
            templates={templates}
            error={error}
            targets={targets}
            onEdit={template => setEditing({ kind: 'edit', template })}
            onDuplicate={template => setEditing({ kind: 'duplicate', template })}
            onDelete={setRemoving}
          />
        </div>
      )}

      {editing && (
        <TemplateDialog
          template={editing.kind === 'edit' ? editing.template : null}
          initialDraft={editing.kind === 'duplicate' ? templateFieldsToDraft(editing.template.fields) : undefined}
          initialTargetId={editing.kind === 'duplicate' ? (editing.template.fields.targetId ?? '') : ''}
          targets={targets}
          onSaved={saved => {
            setEditing(null)
            toast(editing.kind === 'edit' ? `Saved template "${saved.name}"` : `Created template "${saved.name}"`)
          }}
          onClose={() => setEditing(null)}
        />
      )}

      {removing && (
        <Confirm
          title={`Delete "${removing.name}"?`}
          description="Existing sessions created from this template are unaffected."
          action="Delete template"
          failure="Could not delete the template"
          onClose={() => setRemoving(null)}
          onConfirm={async () => {
            await remove(removing.id)
            toast(`Deleted template "${removing.name}"`)
          }}
        />
      )}
    </section>
  )
}

/** Modal opened from "Manage templates" inside New Session on Web (Machines or Chat). */
export function ManageTemplatesDialog({
  targets = [],
  onClose,
}: {
  targets?: readonly Pick<Target, 'id' | 'name'>[]
  onClose: () => void
}) {
  const toast = useToast()
  const { templates, error, remove } = useTemplates()
  const [editing, setEditing] = useState<
    | { kind: 'new' }
    | { kind: 'edit'; template: SessionTemplate }
    | { kind: 'duplicate'; template: SessionTemplate }
    | null
  >(null)
  const [removing, setRemoving] = useState<SessionTemplate | null>(null)

  return (
    <>
      <Dialog
        title="Session templates"
        description="Create, edit, or delete reusable session templates."
        size="medium"
        drafts={false}
        onClose={onClose}
        footer={
          <>
            <button className="button push-left" type="button" onClick={() => setEditing({ kind: 'new' })}>
              <Plus size={14} />
              New template
            </button>
            <button className="button primary" type="button" onClick={onClose}>
              Done
            </button>
          </>
        }
      >
        <div className="software-details templates-dialog-list">
          <TemplatesList
            templates={templates}
            error={error}
            targets={targets}
            onEdit={template => setEditing({ kind: 'edit', template })}
            onDuplicate={template => setEditing({ kind: 'duplicate', template })}
            onDelete={setRemoving}
          />
          {templates && templates.length === 0 && (
            <p className="muted">No templates yet. Create one now or use “Save as template” from New session.</p>
          )}
        </div>
      </Dialog>

      {editing && (
        <TemplateDialog
          template={editing.kind === 'edit' ? editing.template : null}
          initialDraft={editing.kind === 'duplicate' ? templateFieldsToDraft(editing.template.fields) : undefined}
          initialTargetId={editing.kind === 'duplicate' ? (editing.template.fields.targetId ?? '') : ''}
          targets={targets}
          onSaved={saved => {
            setEditing(null)
            toast(editing.kind === 'edit' ? `Saved template "${saved.name}"` : `Created template "${saved.name}"`)
          }}
          onClose={() => setEditing(null)}
        />
      )}

      {removing && (
        <Confirm
          title={`Delete "${removing.name}"?`}
          description="Existing sessions created from this template are unaffected."
          action="Delete template"
          failure="Could not delete the template"
          onClose={() => setRemoving(null)}
          onConfirm={async () => {
            await remove(removing.id)
            toast(`Deleted template "${removing.name}"`)
          }}
        />
      )}
    </>
  )
}
