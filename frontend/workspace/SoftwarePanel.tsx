import { useEffect, useEffectEvent, useRef, useState } from 'react'
import { Check, ChevronDown, CircleDashed, Download, LoaderCircle, RefreshCw, TriangleAlert, X } from 'lucide-react'
import { harnesses } from '../../shared/harnesses'
import {
  coreSoftware,
  harnessSoftware,
  machineSoftware,
  softwareLabel,
  visibleSoftware,
  type Installation,
  type SoftwareId,
  type SoftwareStatus,
  type Target,
} from '../../shared/model'
import { ToolIcon } from '../ui/ToolIcon'
import type { useSoftware } from './useSoftware'
import InstallDialog from './InstallDialog'
import { shortVersion } from './labels'

function describeSetup(ids: readonly SoftwareId[]) {
  const unique = [...new Set(ids)]
  const visible = visibleSoftware(unique)
  if (!visible.length || visible.every(id => coreSoftware.includes(id))) return 'machine software'
  return visible.map(softwareLabel).join(', ')
}

function summarizeRunning(runningJobs: readonly Installation[]) {
  if (runningJobs.some(item => item.software.some(id => coreSoftware.includes(id))))
    return 'Setting up machine software…'
  const ids = [...new Set(visibleSoftware(runningJobs.flatMap(item => item.software)))]
  if (ids.length <= 2) return `Setting up ${ids.map(softwareLabel).join(', ')}…`
  return `Setting up ${ids.length} coding tools…`
}

function latestJobFor(jobs: readonly Installation[], id: SoftwareId) {
  return (
    jobs.find(item => item.status === 'running' && item.software.includes(id)) ??
    jobs.find(item => item.software.includes(id)) ??
    null
  )
}

