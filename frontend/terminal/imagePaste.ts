import { imageProblem, maxImageBytes } from '../../shared/images'

export const imageQualities = {
  auto: 'Auto',
  original: 'Original',
  bandwidth: 'Optimized for bandwidth',
} as const
type Quality = keyof typeof imageQualities
const preference = 'outpost.terminal.image-paste-quality'
let fallback: Quality = 'auto'

export function imageQuality(): Quality {
  try {
    const value = localStorage.getItem(preference)
    if (value === 'auto' || value === 'original' || value === 'bandwidth') return value
  } catch {
    // Private browsing may block storage.
  }
  return fallback
}

export function setImageQuality(value: string) {
  if (value !== 'auto' && value !== 'original' && value !== 'bandwidth') return
  fallback = value
  try {
    localStorage.setItem(preference, value)
  } catch {
    // Keep the setting for this tab.
  }
}

// Only the local decoder may see oversized inputs. The wire limit stays at 16 MiB.
export function pasteProblem(file: File, quality = imageQuality()) {
  if (file.size <= maxImageBytes) return imageProblem(file)
  const problem = imageProblem({ type: file.type, size: 1 })
  if (problem) return problem
  if (quality === 'original') return 'The original exceeds 16 MiB. Choose Auto to paste a smaller copy.'
  if (file.size > 128 * 1024 * 1024) return 'Clipboard images must be at most 128 MiB.'
  if (file.type === 'image/gif') return 'Paste a GIF of 16 MiB or less.'
  return null
}

export function imagePlan(file: File, quality: Quality, remote: boolean) {
  if (quality === 'original' || file.size < 2 * 1024 * 1024 || file.type === 'image/gif') return null
  const bandwidth = quality === 'bandwidth'
  const photo = remote && file.type === 'image/jpeg' && file.size >= 8 * 1024 * 1024
  if (
    !bandwidth &&
    !photo &&
    file.size <= maxImageBytes &&
    (file.type !== 'image/png' || (!remote && file.size >= 8 * 1024 * 1024))
  )
    return null
  return { file, bandwidth, photo }
}

export type ImagePlan = NonNullable<ReturnType<typeof imagePlan>>

export async function prepareImage(file: File, signal: AbortSignal): Promise<File> {
  const quality = imageQuality()
  const problem = pasteProblem(file, quality)
  if (problem) throw new Error(problem)
  const plan = imagePlan(file, quality, !['localhost', '127.0.0.1', '[::1]'].includes(location.hostname))
  if (!plan) return file
  signal.throwIfAborted()
  try {
    const worker = new Worker(new URL('./imagePaste.worker.ts', import.meta.url), { type: 'module' })
    try {
      const result = await new Promise<Blob | null>((resolve, reject) => {
        worker.onmessage = event => resolve(event.data)
        worker.onerror = () => resolve(null)
        worker.onmessageerror = () => resolve(null)
        signal.onabort = () => reject(signal.reason)
        worker.postMessage(plan)
      })
      if (result && result.size < file.size && result.size > 0 && result.size <= maxImageBytes)
        return new File([result], file.name, { type: result.type })
    } finally {
      signal.onabort = null
      worker.terminate()
    }
  } catch {
    signal.throwIfAborted()
    // Browsers without worker canvas support can still paste in-limit originals.
  }
  if (file.size > maxImageBytes) throw new Error('Could not reduce this image to 16 MiB. Try uploading it as a file.')
  return file
}
