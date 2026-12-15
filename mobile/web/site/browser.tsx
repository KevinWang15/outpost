// Reuse the web sign-in flow. Only the OS handoff belongs to the emulator.
import { createRoot } from 'react-dom/client'
import AuthGate from '../../../frontend/auth/AuthGate'
import DesktopAuthorizePage from '../../../frontend/desktop/DesktopAuthorizePage'
import { ToastProvider } from '../../../frontend/ui/Toast'
import { ErrorProvider } from '../../../frontend/ui/ErrorDialog'
import '../../../frontend/styles/main.scss'

const requestId = new URLSearchParams(window.location.search).get('request') ?? ''
const browser = {
  origin: import.meta.env.OUTPOST_SERVER,
  assign(link: string | URL) {
    window.parent.postMessage(String(link), window.location.origin)
  },
}

createRoot(document.getElementById('root')!).render(
  <ToastProvider>
    <ErrorProvider>
      <AuthGate>
        <DesktopAuthorizePage requestId={requestId} location={browser} />
      </AuthGate>
    </ErrorProvider>
  </ToastProvider>,
)
