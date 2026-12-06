import { desktopEntryUrl } from '../../shared/desktopAuth'
import { outpostReleasePage, outpostVersion } from '../../shared/outpostRelease'
import { pagePaths } from '../../shared/pages'
import { Link } from '../ui/Link'

export default function DesktopDownloadPage() {
  const macInstaller = import.meta.env.VITE_OUTPOST_MAC_ARM64_INSTALLER
  return (
    <main className="desktop-setup">
      <img src="/outpost.svg" width="48" height="48" alt="" />
      <h1>Outpost Desktop</h1>
      <p>Open local shells and managed Outpost sessions in native tabs and split panes.</p>
      {macInstaller && (
        <a className="button primary" href={macInstaller} download>
          Download for Mac with Apple silicon
        </a>
      )}
      <a
        className={macInstaller ? 'button' : 'button primary'}
        href={outpostReleasePage}
        target="_blank"
        rel="noopener noreferrer"
      >
        {macInstaller ? 'Browse published releases' : 'Download for macOS or Windows'}
      </a>
      <a className="button" href={desktopEntryUrl({ server: window.location.origin })}>
        Connect the installed app to this server
      </a>
      <ol>
        <li>
          On macOS, drag Outpost into your home Applications folder (~/Applications). On Windows, run the installer for
          your account.
        </li>
        <li>
          Open Outpost once, then return here and choose <strong>Connect → Outpost Desktop</strong> for a session.
        </li>
        <li>Allow the browser to open Outpost, and confirm this server in the app on your first connection.</li>
      </ol>
      <p className="hint">
        The release notes list the signing status for your version of Outpost Desktop. Windows may show a SmartScreen
        prompt when you open the installer.
      </p>
      <p>
        Sign in through your browser and approve app access for 30 days. Connect several servers in the app and search
        all their sessions. The app never handles your password.
      </p>
      <h2>Outpost with a local server</h2>
      <p>Run your own local server on port 6620. The installer includes Desktop, the server and Node.js.</p>
      <p>
        On Ubuntu Desktop, releases with a <code>.run</code> installer support installation in your home folder. Run{' '}
        <code>sh ./filename.run</code> with the downloaded filename, then open Outpost from the applications menu.
      </p>
      <a className="button" href={outpostReleasePage} target="_blank" rel="noopener noreferrer">
        Download Outpost {outpostVersion}
      </a>
      <Link href={pagePaths.workspace}>Back to machines</Link>
    </main>
  )
}
