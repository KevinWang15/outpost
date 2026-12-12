import { desktopEntryUrl } from '../../shared/desktopAuth'
import { pagePaths } from '../../shared/pages'
import { Link } from '../ui/Link'

export default function DesktopDownloadPage() {
  return (
    <main className="desktop-setup">
      <img src="/outpost.svg" width="48" height="48" alt="" />
      <h1>Outpost Desktop</h1>
      <p>Open local shells and managed Outpost sessions in native tabs and split panes.</p>
      <a className="button primary" href={desktopEntryUrl({ server: window.location.origin })}>
        Connect the installed app to this server
      </a>
      <ol>
        <li>Run the Outpost installer for your platform as your regular user.</li>
        <li>
          Open Outpost once, then return here and choose <strong>Connect → Outpost Desktop</strong> for a session.
        </li>
        <li>Allow the browser to open Outpost, and confirm this server in the app on your first connection.</li>
      </ol>
      <p className="hint">
        The installer includes Outpost Desktop, a local server on port 6620 and the machine service.
      </p>
      <p>
        Sign in through your browser and approve app access for 30 days. Connect several servers in the app and search
        all their sessions. The app never handles your password.
      </p>
      <Link href={pagePaths.workspace}>Back to machines</Link>
    </main>
  )
}