export default function SoftwarePanel({
  target,
  state,
  onInstalled,
}: {
  target: Target
  state: ReturnType<typeof useSoftware>
  onInstalled: () => void
}) {
  const { report, checking, error, refresh, jobs, setup, dismiss } = state
  const [expanded, setExpanded] = useState<boolean | null>(null)
  const [logJobId, setLogJobId] = useState<string | null>(null)
  const software = report?.software ?? []
  const byId = new Map<SoftwareId, SoftwareStatus>(software.map(item => [item.id, item]))
  const coreItems = coreSoftware.map(id => byId.get(id)).filter((item): item is SoftwareStatus => Boolean(item))
  const coreMissing = coreItems.filter(item => item.status !== 'installed')
  const harnessRows = harnesses
    .map(harness => ({
      harness,
      item: byId.get(harness.id),
    }))
    .filter((entry): entry is { harness: (typeof harnesses)[number]; item: SoftwareStatus } => Boolean(entry.item))
  const availableHarnesses = harnessRows.filter(entry => entry.item.status === 'installed')
  const unavailableHarnesses = harnessRows.filter(entry => entry.item.status !== 'installed')
  const orderedHarnesses = [...availableHarnesses, ...unavailableHarnesses]
  const claudeAdapter = byId.get('claude-agent-acp')
  const runningJobs = jobs.filter(item => item.status === 'running')
  const running = runningJobs.length > 0
  const coreRunning = runningJobs.some(item => item.software.some(id => coreSoftware.includes(id)))
  const coreJob = jobs.find(item => item.software.some(id => coreSoftware.includes(id))) ?? null
  const coreFailed = coreMissing.length > 0 && coreJob?.status === 'failed' ? coreJob : null
  const failedToolCount = orderedHarnesses.filter(({ harness, item }) => {
    if (item.status !== 'installed') return latestJobFor(jobs, harness.id)?.status === 'failed'
    if (harness.id === 'claude' && claudeAdapter && claudeAdapter.status !== 'installed')
      return latestJobFor(jobs, 'claude-agent-acp')?.status === 'failed'
    return false
  }).length
  const hasFailure = Boolean(coreFailed) || failedToolCount > 0
  const latestFinishedJob = jobs.find(item => item.status !== 'running') ?? null
  const activeLogJob = logJobId ? (jobs.find(item => item.id === logJobId) ?? null) : null
  // Setup installs only what the execution account can; the rest is the machine's.
  const needsCoreSetup =
    coreMissing.some(item => !machineSoftware.includes(item.id)) || (!!error && !report && target.kind !== 'outbound')
  const prevRunningIds = useRef<Set<string>>(new Set())
  const notifyInstalled = useEffectEvent(onInstalled)
  useEffect(() => {
    const previous = prevRunningIds.current
    const succeededNow = jobs.some(item => item.status === 'succeeded' && previous.has(item.id))
    prevRunningIds.current = new Set(jobs.filter(item => item.status === 'running').map(item => item.id))
    if (succeededNow) notifyInstalled()
  }, [jobs])
  const machineReady = !error && !!report && coreMissing.length === 0 && availableHarnesses.length > 0
  const ready = !running && !hasFailure && machineReady
  // Only auto-expand on initial load when setup is running or the machine cannot run sessions yet.
  const open =
    expanded ??
    (running ||
      !!error ||
      coreMissing.length > 0 ||
      (report !== null && availableHarnesses.length === 0) ||
      Boolean(coreFailed))

  const summary = running
    ? summarizeRunning(runningJobs)
    : checking
      ? 'Checking…'
      : error || coreMissing.length > 0 || Boolean(coreFailed)
        ? 'Needs attention'
        : availableHarnesses.length === 0
          ? failedToolCount > 0
            ? 'Needs attention'
            : 'No coding tools installed'
          : failedToolCount > 0
            ? `Ready · ${availableHarnesses.length} of ${harnesses.length} coding tools available · ${failedToolCount} failed`
            : `Ready · ${availableHarnesses.length} of ${harnesses.length} coding tools available`

  function dismissJob(id?: string) {
    if (id && logJobId === id) setLogJobId(null)
    if (!id && activeLogJob?.status === 'failed') setLogJobId(null)
    void dismiss(id)
  }

  return (
    <section className={`card software ${ready ? 'ready' : 'attention'}`} aria-label="Software">
      <div className="software-summary">
        <button className="software-toggle" aria-expanded={open} onClick={() => setExpanded(!open)}>
          {checking || running ? (
            <LoaderCircle className="spin" size={16} />
          ) : ready ? (
            <Check size={16} />
          ) : (
            <TriangleAlert size={16} />
          )}
          <strong>Software</strong>
          <span>{summary}</span>
          <ChevronDown size={15} className="chevron" />
        </button>
        <button
          className="icon-button"
          aria-label="Check software again"
          disabled={checking}
          onClick={() => void refresh(true)}
        >
          <RefreshCw size={15} />
        </button>
      </div>
      {open && (
        <div className="software-details">
          {error && (
            <p className="error" role="alert">
              {error}
            </p>
          )}
          {coreFailed?.error && <p className="error">{coreFailed.error}</p>}
          {running && (
            <div className="software-banner" role="status">
              <LoaderCircle className="spin" size={15} />
              <span>
                {runningJobs.length === 1
                  ? `Setting up ${describeSetup(runningJobs[0].software)}…`
                  : `Setting up ${describeSetup(runningJobs.flatMap(item => item.software))} (${runningJobs.length} running)…`}
              </span>
              {runningJobs.length === 1 && (
                <button className="link" onClick={() => setLogJobId(runningJobs[0].id)}>
                  View setup log
                </button>
              )}
            </div>
          )}
          {!!orderedHarnesses.length && (
            <div className="software-group">
              <div className="software-group-header">
                <h3 className="software-heading">Coding tools</h3>
                {failedToolCount > 0 && (
                  <button className="link" onClick={() => dismissJob()}>
                    Dismiss failed
                  </button>
                )}
              </div>
              <ul>
                {orderedHarnesses.map(({ harness, item }) => {
                  const installed = item.status === 'installed'
                  const toolJob = latestJobFor(jobs, harness.id)
                  const settingUpTool = !installed && toolJob?.status === 'running'
                  const toolFailed = !installed && toolJob?.status === 'failed'
                  const adapterMissing =
                    harness.id === 'claude' && installed && claudeAdapter && claudeAdapter.status !== 'installed'
                  const adapterJob = adapterMissing ? latestJobFor(jobs, 'claude-agent-acp') : null
                  const settingUpAdapter = Boolean(adapterMissing && adapterJob?.status === 'running')
                  const adapterFailed = Boolean(adapterMissing && adapterJob?.status === 'failed')
                  const rowClass = installed
                    ? 'installed'
                    : settingUpTool
                      ? 'installing'
                      : toolFailed
                        ? 'failed'
                        : item.status
                  return (
                    <li key={harness.id} className={rowClass}>
                      {installed ? (
                        <Check size={15} />
                      ) : settingUpTool ? (
                        <LoaderCircle className="spin" size={15} />
                      ) : toolFailed || item.status === 'broken' ? (
                        <TriangleAlert size={15} />
                      ) : (
                        <CircleDashed size={15} />
                      )}
                      <strong className="software-name">
                        <ToolIcon tool={harness.id} size={14} />
                        {harness.label}
                      </strong>
                      <span
                        className={toolFailed || adapterFailed ? 'software-row-error' : undefined}
                        title={
                          toolFailed
                            ? (toolJob?.error ?? undefined)
                            : adapterFailed
                              ? (adapterJob?.error ?? undefined)
                              : undefined
                        }
                      >
                        {installed
                          ? adapterFailed
                            ? adapterJob?.error || 'Chat adapter setup failed'
                            : shortVersion(item.version) || 'Installed'
                          : settingUpTool
                            ? 'Setting up…'
                            : toolFailed
                              ? toolJob?.error || 'Installation failed'
                              : item.status === 'broken'
                                ? item.detail
                                : 'Not installed'}
                      </span>
                      <code title={item.path ?? ''}>{item.path ?? ''}</code>
                      <div className="software-row-action">
                        {installed ? (
                          adapterMissing ? (
                            <>
                              {(settingUpAdapter || adapterFailed) && adapterJob && (
                                <button
                                  className="link"
                                  aria-label="View setup log for Claude Code chat adapter"
                                  onClick={() => setLogJobId(adapterJob.id)}
                                >
                                  Log
                                </button>
                              )}
                              <button
                                className="button small"
                                disabled={settingUpAdapter || coreRunning}
                                title={claudeAdapter.detail ?? 'Needed for Claude Code sessions in Chat'}
                                onClick={() => void setup(['claude-agent-acp'])}
                              >
                                {settingUpAdapter ? (
                                  <>
                                    <LoaderCircle className="spin" size={13} />
                                    Setting up…
                                  </>
                                ) : (
                                  <>
                                    <Download size={13} />
                                    {adapterFailed ? 'Retry chat adapter' : 'Set up chat adapter'}
                                  </>
                                )}
                              </button>
                              {adapterFailed && adapterJob && (
                                <button
                                  className="icon-button"
                                  aria-label="Dismiss error for Claude Code chat adapter"
                                  title="Dismiss"
                                  onClick={() => dismissJob(adapterJob.id)}
                                >
                                  <X size={14} />
                                </button>
                              )}
                            </>
                          ) : (
                            <span className="software-status available">Available</span>
                          )
                        ) : (
                          <>
                            {(settingUpTool || toolFailed) && toolJob && (
                              <button
                                className="link"
                                aria-label={`View setup log for ${harness.label}`}
                                onClick={() => setLogJobId(toolJob.id)}
                              >
                                Log
                              </button>
                            )}
                            <button
                              className="button small"
                              aria-label={`Set up ${harness.label}`}
                              disabled={settingUpTool || coreRunning}
                              onClick={() => void setup(harnessSoftware(harness.id))}
                            >
                              {settingUpTool ? (
                                <>
                                  <LoaderCircle className="spin" size={13} />
                                  Setting up…
                                </>
                              ) : (
                                <>
                                  <Download size={13} />
                                  {toolFailed ? 'Retry' : 'Set up'}
                                </>
                              )}
                            </button>
                            {toolFailed && toolJob && (
                              <button
                                className="icon-button"
                                aria-label={`Dismiss error for ${harness.label}`}
                                title="Dismiss"
                                onClick={() => dismissJob(toolJob.id)}
                              >
                                <X size={14} />
                              </button>
                            )}
                          </>
                        )}
                      </div>
                    </li>
                  )
                })}
              </ul>
            </div>
          )}
          {!!coreItems.length && (
            <div className="software-group">
              <h3 className="software-heading">Machine software</h3>
              <ul>
                {coreItems.map(item => (
                  <li key={item.id} className={item.status === 'installed' ? 'installed' : 'broken'}>
                    {item.status === 'installed' ? <Check size={15} /> : <TriangleAlert size={15} />}
                    <strong>{softwareLabel(item.id)}</strong>
                    <span>{item.detail || shortVersion(item.version)}</span>
                    <code title={item.path ?? ''}>{item.path ?? ''}</code>
                    <div className="software-row-action">
                      {item.status === 'installed' && <span className="software-status available">Ready</span>}
                    </div>
                  </li>
                ))}
              </ul>
            </div>
          )}
          {!!report?.warnings?.length &&
            report.warnings.map(message => (
              <div key={message} className="software-warning" role="status">
                <TriangleAlert size={15} />
                <span>{message}</span>
              </div>
            ))}
          {((latestFinishedJob && !running) || (!running && needsCoreSetup)) && (
            <div className="software-actions">
              {!running && needsCoreSetup && (
                <button className="button primary small" onClick={() => void setup()}>
                  Set up machine software
                </button>
              )}
              {latestFinishedJob && !running && (
                <button className="link" onClick={() => setLogJobId(latestFinishedJob.id)}>
                  View setup log
                </button>
              )}
            </div>
          )}
        </div>
      )}
      {activeLogJob && (
        <InstallDialog
          key={activeLogJob.id}
          targetId={target.id}
          installation={activeLogJob}
          onClose={() => {
            setLogJobId(null)
            void refresh(true)
          }}
        />
      )}
    </section>
  )
}
