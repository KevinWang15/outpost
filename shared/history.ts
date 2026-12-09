// Shared types and pure helpers for workspace History Search status and embedding recovery.
import type { AuthState } from './auth'

export type EmbeddingSourceMode = 'auto' | 'huggingface' | 'hf-mirror' | 'custom'
export type EmbedderState = 'idle' | 'downloading' | 'ready' | 'error'

export interface EmbeddingDownloadConfig {
  source: EmbeddingSourceMode
  customEndpoint?: string | null
  proxyUrl?: string | null
}

export interface EmbeddingConfigInput {
  source: EmbeddingSourceMode
  customEndpoint?: string | null
  proxyUrl?: string | null
}

export interface ModelFileStatus {
  rel: string
  present: boolean
  size: number | null
  expectedBytes: number
  sha256: string | null
}

export interface EmbedderSnapshot {
  state: EmbedderState
  modelDir: string
  modelRepo: string
  modelRev: string
  activeSource: string | null
  currentFile: string | null
  bytesDownloaded: number
  bytesTotal: number | null
  error: string | null
  triedSources: string[]
  files: ModelFileStatus[]
  config: EmbeddingDownloadConfig
  envEndpoint: string | null
}

export interface HistoryCoverage {
  searchableChunks: number
  embeddedChunks: number
  pendingChunks: number
}

export interface HistoryMachineStatus {
  id: string
  name: string
  host: string
  checkedAt: string | null
  error: string | null
  warnings: string[]
  indexing: boolean
}

export interface HistoryStatus {
  mode: AuthState['mode']
  canConfigure: boolean
  coverage: HistoryCoverage
  embeddingRunning: boolean
  embeddingError: string | null
  embeddingEtaSeconds?: number | null
  embedding: EmbedderSnapshot | null
  machines: HistoryMachineStatus[]
}

export const HUGGINGFACE_ENDPOINT = 'https://huggingface.co'
export const HF_MIRROR_ENDPOINT = 'https://hf-mirror.com'
/** Surface background indexing lag on Machines only when catch-up exceeds 1 minute. */
export const HEAVY_LAG_THRESHOLD_SECONDS = 60

export function formatChunkCount(count: number): string {
  if (count >= 1_000_000) return `${(count / 1_000_000).toFixed(2).replace(/\.?0+$/, '')}M`
  if (count >= 10_000) return `${Math.round(count / 1_000)}k`
  if (count >= 1_000) return `${(count / 1_000).toFixed(1).replace(/\.0$/, '')}k`
  return String(count)
}

export function formatByteSize(bytes: number): string {
  if (bytes >= 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024 * 1024)).toFixed(1)} GB`
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`
  if (bytes >= 1024) return `${Math.round(bytes / 1024)} KB`
  return `${bytes} B`
}

export function formatEta(seconds: number): string {
  if (seconds < 60) return '<1m'
  const mins = Math.round(seconds / 60)
  if (mins < 60) return `~${mins}m`
  const hours = Math.floor(mins / 60)
  const remMins = mins % 60
  return remMins > 0 ? `~${hours}h ${remMins}m` : `~${hours}h`
}

export function historyHasHeavyLag(status: HistoryStatus | null): boolean {
  if (!status || status.coverage.pendingChunks <= 0) return false
  if (status.embeddingError || status.embedding?.state === 'error') return false
  const eta = status.embeddingEtaSeconds
  if (typeof eta !== 'number' || !Number.isFinite(eta)) return false
  return eta > HEAVY_LAG_THRESHOLD_SECONDS
}

export function modelDownloadUrl(endpoint: string, repo: string, rev: string, rel: string): string {
  return `${endpoint.replace(/\/+$/, '')}/${repo}/resolve/${rev}/${rel}`
}

export function embeddingPercent(coverage: HistoryCoverage): number {
  if (coverage.searchableChunks <= 0) return 100
  return Math.min(100, Math.floor((coverage.embeddedChunks / coverage.searchableChunks) * 100))
}

export function historyNeedsAttention(status: HistoryStatus | null): boolean {
  if (!status) return false
  if (status.embeddingError || status.embedding?.state === 'error') return true
  return status.machines.some(m => Boolean(m.error))
}

