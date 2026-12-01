// Files dropped on the web terminal: a menu at the drop point to attach an image or to
// upload the files to the session's machine and paste their paths there, as in Outpost
// Desktop, and the upload's progress with Cancel. A browser does not reveal where a
// dropped file lives on this computer, so there is no path of its own to paste.
import * as DropdownMenu from '@radix-ui/react-dropdown-menu'
import { ImagePlus, Upload, X } from 'lucide-react'
import { imageProblem } from '../../shared/images'
import { uploadProblem, type UploadProgress } from '../../shared/terminal/uploads'
import { fileSize } from '../files/sessionFiles'
import type { DroppedFiles } from './clipboard'

/** Why the dropped files cannot be uploaded, or null. */
function blocked(drop: DroppedFiles, connected: boolean, uploading: boolean) {
  if (drop.folders.length) return 'Folders cannot be uploaded, only files.'
  for (const file of drop.files) {
    const problem = uploadProblem(file.name, file.size)
    if (problem) return problem
  }
  if (!connected) return 'Connect the session to upload files.'
  if (uploading) return 'An upload is already running in this terminal.'
  return null
}

export function DropMenu({
  drop,
  machine,
  connected,
  uploading,
  onAttach,
  onUpload,
  onClose,
}: {
  drop: DroppedFiles
  machine: string | null
  connected: boolean
  uploading: boolean
  onAttach: (file: File) => void
  onUpload: (files: File[]) => void
  onClose: () => void
}) {
  const count = drop.files.length + drop.folders.length
  const where = machine ?? 'the machine'
  const reason = blocked(drop, connected, uploading)
  const image = count === 1 && drop.files.length === 1 && !imageProblem(drop.files[0]) ? drop.files[0] : null
  const total = drop.files.reduce((sum, file) => sum + file.size, 0)
  return (
    <DropdownMenu.Root open modal={false} onOpenChange={open => !open && onClose()}>
      <DropdownMenu.Trigger asChild>
        <span aria-hidden="true" style={{ position: 'fixed', left: drop.x, top: drop.y, width: 1, height: 1 }} />
      </DropdownMenu.Trigger>
      <DropdownMenu.Portal>
        <DropdownMenu.Content
          className="menu terminal-menu terminal-drop-menu"
          aria-label="Dropped files"
          align="start"
          sideOffset={4}
          collisionPadding={8}
        >
          {image && (
            <DropdownMenu.Item className="menu-item" disabled={!connected} onSelect={() => onAttach(image)}>
              <ImagePlus size={15} aria-hidden="true" /> Attach the image
            </DropdownMenu.Item>
          )}
          <DropdownMenu.Item className="menu-item" disabled={reason !== null} onSelect={() => onUpload(drop.files)}>
            <Upload size={15} aria-hidden="true" />
            <span className="menu-item-label">
              {count > 1
                ? `Upload ${count} files to ${where} and paste their paths`
                : `Upload to ${where} and paste its path`}
            </span>
            {reason === null && <span className="menu-item-detail">{fileSize(total)}</span>}
          </DropdownMenu.Item>
          {reason && <p className="menu-note">{reason}</p>}
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  )
}

/** How far the upload is, over the terminal's corner; the terminal stays usable. */
export function UploadCard({ upload, onCancel }: { upload: UploadProgress; onCancel: () => void }) {
  const fraction = upload.total ? Math.min(1, upload.sent / upload.total) : 1
  return (
    <div className="terminal-upload" role="status" aria-label="Upload progress">
      <Upload size={15} aria-hidden="true" />
      <div className="terminal-upload-text">
        <strong>
          Uploading {upload.name}
          {upload.count > 1 ? ` · ${upload.index + 1} of ${upload.count}` : ''}
        </strong>
        <small>
          {fileSize(upload.sent)} of {fileSize(upload.total)}
        </small>
      </div>
      <button className="icon-button" aria-label="Cancel upload" title="Cancel upload" onClick={onCancel}>
        <X size={16} />
      </button>
      <span className="terminal-upload-bar" aria-hidden="true">
        <span style={{ width: `${fraction * 100}%` }} />
      </span>
    </div>
  )
}
