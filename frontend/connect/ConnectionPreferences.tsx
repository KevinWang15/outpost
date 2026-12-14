import { useId, useState } from 'react'
import { useWorkspace } from '../workspace/useWorkspace'
import { pagePaths } from '../../shared/pages'
import { Dialog } from '../ui/Dialog'
import { useToast } from '../ui/toast-context'
import { preferredTerminal, setPreferredTerminal, terminalChoices, type TerminalChoice } from './preference'
import { useShowError } from '../ui/error-context'

export default function ConnectionPreferences({ onClose }: { onClose: () => void }) {
  const { remote } = useWorkspace()
  const [terminal, setTerminal] = useState<TerminalChoice | null>(preferredTerminal)
  const showError = useShowError()
  const id = useId()
  const toast = useToast()

  if (remote)
    return (
      <Dialog title="Connection preferences" size="small" onClose={onClose}>
        <p>Connect opens the web terminal through this Gateway. Desktop sign-in is available on direct connections.</p>
        <button className="button" onClick={remote.switchServer}>
          Switch server
        </button>
      </Dialog>
    )
  function save() {
    try {
      setPreferredTerminal(terminal)
      toast(terminal ? 'Connection preference saved' : 'Connection choice cleared. Connect will ask every time.')
      onClose()
    } catch (problem) {
      showError('Could not save the connection preference', problem)
    }
  }

  return (
    <Dialog
      title="Connection preferences"
      size="small"
      onClose={onClose}
      footer={
        <>
          <button className="button" onClick={onClose}>
            Cancel
          </button>
          <button className="button primary" onClick={save}>
            Save
          </button>
        </>
      }
    >
      <label className="field" htmlFor={id}>
        <span className="label">When I click Connect</span>
        <select
          id={id}
          value={terminal ?? ''}
          onChange={event => setTerminal(terminalChoices.find(choice => choice === event.target.value) ?? null)}
        >
          <option value="">Ask every time</option>
          <option value="web">Open Web terminal</option>
          <option value="desktop">Open Outpost Desktop</option>
        </select>
        <small>
          This choice applies to all sessions on this server in this browser. Choose “Ask every time” to clear it.
        </small>
      </label>
      <a href={pagePaths.gatewayConnect} target="_blank" rel="noreferrer">
        Gateway connection
      </a>
    </Dialog>
  )
}
