import { useEffect, useRef, useState, type ReactNode } from 'react'
import { ChevronLeft, ChevronRight, File, LoaderCircle, X } from 'lucide-react'
import { previewKind, previewLimit, type SessionFile } from '../../shared/sessionFiles'
import { Markdown } from '../ui/Markdown'
import { FileActions } from './FileActions'
import { useFileImage } from './useFileImage'
import { useFileResult } from './useFileResult'
import { fileSize, type SessionFiles } from './sessionFiles'
import type { SessionFilesState } from './useSessionFiles'
import './file-viewer.scss'

const readText = (access: SessionFiles, file: SessionFile) => access.read(file).then(blob => blob.text())
const readPage = (access: SessionFiles, file: SessionFile) => access.view(file)
/** A page's scripts run with an opaque origin and cannot navigate the viewer;
 * its links open a browser tab. A PDF needs no sandbox, and its viewer refuses one. */
const pageSandbox = 'allow-scripts allow-forms allow-modals allow-popups allow-popups-to-escape-sandbox'

function Message({ title, children }: { title: string; children: ReactNode }) {
  return (
    <div className="file-viewer-message">
      <File size={40} />
      <h2>{title}</h2>
      <p>{children}</p>
    </div>
  )
}

function Failed({ error, retry }: { error: string; retry(): void }) {
  return (
    <div className="file-viewer-message" role="alert">
      <p>{error}</p>
      <button className="button" onClick={retry}>
        Retry preview
      </button>
    </div>
  )
}

const loading = <LoaderCircle size={28} className="spin" aria-label="Loading preview" />

function ImagePreview({ file, access }: { file: SessionFile; access: SessionFiles }) {
  const { url, error, retry } = useFileImage(file, access, true)
  const [broken, setBroken] = useState(false)
  if (error) return <Failed error={error} retry={retry} />
  if (broken)
    return (
      <div className="file-viewer-message" role="alert">
        <p>This image could not be previewed. You can still download it.</p>
      </div>
    )
  return url ? <img src={url} alt={file.name} onError={() => setBroken(true)} /> : loading
}

function TextPreview({ file, access, markdown }: { file: SessionFile; access: SessionFiles; markdown: boolean }) {
  const { value, error, retry } = useFileResult(file, access, readText)
  if (error) return <Failed error={error} retry={retry} />
  if (value === undefined) return loading
  return (
    <div className="file-viewer-document" tabIndex={0} aria-label={file.name}>
      {markdown ? (
        <Markdown text={value} className="file-viewer-markdown" headingOffset={0} />
      ) : (
        <pre className="file-viewer-text">{value}</pre>
      )}
    </div>
  )
}

function PagePreview({ file, access, pdf }: { file: SessionFile; access: SessionFiles; pdf: boolean }) {
  const { value, error, retry } = useFileResult(file, access, readPage)
  if (error) return <Failed error={error} retry={retry} />
  if (value === undefined) return loading
  return (
    <iframe
      className="file-viewer-page"
      src={value}
      title={file.name}
      sandbox={pdf ? undefined : pageSandbox}
      referrerPolicy="no-referrer"
    />
  )
}

function Preview({ file, access }: { file: SessionFile; access: SessionFiles }) {
  const kind = previewKind(file)
  if (!kind) return <Message title="Preview not supported">Download this file to open it in another app.</Message>
  if (kind === 'image') return <ImagePreview file={file} access={access} />
  if (file.size > previewLimit(kind))
    return <Message title="Too large to preview">Download this file to open it in another app.</Message>
  if (kind === 'markdown' || kind === 'text')
    return <TextPreview file={file} access={access} markdown={kind === 'markdown'} />
  return <PagePreview file={file} access={access} pdf={kind === 'pdf'} />
}

/** Window-filling file preview for the browser. */
export function FileViewer({
  selected,
  access,
  state,
  close,
}: {
  selected: string
  access: SessionFiles
  state: SessionFilesState
  close(): void
}) {
  const dialog = useRef<HTMLDialogElement>(null)
  const [selection, setSelection] = useState({ id: selected, index: 0 })
  const found = state.files.findIndex(file => file.id === selection.id)
  const index = found >= 0 ? found : Math.min(selection.index, state.files.length - 1)
  const file = state.files[index]
  // On removal choose the next item at the same position, or the previous last
  // item. Track identity across inserts and refreshes rather than jumping by index.
  if (file && (file.id !== selection.id || index !== selection.index)) setSelection({ id: file.id, index })
  const move = (delta: number) => {
    if (!state.files.length) return
    const next = (index + delta + state.files.length) % state.files.length
    setSelection({ id: state.files[next].id, index: next })
  }
  useEffect(() => {
    const element = dialog.current!
    element.showModal()
    return () => element.close()
  }, [])
  return (
    <dialog
      ref={dialog}
      className="file-viewer"
      aria-label="Session file viewer"
      onCancel={event => {
        event.preventDefault()
        close()
      }}
      onKeyDown={event => {
        event.stopPropagation()
        if (
          !event.altKey &&
          !event.ctrlKey &&
          !event.metaKey &&
          (event.key === 'ArrowLeft' || event.key === 'ArrowRight')
        ) {
          event.preventDefault()
          move(event.key === 'ArrowLeft' ? -1 : 1)
        }
      }}
    >
      <header className="file-viewer-header">
        <div className="file-viewer-description" aria-live="polite">
          <strong title={file?.name}>{file?.name ?? 'Session files'}</strong>
          {file && (
            <small>
              <time dateTime={file.createdAt}>
                {new Date(file.createdAt).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' })}
              </time>
              <span> · {fileSize(file.size)}</span>
            </small>
          )}
        </div>
        <div className="file-viewer-actions">
          {file && <FileActions file={file} state={state} />}
          <button className="icon-button" aria-label="Close viewer" title="Close (Esc)" onClick={close} autoFocus>
            <X size={22} />
          </button>
        </div>
      </header>
      {state.error && (
        <div className="file-viewer-error" role="alert">
          {state.error}
          <button className="button" onClick={state.refresh}>
            Retry
          </button>
        </div>
      )}
      <div className="file-viewer-stage">
        <button
          className="file-viewer-nav icon-button"
          aria-label="Previous file"
          title="Previous file (←)"
          disabled={state.files.length < 2}
          onClick={() => move(-1)}
        >
          <ChevronLeft size={28} />
        </button>
        <div className="file-viewer-content">
          {file ? (
            <Preview key={file.id} file={file} access={access} />
          ) : state.loaded ? (
            <p>No files in this session.</p>
          ) : (
            !state.error && <LoaderCircle className="spin" size={28} aria-label="Loading files" />
          )}
        </div>
        <button
          className="file-viewer-nav icon-button"
          aria-label="Next file"
          title="Next file (→)"
          disabled={state.files.length < 2}
          onClick={() => move(1)}
        >
          <ChevronRight size={28} />
        </button>
      </div>
      <footer>
        {file ? `${index + 1} / ${state.files.length}` : '0 files'}
        <span>← → to browse · Esc to close</span>
      </footer>
    </dialog>
  )
}
