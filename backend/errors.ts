import type { RemoteErrorCode } from '../shared/machine'
export class AppError extends Error {
  constructor(
    message: string,
    public statusCode = 400,
    /** A reason clients act on, e.g. `directory-missing`. */
    public code?: RemoteErrorCode,
  ) {
    super(message)
  }
}
