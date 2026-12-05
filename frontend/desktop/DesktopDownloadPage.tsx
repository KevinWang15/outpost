import { desktopEntryUrl } from '../../shared/desktopAuth'
import { pagePaths } from '../../shared/pages'
import { Link } from '../ui/Link'

const releases = 'https://github.com/KevinWang15/outpost/releases'

export default function DesktopDownloadPage() {
  const macInstaller = import.meta.env.VITE_OUTPOST_MAC_ARM64_INSTALLER
  return (
    <main className="desktop-setup">
      <img src="/outpost.svg" width="48" height="48" alt="" />
      <h1>Outpost</h1>
      <p>
        Run Outpost on your computer. The app includes the native terminal, a local server on port 6620, and Node.js.
      </p>
      <a className="button primary" href={releases + '?q=outpost-v'} target="_blank" rel="noopener noreferrer">
        Download Outpost for macOS or Windows
      </a>
      <h2>Standalone terminal</h2>
      <p>Connect Outpost Desktop to a server you already run.</p>
      {macInstaller && (
        <a className="button" href={macInstaller} download>
          Download for Mac with Apple silicon
        </a>
      )}
      <a className="button" href={releases + '?q=desktop-v'} target="_blank" rel="noopener noreferrer">
        Download standalone terminal releases
      </a>
      <a className="button" href={desktopEntryUrl({ server: window.location.origin })}>
        Connect the installed app to this server
      </a>
      <ol>
        <li>On macOS, drag Outpost into Applications. On Windows, run the installer.</li>
        <li>
          Open Outpost once, then return here and choose <strong>Connect → Outpost Desktop</strong> for a session.
        </li>
        <li>Allow the browser to open Outpost, and confirm this server in the app on your first connection.</li>
      </ol>
      <p className="hint">
        These are unsigned previews. macOS may require System Settings → Privacy &amp; Security → Open Anyway after the
        first launch attempt. Windows may show a SmartScreen warning. Check the downloaded release before continuing.
      </p>
      <p>
        Sign in through your browser and approve app access for 30 days. Connect several servers in the app and search
        all their sessions. The app never handles your password.
      </p>
      <Link href={pagePaths.workspace}>Back to machines</Link>
    </main>
  )
}
