import { desktopEntryUrl, type DesktopEntry } from '../../shared/desktopAuth'
import { useAuth } from '../auth/useAuth'
import { useWorkspace } from '../workspace/useWorkspace'

/** Both website buttons hand off intent synchronously within the user gesture.
 * Only the app's own authenticated API request can grant terminal access. */
export function useDesktopEntry() {
  const { user } = useAuth()
  const { remote } = useWorkspace()
  return (session?: DesktopEntry['session']) =>
    window.location.assign(
      desktopEntryUrl({
        server: window.location.origin,
        accountId: user?.id ?? 'local',
        ...(session ? { session: { ...session, serverId: remote?.server.id } } : {}),
      }),
    )
}
