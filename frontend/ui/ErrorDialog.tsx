import { useCallback, useEffect, useRef, useState, type ReactNode } from 'react'
import { CircleAlert } from 'lucide-react'
import { Dialog } from './Dialog'
import { ErrorContext, errorText, type ShowError } from './error-context'

interface Shown {
  id: number
  title: string
  message: string
  onClose?: () => void
}

/** The error window: when something a person started fails, it says what failed and
 * why, above whatever dialog is open, until they close it. Errors that arrive while one
 * shows wait their turn; an exact repeat of one already waiting is dropped. */
export function ErrorProvider({ children }: { children: ReactNode }) {
  const [queue, setQueue] = useState<Shown[]>([])
  const next = useRef(0)
  const closed = useRef<(() => void) | undefined>(undefined)
  const show = useCallback<ShowError>((title, error, options) => {
    const message = errorText(error)
    setQueue(current =>
      current.some(item => item.title === title && item.message === message)
        ? current
        : [...current, { id: ++next.current, title, message, onClose: options?.onClose }],
    )
  }, [])
  const head = queue[0]
  // After the window has left the page, so focus can move back into the form under it.
  useEffect(() => {
    const after = closed.current
    closed.current = undefined
    after?.()
  }, [head?.id])
  const close = () => {
    closed.current = head?.onClose
    setQueue(current => current.slice(1))
  }
  return (
    <ErrorContext.Provider value={show}>
      {children}
      {head && <ErrorDialog key={head.id} title={head.title} message={head.message} onClose={close} />}
    </ErrorContext.Provider>
  )
}

function ErrorDialog({ title, message, onClose }: { title: string; message: string; onClose: () => void }) {
  const ok = useRef<HTMLButtonElement>(null)
  // The dialog opens in its own effect, which runs first; then OK takes the focus.
  useEffect(() => ok.current?.focus(), [])
  return (
    <Dialog
      title={
        <span className="error-title">
          <CircleAlert size={18} aria-hidden="true" />
          {title}
        </span>
      }
      description={message}
      role="alertdialog"
      size="small"
      drafts={false}
      className="error-dialog"
      onClose={onClose}
      footer={
        <button ref={ok} className="button primary" onClick={onClose}>
          OK
        </button>
      }
    />
  )
}
