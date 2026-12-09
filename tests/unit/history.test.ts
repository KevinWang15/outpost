import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import {
  describeEmbeddingError,
  embeddingPercent,
  formatByteSize,
  formatChunkCount,
  formatEta,
  historyHasHeavyLag,
  historyIsBusy,
  historyNeedsAttention,
  historySummary,
  modelDownloadUrl,
  sourceLabel,
  type HistoryStatus,
} from '../../shared/history'

function baseStatus(overrides: Partial<HistoryStatus> = {}): HistoryStatus {
  return {
    mode: 'local',
    canConfigure: true,
    coverage: { searchableChunks: 1200, embeddedChunks: 1200, pendingChunks: 0 },
    embeddingRunning: false,
    embeddingError: null,
    embeddingEtaSeconds: null,
    embedding: {
      state: 'ready',
      modelDir: '/state/history-models',
      modelRepo: 'Xenova/multilingual-e5-small',
      modelRev: '761b726dd34fb83930e26aab4e9ac3899aa1fa78',
      activeSource: 'https://huggingface.co',
      currentFile: null,
      bytesDownloaded: 0,
      bytesTotal: null,
      error: null,
      triedSources: [],
      files: [],
      config: { source: 'auto', customEndpoint: null, proxyUrl: null },
      envEndpoint: null,
    },
    machines: [
      {
        id: 'm1',
        name: 'Main 114',
        host: '114.66.27.185',
        checkedAt: '2026-12-09T15:00:00Z',
        error: null,
        warnings: [],
        indexing: false,
      },
    ],
    ...overrides,
  }
}

describe('shared/history helpers', () => {
  it('formats chunk counts, byte sizes, and ETAs cleanly', () => {
    assert.equal(formatChunkCount(42), '42')
    assert.equal(formatChunkCount(1_250), '1.3k')
    assert.equal(formatChunkCount(153_792), '154k')
    assert.equal(formatChunkCount(1_066_010), '1.07M')

    assert.equal(formatByteSize(658), '658 B')
    assert.equal(formatByteSize(16 * 1024), '16 KB')
    assert.equal(formatByteSize(118_308_185), '112.8 MB')

    assert.equal(formatEta(30), '<1m')
    assert.equal(formatEta(125), '~2m')
    assert.equal(formatEta(3600), '~1h')
    assert.equal(formatEta(5400), '~1h 30m')
  })

  it('computes summary, attention, heavy lag, and busy flags accurately', () => {
    const ready = baseStatus()
    assert.equal(historyNeedsAttention(ready), false)
    assert.equal(historyIsBusy(ready), false)
    assert.equal(historyHasHeavyLag(ready), false)
    assert.equal(historySummary(ready, false), 'Ready · 1.2k chunks indexed')

    const errStatus = baseStatus({
      embeddingError: 'Download config.json failed: error sending request for url (https://huggingface.co/...)',
      embedding: { ...baseStatus().embedding!, state: 'error' },
    })
    assert.equal(historyNeedsAttention(errStatus), true)
    assert.equal(historyHasHeavyLag(errStatus), false)
    assert.equal(historySummary(errStatus, false), 'Needs attention · Embedding model unavailable')
    assert.match(describeEmbeddingError(errStatus.embeddingError!), /Keyword and substring search still work/)

    const downloading = baseStatus({
      embedding: {
        ...baseStatus().embedding!,
        state: 'downloading',
        currentFile: 'onnx/model_quantized.onnx',
        bytesDownloaded: 50 * 1024 * 1024,
        bytesTotal: 100 * 1024 * 1024,
      },
    })
    assert.equal(historyNeedsAttention(downloading), false)
    assert.equal(historyIsBusy(downloading), true)
    assert.equal(historySummary(downloading, false), 'Downloading model_quantized.onnx (50.0 MB / 100.0 MB)…')

    // Small everyday lag (< 60s ETA) does not trigger heavy lag surfacing.
    const smallLag = baseStatus({
      coverage: { searchableChunks: 1000, embeddedChunks: 900, pendingChunks: 100 },
      embeddingRunning: true,
      embeddingEtaSeconds: 25,
    })
    assert.equal(historyHasHeavyLag(smallLag), false)
    assert.equal(historySummary(smallLag, false), 'Embedding 90% (900 / 1k chunks)')

    // Heavy lag (> 60s ETA) surfaces with estimated time remaining.
    const heavyLag = baseStatus({
      coverage: { searchableChunks: 1000, embeddedChunks: 250, pendingChunks: 750 },
      embeddingRunning: true,
      embeddingEtaSeconds: 240,
    })
    assert.equal(embeddingPercent(heavyLag.coverage), 25)
    assert.equal(historyIsBusy(heavyLag), true)
    assert.equal(historyHasHeavyLag(heavyLag), true)
    assert.equal(historySummary(heavyLag, false), 'Embedding 25% (250 / 1k chunks) · ~4m remaining')
  })

  it('formats download URLs and source labels', () => {
    assert.equal(
      modelDownloadUrl('https://hf-mirror.com/', 'Xenova/multilingual-e5-small', 'abc', 'onnx/model_quantized.onnx'),
      'https://hf-mirror.com/Xenova/multilingual-e5-small/resolve/abc/onnx/model_quantized.onnx',
    )
    assert.equal(sourceLabel({ source: 'auto' }, null), 'Auto (Hugging Face → hf-mirror.com)')
    assert.equal(sourceLabel({ source: 'auto' }, 'https://hf-mirror.com'), 'Auto (https://hf-mirror.com)')
    assert.equal(sourceLabel({ source: 'hf-mirror' }, null), 'Mirror (hf-mirror.com)')
    assert.equal(sourceLabel({ source: 'custom', customEndpoint: 'https://m.local' }, null), 'Custom (https://m.local)')
  })
})
