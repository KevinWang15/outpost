import { createContext, useContext } from 'react'

export interface ShowErrorOptions {
  /** Runs once the window has closed, e.g. to focus the field the error is about. */
  onClose?: () => void
}
/** Opens the error window: what failed as its title, and the error's message. */
export type ShowError = (title: string, error: unknown, options?: ShowErrorOptions) => void

export const ErrorContext = createContext<ShowError>(() => {})
export const useShowError = () => useContext(ErrorContext)

/** An error's message for people, whatever was thrown. */
export function errorText(error: unknown) {
  const message = error instanceof Error ? error.message : typeof error === 'string' ? error : ''
  return message.trim() || 'Something went wrong. Try again.'
}
