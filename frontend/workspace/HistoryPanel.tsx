import { useRef, useState, type ChangeEvent, type FormEvent } from 'react'
import {
  ArrowLeft,
  Check,
  Database,
  ChevronDown,
  CircleDashed,
  ExternalLink,
  FolderOpen,
  Globe,
  LoaderCircle,
  RefreshCw,
  Settings2,
  TriangleAlert,
  Upload,
  X,
} from 'lucide-react'
import {
  HF_MIRROR_ENDPOINT,
  HUGGINGFACE_ENDPOINT,
  describeEmbeddingError,
  embeddingPercent,
  formatByteSize,
  formatChunkCount,
  historyHasHeavyLag,
  historyIsBusy,
  historyNeedsAttention,
  historySummary,
  modelDownloadUrl,
  sourceLabel,
  type EmbeddingSourceMode,
} from '../../shared/history'
import { Dialog } from '../ui/Dialog'
import HistorySearch from './HistorySearch'
import { useWorkspace } from './useWorkspace'
import { useWorkspaceHistory, type HistoryController } from './useHistory'

function HistoryDetails({ history, onInteract }: { history: HistoryController; onInteract?: () => void }) {
  const { status, error, saving, uploadingFile, retry, saveConfig, uploadModelFile } = history
  const [showSettings, setShowSettings] = useState(false)
  const [showManual, setShowManual] = useState(false)
  const [source, setSource] = useState<EmbeddingSourceMode>('auto')
  const [customEndpoint, setCustomEndpoint] = useState('')
  const [proxyUrl, setProxyUrl] = useState('')
  const fileInputRef = useRef<HTMLInputElement | null>(null)
  const pendingUploadRel = useRef<string | null>(null)

  const embedding = history.canManageIndex ? status?.embedding : null
  const embeddingErr = status?.embeddingError || embedding?.error || null
  const downloading = embedding?.state === 'downloading'
  const canConfigure = Boolean(status?.canConfigure)
  const pct = status ? embeddingPercent(status.coverage) : 0
  const downloadPct =
    downloading && embedding?.bytesTotal && embedding.bytesTotal > 0
      ? Math.min(100, Math.round((embedding.bytesDownloaded / embedding.bytesTotal) * 100))
      : null

  function toggleSettings() {
    if (!showSettings && embedding) {
      setSource(embedding.config.source)
      setCustomEndpoint(embedding.config.customEndpoint ?? '')
      setProxyUrl(embedding.config.proxyUrl ?? '')
    }
    onInteract?.()
    setShowSettings(prev => !prev)
  }

  async function submitSettings(event: FormEvent) {
    event.preventDefault()
    onInteract?.()
    const ok = await saveConfig({
      source,
      customEndpoint: canConfigure && customEndpoint.trim() ? customEndpoint.trim() : null,
      proxyUrl: canConfigure && proxyUrl.trim() ? proxyUrl.trim() : null,
    })
    if (ok) setShowSettings(false)
  }

  function triggerFileUpload(rel: string) {
    onInteract?.()
    pendingUploadRel.current = rel
    if (fileInputRef.current) {
      fileInputRef.current.value = ''
      fileInputRef.current.click()
    }
  }

  function handleFileSelected(event: ChangeEvent<HTMLInputElement>) {
    const file = event.target.files?.[0]
    const rel = pendingUploadRel.current
    pendingUploadRel.current = null
    if (!file || !rel) return
    void uploadModelFile(rel, file)
  }

  return (
    <div className="software-details">
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}

      {embeddingErr && !history.canManageIndex && (
        <p className="warning" role="alert">
          Semantic search is unavailable. Check indexing on your Outpost server.
        </p>
      )}

      {embeddingErr && history.canManageIndex && (
        <div className="history-issue">
          <div className="software-warning" role="alert">
            <TriangleAlert size={15} />
            <div className="history-warning-body">
              <p>{describeEmbeddingError(embeddingErr)}</p>
              <details className="history-raw-error">
                <summary>Error details</summary>
                <code>{embeddingErr}</code>
                {embedding && embedding.triedSources.length > 0 && (
                  <small>Tried: {embedding.triedSources.join(', ')}</small>
                )}
              </details>
            </div>
          </div>
          <div className="software-actions history-actions">
            <button
              type="button"
              className="button primary small"
              disabled={saving}
              onClick={() => {
                onInteract?.()
                void retry()
              }}
            >
              <RefreshCw size={13} className={saving ? 'spin' : undefined} />
              {saving ? 'Retrying…' : 'Retry download'}
            </button>
            {embedding?.config.source !== 'hf-mirror' && (
              <button
                type="button"
                className="button small"
                disabled={saving}
                onClick={() => {
                  onInteract?.()
                  void saveConfig({
                    source: 'hf-mirror',
                    customEndpoint: canConfigure ? (embedding?.config.customEndpoint ?? null) : null,
                    proxyUrl: canConfigure ? (embedding?.config.proxyUrl ?? null) : null,
                  })
                }}
              >
                <Globe size={13} />
                Use mirror (hf-mirror.com) &amp; retry
              </button>
            )}
            <button type="button" className="button small" onClick={toggleSettings}>
              <Settings2 size={13} />
              Download settings
            </button>
            <button
              type="button"
              className="button small"
              onClick={() => {
                onInteract?.()
                setShowManual(v => !v)
              }}
            >
              <FolderOpen size={13} />
              Manual / offline setup
            </button>
          </div>
        </div>
      )}

      {downloading && embedding && (
        <div className="history-progress-box" role="status">
          <div className="software-banner">
            <LoaderCircle className="spin" size={15} />
            <span>
              Downloading <code>{embedding.currentFile ?? 'model'}</code>
              {embedding.activeSource ? ` from ${embedding.activeSource}` : ''}
              {embedding.bytesTotal
                ? ` · ${formatByteSize(embedding.bytesDownloaded)} / ${formatByteSize(embedding.bytesTotal)}`
                : ''}
            </span>
            <button type="button" className="link" onClick={toggleSettings}>
              Switch source
            </button>
          </div>
          {downloadPct !== null && (
            <div className="history-bar" aria-label={`Download progress ${downloadPct}%`}>
              <div className="history-bar-fill" style={{ width: `${downloadPct}%` }} />
            </div>
          )}
        </div>
      )}

      {status && (
        <div className="history-overview">
          <div className="history-metrics">
            <span>
              <strong>{formatChunkCount(status.coverage.searchableChunks)}</strong> passages for semantic search
            </span>
            <span>
              <strong>{formatChunkCount(status.coverage.embeddedChunks)}</strong> embedded
              {status.coverage.searchableChunks > 0 ? ` (${pct}%)` : ''}
            </span>
            {embedding && (
              <span className="history-source-pill">
                Source: {sourceLabel(embedding.config, embedding.envEndpoint)}
              </span>
            )}
          </div>
          {embedding && !embeddingErr && (
            <div className="history-overview-links">
              <button type="button" className="link" onClick={toggleSettings}>
                {showSettings ? 'Hide settings' : 'Download settings'}
              </button>
              <button
                type="button"
                className="link"
                onClick={() => {
                  onInteract?.()
                  setShowManual(v => !v)
                }}
              >
                {showManual ? 'Hide model files' : 'Model files'}
              </button>
            </div>
          )}
        </div>
      )}

      {status && status.coverage.pendingChunks > 0 && !embeddingErr && !downloading && (
        <div className="history-bar" aria-label={`Embedding progress ${pct}%`}>
          <div className="history-bar-fill" style={{ width: `${pct}%` }} />
        </div>
      )}

      {showSettings && embedding && (
        <form className="history-config-form" onSubmit={e => void submitSettings(e)}>
          <div className="software-group">
            <h3 className="software-heading">Embedding model download settings</h3>
            <p className="hint">
              Every downloaded file is verified against its pinned SHA-256 checksum for{' '}
              <code>{embedding.modelRepo}</code> before use.
            </p>
            <label className="history-field">
              <span>Download source</span>
              <select value={source} onChange={e => setSource(e.target.value as EmbeddingSourceMode)}>
                <option value="auto">Auto (Hugging Face, fall back to hf-mirror.com)</option>
                <option value="huggingface">Hugging Face (https://huggingface.co)</option>
                <option value="hf-mirror">Mirror (https://hf-mirror.com)</option>
                {canConfigure && <option value="custom">Custom mirror URL</option>}
              </select>
            </label>

            {canConfigure && source === 'custom' && (
              <label className="history-field">
                <span>Custom mirror URL</span>
                <input
                  type="url"
                  required
                  placeholder="https://hf-mirror.com"
                  value={customEndpoint}
                  onChange={e => setCustomEndpoint(e.target.value)}
                />
              </label>
            )}

            {canConfigure ? (
              <label className="history-field">
                <span>HTTP/HTTPS proxy URL (optional)</span>
                <input
                  type="url"
                  placeholder="http://127.0.0.1:7890"
                  value={proxyUrl}
                  onChange={e => setProxyUrl(e.target.value)}
                />
                <small className="hint">
                  Leave blank to connect directly or use the server&apos;s HTTP_PROXY / HTTPS_PROXY environment
                  variables.
                </small>
              </label>
            ) : (
              <p className="hint">
                In hosted mode, custom endpoints and proxies are configured by the server operator via{' '}
                <code>HF_ENDPOINT</code>, <code>HTTPS_PROXY</code>, or <code>OUTPOST_HISTORY_MODEL_DIR</code>.
              </p>
            )}

            <div className="software-actions">
              <button type="submit" className="button primary small" disabled={saving}>
                {saving ? 'Saving…' : 'Save & retry'}
              </button>
              <button type="button" className="button small" onClick={() => setShowSettings(false)}>
                Cancel
              </button>
            </div>
          </div>
        </form>
      )}

      {showManual && embedding && (
        <div className="software-group history-manual">
          <h3 className="software-heading">Model files &amp; offline setup</h3>
          <p className="hint">
            Model directory on server: <code>{embedding.modelDir}</code>
          </p>
          {!canConfigure && (
            <p className="hint">
              Operator env vars: <code>HF_ENDPOINT=https://hf-mirror.com</code>, <code>HTTPS_PROXY=http://…</code>, or{' '}
              <code>OUTPOST_HISTORY_MODEL_DIR=/path/to/model</code>.
            </p>
          )}
          <input ref={fileInputRef} type="file" className="history-file-input" onChange={handleFileSelected} />
          <ul>
            {embedding.files.map(file => {
              const isUploading = uploadingFile === file.rel
              const isDownloadingFile = downloading && embedding.currentFile === file.rel
              const hfUrl = modelDownloadUrl(HUGGINGFACE_ENDPOINT, embedding.modelRepo, embedding.modelRev, file.rel)
              const mirrorUrl = modelDownloadUrl(HF_MIRROR_ENDPOINT, embedding.modelRepo, embedding.modelRev, file.rel)
              return (
                <li
                  key={file.rel}
                  className={`history-file-row ${file.present ? 'installed' : isDownloadingFile ? 'installing' : 'missing'}`}
                >
                  {file.present ? (
                    <Check size={15} />
                  ) : isDownloadingFile ? (
                    <LoaderCircle className="spin" size={15} />
                  ) : (
                    <CircleDashed size={15} />
                  )}
                  <strong className="software-name">
                    <code>{file.rel}</code>
                  </strong>
                  <span>
                    {file.present && file.size !== null
                      ? `Installed · ${formatByteSize(file.size)}`
                      : isDownloadingFile
                        ? `Downloading… · ${formatByteSize(embedding.bytesDownloaded)} / ${formatByteSize(embedding.bytesTotal ?? file.expectedBytes)}`
                        : `Missing · ~${formatByteSize(file.expectedBytes)}`}
                  </span>
                  <div className="software-row-action">
                    <a className="link" href={hfUrl} target="_blank" rel="noreferrer">
                      HF <ExternalLink size={11} />
                    </a>
                    <a className="link" href={mirrorUrl} target="_blank" rel="noreferrer">
                      Mirror <ExternalLink size={11} />
                    </a>
                    {canConfigure && (
                      <button
                        type="button"
                        className="button small"
                        disabled={uploadingFile !== null}
                        onClick={() => triggerFileUpload(file.rel)}
                      >
                        {isUploading ? (
                          <>
                            <LoaderCircle className="spin" size={13} />
                            Verifying…
                          </>
                        ) : (
                          <>
                            <Upload size={13} />
                            {file.present ? 'Replace' : 'Upload'}
                          </>
                        )}
                      </button>
                    )}
                  </div>
                </li>
              )
            })}
          </ul>
        </div>
      )}

      {status && status.machines.length > 0 && (
        <div className="software-group">
          <h3 className="software-heading">Machines</h3>
          <ul>
            {status.machines.map(machine => {
              const hasErr = Boolean(machine.error)
              const rowClass = hasErr ? 'failed' : machine.indexing ? 'installing' : 'installed'
              return (
                <li key={machine.id} className={`history-machine-row ${rowClass}`}>
                  {hasErr ? (
                    <TriangleAlert size={15} />
                  ) : machine.indexing ? (
                    <LoaderCircle className="spin" size={15} />
                  ) : (
                    <Check size={15} />
                  )}
                  <strong className="software-name">{machine.name}</strong>
                  <span
                    className={hasErr ? 'software-row-error' : undefined}
                    title={machine.error ?? machine.warnings.join('; ') ?? undefined}
                  >
                    {hasErr
                      ? machine.error
                      : machine.indexing
                        ? 'Indexing…'
                        : machine.warnings.length > 0
                          ? `Synced (${machine.warnings.length} warning${machine.warnings.length === 1 ? '' : 's'})`
                          : 'Synced'}
                  </span>
                  <code>{machine.host}</code>
                </li>
              )
            })}
          </ul>
        </div>
      )}
    </div>
  )
}

function HistoryRefresh({ history }: { history: HistoryController }) {
  const label = history.canManageIndex ? 'Refresh history index' : 'Reload index status'
  return (
    <button
      className="icon-button"
      aria-label={label}
      title={label}
      disabled={history.refreshing || history.loading}
      onClick={() => void history.refresh()}
    >
      <RefreshCw size={15} className={history.refreshing ? 'spin' : undefined} />
    </button>
  )
}

/** Auto-hiding top card on Machines: hidden when healthy or experiencing normal <1m indexing lag;
 * auto-surfaces on embedding/machine errors, active model downloads, or heavy >1m backlogs. */
export default function HistoryPanel() {
  const history = useWorkspaceHistory()
  const { status, loading, error } = history
  const [expanded, setExpanded] = useState<boolean | null>(null)
  const [pinned, setPinned] = useState(false)
  const [dismissedLag, setDismissedLag] = useState(false)

  const needsAttention = Boolean(error) || historyNeedsAttention(status)
  const downloading = status?.embedding?.state === 'downloading'
  const heavyLag = !dismissedLag && historyHasHeavyLag(status)
  const busy = historyIsBusy(status)
  const ready = !loading && !needsAttention && !busy && status !== null

  // Stay completely hidden when there's nothing urgent or significantly lagging to surface.
  if (!needsAttention && !downloading && !heavyLag && !pinned) return null

  // Errors & active downloads auto-expand; heavy background backlog shows as a quiet 1-line bar.
  const open = expanded ?? (needsAttention || downloading)
  const canDismiss = !needsAttention && !downloading

  return (
    <section
      className={`card software history-panel ${needsAttention ? 'attention' : ready ? 'ready' : ''}`}
      aria-label="History search"
    >
      <div className="software-summary">
        <button className="software-toggle" aria-expanded={open} onClick={() => setExpanded(!open)}>
          {loading || ((busy || heavyLag) && !needsAttention) ? (
            <LoaderCircle className="spin" size={16} />
          ) : needsAttention ? (
            <TriangleAlert size={16} />
          ) : (
            <Check size={16} />
          )}
          <strong>History search</strong>
          <span>{error ? 'Needs attention · Could not load status' : historySummary(status, loading)}</span>
          <ChevronDown size={15} className="chevron" />
        </button>
        <HistoryRefresh history={history} />
        {canDismiss && (
          <button
            className="icon-button"
            aria-label="Hide history search status"
            title="Hide"
            onClick={() => {
              setPinned(false)
              setExpanded(null)
              if (heavyLag) setDismissedLag(true)
            }}
          >
            <X size={15} />
          </button>
        )}
      </div>

      {open && (
        <HistoryDetails
          history={history}
          onInteract={() => {
            setPinned(true)
            setExpanded(true)
          }}
        />
      )}
    </section>
  )
}

/** Keep results mounted while checking indexing progress or changing settings. */
export function HistoryDialog({ onClose }: { onClose: () => void }) {
  const history = useWorkspaceHistory()
  const { status, loading, error } = history
  const { can } = useWorkspace()
  const [settings, setSettings] = useState(false)
  const attention = Boolean(error) || historyNeedsAttention(status)
  return (
    <Dialog
      title="History search"
      drafts={false}
      className="history-dialog"
      onClose={onClose}
      footer={
        <>
          <span className={`history-health ${attention ? 'warning' : ''}`}>
            {attention ? <TriangleAlert size={14} /> : <Database size={14} />}
            {historySummary(status, loading)}
          </span>
          <button className="button small" onClick={() => setSettings(!settings)}>
            {settings ? (
              <>
                <ArrowLeft size={14} />
                Back to search
              </>
            ) : (
              <>
                <Settings2 size={14} />
                {history.canManageIndex ? 'Index & settings' : 'Index status'}
              </>
            )}
          </button>
          <HistoryRefresh history={history} />
        </>
      }
    >
      <div className="history-browser" hidden={settings}>
        <HistorySearch onOpenChat={can.openChat ? onClose : undefined} />
      </div>
      {settings && (
        <div className="history-settings">
          <HistoryDetails history={history} />
        </div>
      )}
    </Dialog>
  )
}
