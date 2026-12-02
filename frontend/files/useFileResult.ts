import { useEffect, useState } from 'react'
import type { SessionFile } from '../../shared/sessionFiles'
import type { SessionFiles } from './sessionFiles'

type Read<T> = (access: SessionFiles, file: SessionFile) => Promise<T>
interface Result<T> {
  id: string
  access: SessionFiles | null
  read: Read<T> | null
  attempt: number
  value?: T
  error?: string
}

/** What the viewer loads for one file (its text, or a page URL), with a retry.
 * `read` is a module-level function, so its identity is stable across renders. */
export function useFileResult<T>(file: SessionFile, access: SessionFiles, read: Read<T>) {
  const { id, size, mediaType, name, createdAt, source } = file
  const [attempt, setAttempt] = useState(0)
  const [result, setResult] = useState<Result<T>>({ id: '', access: null, read: null, attempt })
  useEffect(() => {
    let active = true
    const loaded = { id, access, read, attempt }
    read(access, { id, size, mediaType, name, createdAt, source }).then(
      value => active && setResult({ ...loaded, value }),
      (error: Error) => active && setResult({ ...loaded, error: error.message }),
    )
    return () => {
      active = false
    }
  }, [id, size, mediaType, name, createdAt, source, access, read, attempt])
  const current = result.id === id && result.access === access && result.read === read && result.attempt === attempt
  return {
    value: current ? result.value : undefined,
    error: current ? result.error : undefined,
    retry: () => setAttempt(value => value + 1),
  }
}
