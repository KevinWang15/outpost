import { MessageChannel, type MessagePort, Worker } from 'node:worker_threads'
import type { Embed } from './embeddings'
import type { HistoryIndex } from './index'

type IndexMethod =
  'catalog' | 'checkpoints' | 'ingest' | 'embedPending' | 'coverage' | 'search' | 'context' | 'readMessage' | 'session'
export interface IndexRequest {
  method: IndexMethod | 'close'
  args: unknown[]
  reply: MessagePort
}
export interface EmbedRequest {
  text: string
  kind: 'query' | 'passage'
  reply: MessagePort
}

// A dedicated reply port also closes if the worker exits during a request.
export function request<T>(
  target: { postMessage(message: unknown, ports: MessagePort[]): void },
  payload: object,
): Promise<T> {
  return new Promise((resolve, reject) => {
    const { port1, port2 } = new MessageChannel()
    port1.once('message', ({ value, error }) => {
      port1.close()
      if (error !== undefined) reject(new Error(error))
      else resolve(value)
    })
    port1.once('close', () => reject(new Error('History worker closed during a request.')))
    try {
      target.postMessage({ ...payload, reply: port2 }, [port2])
    } catch (error) {
      port1.close()
      port2.close()
      reject(error)
    }
  })
}

export async function respond(reply: MessagePort, operation: () => unknown) {
  try {
    reply.postMessage({ value: await operation() })
  } catch (error) {
    reply.postMessage({ error: error instanceof Error ? error.message : String(error) })
  } finally {
    reply.close()
  }
}

export class HistoryIndexClient {
  private worker?: Worker
  private closing?: Promise<void>
  constructor(
    private path: string,
    private secret: string,
    private embed: Embed,
  ) {}

  async call<K extends IndexMethod>(method: K, ...args: Parameters<HistoryIndex[K]>) {
    if (this.closing) throw new Error('History index is closed.')
    if (!this.worker) {
      const source = import.meta.url.endsWith('.ts')
      const worker = new Worker(new URL(source ? './index-worker.ts' : './index-worker.js', import.meta.url), {
        execArgv: source ? ['--import', 'tsx'] : [],
        workerData: { path: this.path, secret: this.secret },
      })
      worker.on('message', ({ reply, text, kind }) => void respond(reply, () => this.embed(text, kind)))
      worker.on('error', error => console.error('History worker failed', error))
      worker.on('exit', () => {
        if (this.worker === worker) this.worker = undefined
      })
      this.worker = worker
    }
    return request<Awaited<ReturnType<HistoryIndex[K]>>>(this.worker, { method, args })
  }

  async close() {
    const worker = this.worker
    this.closing ??= worker
      ? request<void>(worker, { method: 'close', args: [] }).finally(() => worker.terminate())
      : Promise.resolve()
    return this.closing
  }
}

/** Runs local ONNX embeddings on a dedicated worker thread so tokenization and
 * CPU inference never stall the server's HTTP/WebSocket event loop. */
export class EmbedWorkerClient {
  private worker?: Worker
  private closed = false
  constructor(private directory: string) {}

  embed: Embed = (text, kind) => {
    if (this.closed) return Promise.reject(new Error('Embedding worker is closed.'))
    if (!this.worker) {
      const source = import.meta.url.endsWith('.ts')
      const worker = new Worker(new URL(source ? './embed-worker.ts' : './embed-worker.js', import.meta.url), {
        execArgv: source ? ['--import', 'tsx'] : [],
        workerData: { directory: this.directory },
      })
      worker.on('error', error => console.error('Embedding worker failed', error))
      worker.on('exit', () => {
        if (this.worker === worker) this.worker = undefined
      })
      this.worker = worker
    }
    return request<Float32Array>(this.worker, { text, kind })
  }

  async close() {
    this.closed = true
    const worker = this.worker
    this.worker = undefined
    if (worker) await worker.terminate()
  }
}
