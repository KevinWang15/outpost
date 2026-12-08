import { parentPort, workerData } from 'node:worker_threads'
import { localEmbeddings } from './embeddings'
import { respond, type EmbedRequest } from './index-client'

const embed = localEmbeddings((workerData as { directory: string }).directory)
parentPort!.on('message', ({ text, kind, reply }: EmbedRequest) => {
  void respond(reply, () => embed(text, kind))
})
