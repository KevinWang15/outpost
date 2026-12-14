import { lazy, Suspense, useEffect } from 'react'
import { LoaderCircle } from 'lucide-react'
import { isGuidePath, pagePaths } from '../shared/pages'
import App from './App'
import AuthGate from './auth/AuthGate'
import { useAuth } from './auth/useAuth'
import { useRouteTransition, type RouteLocation } from './router'
import {
  loadChatApp,
  loadDesktopAuthorizePage,
  loadDesktopDownloadPage,
  loadGuidePage,
  loadLogsPage,
  loadOnboardingPage,
  loadTerminalPage,
  scheduleWorkspacePrefetch,
} from './routes'
import { WorkspaceShell, type SidebarPage } from './ui/AppSidebar'

const GatewayConnect = lazy(() => import('./gateway/Connect'))
const ServerSelection = lazy(() => import('./gateway/ServerSelection'))
const DesktopDownloadPage = lazy(loadDesktopDownloadPage)
const TerminalPage = lazy(loadTerminalPage)
const DesktopAuthorizePage = lazy(loadDesktopAuthorizePage)
const ChatApp = lazy(loadChatApp)
const LogsPage = lazy(loadLogsPage)
const OnboardingPage = lazy(loadOnboardingPage)
const GuidePage = lazy(loadGuidePage)

function PageFallback() {
  return (
    <div className="auth-loading" role="status">
      <LoaderCircle className="spin" size={20} />
    </div>
  )
}

function WorkspaceMainFallback() {
  return (
    <main className="content">
      <div className="empty page-empty" role="status">
        <LoaderCircle className="spin" size={20} />
      </div>
    </main>
  )
}

function sidebarPageFor(pathname: string): SidebarPage {
  if (pathname === pagePaths.chat) return 'chat'
  if (pathname === pagePaths.logs) return 'logs'
  if (pathname === pagePaths.onboarding) return 'onboarding'
  if (isGuidePath(pathname)) return 'guide'
  return 'machines'
}

function AuthenticatedRoutes({ location, isPending }: { location: RouteLocation; isPending: boolean }) {
  const { gateway } = useAuth()
  const connect = location.pathname === pagePaths.gatewayConnect
  useEffect(() => (connect ? undefined : scheduleWorkspacePrefetch()), [connect])
  if (!gateway && connect) {
    return (
      <Suspense fallback={<PageFallback />}>
        <GatewayConnect />
      </Suspense>
    )
  }
  const { pathname, search } = location

  if (!gateway && pathname === pagePaths.desktopAuthorize) {
    return (
      <Suspense fallback={<PageFallback />}>
        <DesktopAuthorizePage requestId={new URLSearchParams(search).get('request') ?? ''} />
      </Suspense>
    )
  }

  const workspace =
    pathname === pagePaths.terminal ? (
      <Suspense fallback={<PageFallback />}>
        <TerminalPage />
      </Suspense>
    ) : (
      <WorkspacePages location={location} isPending={isPending} />
    )
  if (!gateway) return workspace
  return (
    <Suspense fallback={<PageFallback />}>
      <ServerSelection access={gateway}>{workspace}</ServerSelection>
    </Suspense>
  )
}

function WorkspacePages({ location, isPending }: { location: RouteLocation; isPending: boolean }) {
  const page = sidebarPageFor(location.pathname)
  return (
    <>
      {isPending && <div className="route-progress" role="progressbar" aria-label="Loading page" />}
      <WorkspaceShell page={page} location={location}>
        <Suspense fallback={<WorkspaceMainFallback />}>
          {page === 'chat' ? (
            <ChatApp />
          ) : page === 'logs' ? (
            <LogsPage />
          ) : page === 'onboarding' ? (
            <OnboardingPage />
          ) : page === 'guide' ? (
            <GuidePage />
          ) : (
            <App />
          )}
        </Suspense>
      </WorkspaceShell>
    </>
  )
}

export default function Root() {
  const { location, isPending } = useRouteTransition()
  if (location.pathname === pagePaths.desktop) {
    return (
      <Suspense fallback={<PageFallback />}>
        <DesktopDownloadPage />
      </Suspense>
    )
  }
  return (
    <AuthGate>
      <AuthenticatedRoutes location={location} isPending={isPending} />
    </AuthGate>
  )
}
