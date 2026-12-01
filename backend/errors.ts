import type { ErrorDetails, ErrorField, ErrorCode } from '../shared/errors'
export class AppError extends Error {
  /** A reason clients act on, e.g. `directory-missing`. */
  code?: ErrorCode
  /** The form field the error is about, for the client to mark. */
  field?: ErrorField
  constructor(
    message: string,
    public statusCode = 400,
    details: ErrorDetails = {},
  ) {
    super(message)
    Object.assign(this, details)
  }
}
