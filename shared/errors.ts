/** Reasons a client can act on, carried with an error from the machine or server to
 * its clients: offer to create a missing directory, or to resend a verification email. */
const errorCodes = ['directory-missing', 'email-not-verified'] as const
export type ErrorCode = (typeof errorCodes)[number]
const errorCode = (value: unknown): value is ErrorCode => (errorCodes as readonly unknown[]).includes(value)

/** The session form fields an error can name, so a client marks the one to fix. */
const errorFields = [
  'name',
  'description',
  'sessionName',
  'tool',
  'rootDir',
  'conversation',
  'branch',
  'instructions',
  'model',
  'contextWindow',
  'reasoningEffort',
  'mode',
  'mcpServers',
  'args',
  'env',
  'proxy',
  'provider',
] as const
export type ErrorField = (typeof errorFields)[number]
export const errorField = (value: unknown): value is ErrorField => (errorFields as readonly unknown[]).includes(value)

/** What an error tells a client beyond its message. Every hop carries both. */
export interface ErrorDetails {
  code?: ErrorCode
  field?: ErrorField
}

/** The details of any error or error payload, keeping only values clients know. */
export function errorDetails(error: unknown): ErrorDetails {
  const { code, field } = (error && typeof error === 'object' ? error : {}) as { code?: unknown; field?: unknown }
  return { ...(errorCode(code) ? { code } : {}), ...(errorField(field) ? { field } : {}) }
}

/** A problem with one field of a form, found before anything was sent. */
export class FieldError extends Error {
  constructor(
    message: string,
    readonly field?: ErrorField,
  ) {
    super(message)
  }
}
