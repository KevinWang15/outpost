import { lazy, Suspense, useCallback, useState } from 'react'
import { Pencil, Plus, Trash2 } from 'lucide-react'
import {
  compareSessionsByRecency,
  harnessSoftware,
  type DirectorySuggestions,
  type Session,
  type SessionInput,
  type SessionUpdate,
  type Target,
  type TargetUpdate,
} from '../../shared/model'
import { harnesses, harnessLabel, supportsTerminal, type HarnessId } from '../../shared/harnesses'
import { ToolIcon } from '../ui/ToolIcon'
import { useWorkspace } from './useWorkspace'
import { navigate } from '../router'
import ConnectDialog from '../connect/ConnectDialog'
import { useConnect } from '../connect/useConnect'
import { Confirm } from '../ui/Dialog'
import { Menu } from '../ui/Menu'
import { useShowError } from '../ui/error-context'
import { useToast } from '../ui/toast-context'
import ConversationsDialog from './ConversationsDialog'
import { ProxiesPanel } from './ProxiesPanel'
import { useProxies } from './useProxies'
import { ProvidersPanel } from './ProvidersPanel'
import { useProviders } from './useProviders'
import SessionDialog from './SessionDialog'
import { DeleteConfirm, StopConfirm } from './SessionMenu'
import SessionSettingsDialog from './SessionSettingsDialog'
import { SessionTodoDialog } from './SessionTodo'
import SessionTable from './SessionTable'
import SoftwarePanel from './SoftwarePanel'
import MachineInstall from './MachineInstall'
import TargetDialog from './TargetDialog'
import { useSessions } from './useSessions'
import { useSoftware } from './useSoftware'
import { address, chatHref } from './labels'
import { MachineIcon } from './MachineMethodFields'
import { sessionCreationOptions } from '../../shared/sessionCreation'

const GatewayTerminal = lazy(() => import('../gateway/GatewayTerminal'))

type Panel =
  | { kind: 'remote-terminal'; session: Session }
  | { kind: 'session' }
  | { kind: 'fork' | 'settings' | 'conversations' | 'todo' | 'stop' | 'delete'; session: Session }
  | { kind: 'edit' }
  | { kind: 'remove' }