export function historyIsBusy(status: HistoryStatus | null): boolean {
  if (!status) return false
  if (status.embedding?.state === 'downloading') return true
  if (status.embeddingRunning) return true
  return status.machines.some(m => m.indexing && !m.error)
}

export function describeEmbeddingError(raw: string): string {
  const lower = raw.toLowerCase()
  if (lower.includes('checksum mismatch')) {
    return 'A downloaded model file failed SHA-256 verification. Retry or switch to another mirror.'
  }
  if (lower.includes('http 401') || lower.includes('http 403') || lower.includes('http 404')) {
    return 'The configured model endpoint rejected the download request. Check the mirror URL or switch sources.'
  }
  if (
    lower.includes('error sending request') ||
    lower.includes('timed out') ||
    lower.includes('timeout') ||
    lower.includes('dns') ||
    lower.includes('connect') ||
    lower.includes('connection')
  ) {
    return 'Could not reach the model download host (huggingface.co is often blocked or unreachable without a mirror or proxy). Keyword and substring search still work; semantic search is paused until the model is downloaded.'
  }
  return 'The semantic search embedding engine could not initialize. Keyword and substring search still work; semantic search is paused until this is resolved.'
}

export function sourceLabel(config: EmbeddingDownloadConfig, envEndpoint: string | null): string {
  switch (config.source) {
    case 'auto':
      return envEndpoint ? `Auto (${envEndpoint})` : 'Auto (Hugging Face → hf-mirror.com)'
    case 'huggingface':
      return 'Hugging Face (huggingface.co)'
    case 'hf-mirror':
      return 'Mirror (hf-mirror.com)'
    case 'custom':
      return config.customEndpoint ? `Custom (${config.customEndpoint})` : 'Custom mirror'
  }
}

export function historySummary(status: HistoryStatus | null, loading: boolean): string {
  if (!status) return loading ? 'Checking…' : 'Unavailable'
  const failedMachines = status.machines.filter(m => Boolean(m.error))
  const emb = status.embedding
  if (status.embeddingError || emb?.state === 'error') {
    return 'Needs attention · Embedding model unavailable'
  }
  if (failedMachines.length > 0) {
    return failedMachines.length === 1
      ? `Needs attention · ${failedMachines[0].name} sync failed`
      : `Needs attention · ${failedMachines.length} machines failed to sync`
  }
  if (emb?.state === 'downloading') {
    const file = emb.currentFile ? emb.currentFile.split('/').pop() : 'model'
    if (emb.bytesTotal && emb.bytesTotal > 0) {
      return `Downloading ${file} (${formatByteSize(emb.bytesDownloaded)} / ${formatByteSize(emb.bytesTotal)})…`
    }
    return `Downloading ${file}…`
  }
  const { searchableChunks, embeddedChunks, pendingChunks } = status.coverage
  const indexingCount = status.machines.filter(m => m.indexing).length
  const etaSuffix =
    pendingChunks > 0 &&
    typeof status.embeddingEtaSeconds === 'number' &&
    status.embeddingEtaSeconds > HEAVY_LAG_THRESHOLD_SECONDS
      ? ` · ${formatEta(status.embeddingEtaSeconds)} remaining`
      : ''
  if (status.embeddingRunning && pendingChunks > 0) {
    const pct = embeddingPercent(status.coverage)
    return `Embedding ${pct}% (${formatChunkCount(embeddedChunks)} / ${formatChunkCount(searchableChunks)} chunks)${etaSuffix}`
  }
  if (indexingCount > 0) {
    return searchableChunks > 0
      ? `Indexing machines… · ${formatChunkCount(searchableChunks)} chunks${etaSuffix}`
      : 'Indexing machines…'
  }
  if (searchableChunks === 0) return 'Ready · No conversations indexed yet'
  if (pendingChunks > 0) {
    const pct = embeddingPercent(status.coverage)
    return `Indexing ${pct}% (${formatChunkCount(embeddedChunks)} / ${formatChunkCount(searchableChunks)} chunks)${etaSuffix}`
  }
  return `Ready · ${formatChunkCount(searchableChunks)} chunks indexed`
}
