// Where the promo video's inputs and outputs live. All of it is generated and ignored by Git.
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

export const root = fileURLToPath(new URL('../../', import.meta.url))
export const out = join(root, 'test-results/promo-video')
export const audioDir = join(out, 'audio')
export const recordings = {
  web: join(out, 'recordings/web'),
  native: join(out, 'recordings/native'),
}