export default function TargetView({
  target,
  onUpdated,
  onRemoved,
}: {
  target: Target
  onUpdated: (target: Target) => void
  onRemoved: (target: Target) => void
}) {
  const { api, can, remote } = useWorkspace()
  const toast = useToast()
  const showError = useShowError()
  const [available, setAvailable] = useState(!can.manageMachines || target.kind !== 'outbound')
  const { sessions, error, refreshing, refresh, setSessionPendingPrompts } = useSessions(target.id, available)
  const manage = available && can.manageMachines
  const proxies = useProxies(target.id, manage)
  const providers = useProviders(target.id, manage)
  const connectFlow = useConnect(target, refresh)
  const software = useSoftware(target.id, manage)
  const [panel, setPanel] = useState<Panel | null>(null)
  const [checking, setChecking] = useState<string[]>([])
  const options = sessionCreationOptions(software.report?.software ?? [])
  const tools = options.tools
  const missing = options.missing
  const unavailableTools = harnesses.map(h => h.id).filter(id => !tools.includes(id))
  const ready = available && missing.length === 0 && tools.length > 0
  const createDisabledTitle = !available
    ? 'Connect the machine first'
    : missing.length > 0
      ? 'Set up machine software first'
      : tools.length === 0
        ? 'Set up a coding tool first'
        : undefined
  const directories = useCallback(
    (path: string, signal: AbortSignal) =>
      api<DirectorySuggestions>(
        `/targets/${target.id}/directories?path=${encodeURIComponent(path)}`,
        'GET',
        undefined,
        signal,
      ),
    [api, target.id],
  )
  const close = () => setPanel(null)

  function connect(session: Session) {
    close()
    connectFlow.connect(session)
  }

  const sessionPath = (session: Session) => `/targets/${target.id}/sessions/${session.id}`

  const inChat = (session: Session, extra?: { start?: boolean; schedule?: boolean }) =>
    navigate(chatHref(target.id, session.id, extra))

  /** Prefer Chat for ACP-driven sessions and tools without a native CLI. */
  const opensInChat = (session: Session) => session.driver === 'chat' || !supportsTerminal(session.tool)

  /** Stop the session and start it again with its current settings. */
  async function restart(session: Session) {
    await api(`${sessionPath(session)}/terminate`, 'POST')
    if (opensInChat(session)) inChat(session, { start: true })
    else connect(session)
    await refresh()
  }

  async function check(session: Session) {
    if (!session.activity.completionId) return
    setChecking(current => [...current, session.id])
    try {
      await api(`/targets/${target.id}/sessions/${session.id}/acknowledge`, 'POST', {
        completionId: session.activity.completionId,
      })
      await refresh()
    } catch (problem) {
      showError('Could not mark the session as checked', problem)
    } finally {
      setChecking(current => current.filter(id => id !== session.id))
    }
  }
  return (
    <div className="target-view">
      <header className="page-header">
        <div className="page-title">
          <span className="page-icon">
            <MachineIcon kind={target.kind} size={20} />
          </span>
          <div>
            <h1>{target.name}</h1>
            <p>
              <code>{address(target)}</code>
            </p>
            {tools.length > 0 && (
              <div className="page-tools">
                {tools.map(tool => (
                  <span key={tool} className="chip">
                    <ToolIcon tool={tool} size={11} />
                    {harnessLabel(tool)}
                  </span>
                ))}
              </div>
            )}
          </div>
        </div>
        {can.manageMachines && (
          <div className="page-actions">
            <button
              className="button primary"
              disabled={!ready}
              title={createDisabledTitle}
              onClick={() => setPanel({ kind: 'session' })}
            >
              <Plus size={15} />
              New session
            </button>
            <Menu
              label={`Actions for ${target.name}`}
              items={[
                { label: 'Edit machine', icon: <Pencil size={14} />, onSelect: () => setPanel({ kind: 'edit' }) },
                'separator',
                {
                  label: 'Remove machine',
                  icon: <Trash2 size={14} />,
                  danger: true,
                  onSelect: () => setPanel({ kind: 'remove' }),
                },
              ]}
            />
          </div>
        )}
      </header>
      {can.manageMachines && target.kind === 'outbound' && (
        <MachineInstall key={target.id} id={target.id} onReady={setAvailable} />
      )}
      {available && (
        <>
          {manage && (
            <>
              <SoftwarePanel target={target} state={software} onInstalled={() => void refresh()} />
              <ProxiesPanel targetId={target.id} state={proxies} />
              <ProvidersPanel targetId={target.id} state={providers} />
            </>
          )}
          <SessionTable
            sessions={sessions}
            providers={providers.providers}
            remoteTerminal={
              remote?.server.terminal ? session => setPanel({ kind: 'remote-terminal', session }) : undefined
            }
            error={manage && missing.length > 0 ? '' : error}
            refreshing={refreshing}
            onRefresh={() => void refresh()}
            controls={
              !can.manageMachines
                ? undefined
                : {
                    canCreate: ready,
                    checking,
                    onCreate: () => setPanel({ kind: 'session' }),
                    primary: session =>
                      opensInChat(session)
                        ? { kind: 'chat', href: chatHref(target.id, session.id) }
                        : { kind: 'terminal', connect: () => connect(session) },
                    actionsFor: session => ({
                      ...(opensInChat(session)
                        ? { terminal: () => connect(session) }
                        : { chat: () => inChat(session) }),
                      conversations: () => setPanel({ kind: 'conversations', session }),
                      todo: () => setPanel({ kind: 'todo', session }),
                      edit: () => setPanel({ kind: 'settings', session }),
                      fork: () => setPanel({ kind: 'fork', session }),
                      schedule: () => inChat(session, { schedule: true }),
                      stop: () => setPanel({ kind: 'stop', session }),
                      remove: () => setPanel({ kind: 'delete', session }),
                    }),
                    onRestart: session =>
                      void restart(session).catch(problem => showError('Could not restart the session', problem)),
                    onConversations: session => setPanel({ kind: 'conversations', session }),
                    onCheck: session => void check(session),
                  }
            }
          />
        </>
      )}

      {panel?.kind === 'remote-terminal' && remote?.server.terminal && (
        <Suspense fallback={null}>
          <GatewayTerminal onClose={close} server={remote.server} session={panel.session} target={target} />
        </Suspense>
      )}
      {(panel?.kind === 'session' || panel?.kind === 'fork') && (
        <SessionDialog
          target={target}
          tools={ready ? tools : []}
          unavailableTools={available && missing.length === 0 ? unavailableTools : []}
          settingUpTools={software.jobs.filter(item => item.status === 'running').flatMap(item => item.software)}
          setupError={
            software.jobs.find(
              item => item.status === 'failed' && item.software.some(id => unavailableTools.includes(id as HarnessId)),
            )?.error ||
            software.error ||
            null
          }
          onSetupTool={tool => void software.setup(harnessSoftware(tool))}
          beforeFields={!available && <p className="warning">Reconnect this machine to create a session.</p>}
          fork={
            panel.kind === 'fork'
              ? { session: panel.session, taken: (sessions ?? []).map(session => session.name) }
              : undefined
          }
          directories={directories}
          proxies={proxies.proxies}
          providers={providers.providers}
          copyFrom={[...(sessions ?? [])].sort(compareSessionsByRecency).map(session => ({
            key: session.id,
            label: `${session.name} · ${harnessLabel(session.tool)}`,
            session,
          }))}
          onClose={close}
          onSave={async (input: SessionInput) => {
            const session = await api<Session>(`/targets/${target.id}/sessions`, 'POST', input)
            close()
            toast(`Created ${session.name}`)
            void refresh()
          }}
        />
      )}
      {panel?.kind === 'settings' && (
        <SessionSettingsDialog
          session={panel.session}
          tools={ready ? tools : undefined}
          directories={directories}
          proxies={proxies.proxies}
          providers={providers.providers}
          onClose={close}
          onSave={async (update: SessionUpdate) => {
            const updated = await api<Session>(sessionPath(panel.session), 'PATCH', update)
            await refresh()
            return updated
          }}
          onRestart={updated => restart(updated)}
        />
      )}
      {panel?.kind === 'conversations' && (
        <ConversationsDialog
          session={panel.session}
          whileRunning="Resuming another conversation stops the coding tool. The session continues in that conversation when it starts again."
          onClose={close}
          onSwitch={async (conversation, options) => {
            if (panel.session.driver) await api(`${sessionPath(panel.session)}/terminate`, 'POST')
            await api<Session>(`${sessionPath(panel.session)}/switch`, 'POST', {
              conversation,
              ...(options?.reclaim ? { reclaim: true } : {}),
            })
            await refresh()
          }}
          onNewConversation={async () => {
            if (panel.session.driver) await api(`${sessionPath(panel.session)}/terminate`, 'POST')
            await api<Session>(`${sessionPath(panel.session)}/conversations`, 'POST', {})
            await refresh()
          }}
        />
      )}
      {panel?.kind === 'todo' && (
        <SessionTodoDialog
          targetId={target.id}
          sessionId={panel.session.id}
          sessionName={`${panel.session.name} · ${target.name}`}
          onPendingCountChange={count => setSessionPendingPrompts(panel.session.id, count)}
          onClose={close}
        />
      )}
      {connectFlow.connection && (
        <ConnectDialog
          target={target}
          connection={connectFlow.connection}
          onChoose={connectFlow.choose}
          onBack={connectFlow.back}
          onClose={connectFlow.close}
        />
      )}
      {panel?.kind === 'edit' && (
        <TargetDialog
          target={target}
          onClose={close}
          onSave={async input => {
            onUpdated(await api<Target>(`/targets/${target.id}`, 'PATCH', input as TargetUpdate))
            close()
          }}
        />
      )}
      {panel?.kind === 'remove' && (
        <Confirm
          title={`Remove ${target.name}?`}
          action="Remove machine"
          failure="Could not remove the machine"
          onClose={close}
          description="This removes the machine from your workspace. Its sessions and files stay on the machine. If it was enrolled, run the installed outpost-terminal unenroll command as the original user before adding it again."
          onConfirm={async () => {
            await api(`/targets/${target.id}`, 'DELETE')
            onRemoved(target)
          }}
        />
      )}
      {panel?.kind === 'stop' && (
        <StopConfirm
          session={panel.session}
          onClose={close}
          onConfirm={async () => {
            await api(`${sessionPath(panel.session)}/terminate`, 'POST')
            await refresh()
          }}
        />
      )}
      {panel?.kind === 'delete' && (
        <DeleteConfirm
          session={panel.session}
          onClose={close}
          onConfirm={async () => {
            await api(sessionPath(panel.session), 'DELETE')
            await refresh()
          }}
        />
      )}
    </div>
  )
}
