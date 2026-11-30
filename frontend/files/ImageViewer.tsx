import { useEffect, useRef } from 'react'
import { Download, X } from 'lucide-react'
import { imageExtensions, type ImageMediaType } from '../../shared/images'
import { fileSize } from './sessionFiles'
import './file-viewer.scss'

export interface ViewedImage {
  blob: Blob
  width: number
  height: number
}

/** The image and an object URL its owner revokes once the viewer closes. */
export type ShownImage = ViewedImage & { url: string }

/** An image the terminal shows inline, in the same window-filling viewer as session files. */
export function ImageViewer({ image, close }: { image: ShownImage; close(): void }) {
  const dialog = useRef<HTMLDialogElement>(null)
  const { url } = image
  useEffect(() => {
    const element = dialog.current!
    element.showModal()
    return () => element.close()
  }, [])
  const name = `terminal-image.${imageExtensions[image.blob.type as ImageMediaType] ?? 'png'}`
  return (
    <dialog
      ref={dialog}
      className="file-viewer"
      aria-label="Image viewer"
      onCancel={event => {
        event.preventDefault()
        close()
      }}
      onKeyDown={event => event.stopPropagation()}
    >
      <header className="file-viewer-header">
        <div className="file-viewer-description">
          <strong>Image from the terminal</strong>
          <small>
            {image.width} × {image.height} · {fileSize(image.blob.size)}
          </small>
        </div>
        <div className="file-viewer-actions">
          <a className="icon-button" href={url} download={name} aria-label="Download image" title="Download">
            <Download size={18} />
          </a>
          <button className="icon-button" aria-label="Close viewer" title="Close (Esc)" onClick={close} autoFocus>
            <X size={22} />
          </button>
        </div>
      </header>
      <div className="file-viewer-stage">
        <div className="file-viewer-content">
          <img src={url} alt="Image from the terminal" />
        </div>
      </div>
      <footer>
        <span>Esc to close</span>
      </footer>
    </dialog>
  )
}
