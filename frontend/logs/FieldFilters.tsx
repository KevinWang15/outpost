import { useState, type FormEvent } from 'react'
import { ListFilter, Plus, X } from 'lucide-react'
import { Dialog } from '../ui/Dialog'
import { fieldPairs, groupFields, type LogFilters } from './filters'

export default function FieldFilters({
  fields,
  onChange,
}: {
  fields: LogFilters['fields']
  onChange: (fields: LogFilters['fields']) => void
}) {
  const pairs = fieldPairs(fields)
  const [editIndex, setEditIndex] = useState<number | null>(null)
  const original = editIndex === null ? undefined : pairs[editIndex]

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (editIndex === null) return
    const data = new FormData(event.currentTarget)
    const next = [...pairs]
    next[editIndex] = [String(data.get('key')), String(data.get('value'))]
    onChange(groupFields(next))
    setEditIndex(null)
  }

  return (
    <section className="log-field-filters" aria-label="Field filters">
      <span className="log-filter-label">
        <ListFilter size={15} aria-hidden="true" /> Field filters
      </span>
      {pairs.map(([key, value], index) => {
        const label = `${key} = ${value || '""'}`
        return (
          <span className="log-filter-pair" key={JSON.stringify([key, value])}>
            <button aria-label={`Edit ${label}`} title={`Edit ${label}`} onClick={() => setEditIndex(index)}>
              <strong>{key}</strong>
              <span aria-hidden="true">=</span>
              <span>{value || '""'}</span>
            </button>
            <button
              aria-label={`Remove ${label}`}
              title={`Remove ${label}`}
              onClick={() => onChange(groupFields(pairs.filter((_, i) => i !== index)))}
            >
              <X size={13} />
            </button>
          </span>
        )
      })}
      <button className="button small" onClick={() => setEditIndex(pairs.length)}>
        <Plus size={14} /> Add filter
      </button>
      {editIndex !== null && (
        <Dialog
          size="small"
          title={original ? 'Edit field filter' : 'Add field filter'}
          onClose={() => setEditIndex(null)}
          footer={
            <>
              <button className="button" onClick={() => setEditIndex(null)}>
                Cancel
              </button>
              <button className="button primary" form="log-field-form">
                Apply filter
              </button>
            </>
          }
        >
          <form id="log-field-form" className="form" onSubmit={submit}>
            <label className="field">
              <span className="label">Key</span>
              <input name="key" required maxLength={64} autoFocus defaultValue={original?.[0]} placeholder="machine" />
            </label>
            <div className="field">
              <label className="label" htmlFor="log-field-value">
                Value
              </label>
              <textarea id="log-field-value" name="value" rows={2} maxLength={256} defaultValue={original?.[1]} />
            </div>
          </form>
        </Dialog>
      )}
    </section>
  )
}
