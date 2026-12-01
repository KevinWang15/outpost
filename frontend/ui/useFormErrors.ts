import { useCallback, useState, type FormEvent, type RefObject } from 'react'
import { errorField, type ErrorField } from '../../shared/errors'
import { errorText, useShowError } from './error-context'

/** The field an error named, and what it said. */
export interface MarkedField {
  field: ErrorField
  message: string
}

/** Puts the field into view, opening a collapsed section around it, and focuses it. */
export function focusField(root: HTMLElement | null, field: ErrorField) {
  const holder = root?.querySelector<HTMLElement>(`[data-error-field="${field}"]`)
  if (!holder) return
  for (let details = holder.closest('details'); details; details = details.parentElement?.closest('details') ?? null)
    details.open = true
  const target = holder.matches('input, textarea, select')
    ? holder
    : holder.querySelector<HTMLElement>('input:not([type="hidden"]), textarea, select, button')
  holder.scrollIntoView({ block: 'center' })
  target?.focus({ preventScroll: true })
}

/**
 * How a form reports a failed submit: the error window says what failed. When the error
 * names one field, that field is marked as well, and once the window closes it is put in
 * view and focused; editing it clears the mark. Fields carry `data-error-field`, and the
 * form passes `onInput` so an edit inside a marked field clears it.
 */
export function useFormErrors(form: RefObject<HTMLFormElement | null>) {
  const showError = useShowError()
  const [marked, setMarked] = useState<MarkedField | null>(null)
  const report = useCallback(
    (title: string, error: unknown) => {
      const field = (error as { field?: unknown } | null)?.field
      if (errorField(field)) {
        setMarked({ field, message: errorText(error) })
        showError(title, error, { onClose: () => focusField(form.current, field) })
      } else {
        setMarked(null)
        showError(title, error)
      }
    },
    [form, showError],
  )
  const onInput = (event: FormEvent<HTMLFormElement>) => {
    const field = (event.target as Element).closest?.('[data-error-field]')?.getAttribute('data-error-field')
    if (field && field === marked?.field) setMarked(null)
  }
  /** The message for a marked field, if it is this one. */
  const errorFor = (field: ErrorField) => (marked?.field === field ? marked.message : undefined)
  return { report, onInput, errorFor, marked, clear: () => setMarked(null) }
}
