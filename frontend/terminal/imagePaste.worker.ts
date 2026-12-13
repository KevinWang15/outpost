import { maxImageBytes } from '../../shared/images'
import type { ImagePlan } from './imagePaste'

// Never silently turn an animation into its first frame. PNG animation control
// precedes the first IDAT. Decline an unrecognised or excessively long header.
async function canConvert(file: File) {
  if (file.type === 'image/jpeg') return true
  const header = new DataView(await file.slice(0, 64 * 1024).arrayBuffer())
  if (file.type === 'image/webp') {
    const extended = header.getUint32(12) === 0x56503858 // VP8X
    return !extended || (header.getUint8(20) & 2) === 0
  }
  if (file.type !== 'image/png' || header.getUint32(0) !== 0x89504e47) return false
  if (header.getUint32(16) * header.getUint32(20) > 32 * 1024 * 1024) return false
  if (header.getUint8(24) > 8 && file.size <= maxImageBytes) return false
  for (let i = 8; i + 8 <= header.byteLength; i += 12 + header.getUint32(i)) {
    const type = header.getUint32(i + 4)
    if (type === 0x6163544c) return false // acTL
    if (type === 0x49444154) return true // IDAT
  }
  return false
}

async function compress({ file, photo, bandwidth }: ImagePlan): Promise<Blob | null> {
  if (!(await canConvert(file))) return null
  const image = await createImageBitmap(file)
  try {
    if (image.width * image.height > 32 * 1024 * 1024) return null
    let best: Blob = file
    let scale = 1
    const canvas = new OffscreenCanvas(image.width, image.height)
    const context = canvas.getContext('2d')
    if (!context) return null
    const encode = async (type: string) => {
      const blob = await canvas.convertToBlob({ type, quality: 0.88 })
      if (blob.size > 0 && blob.size < best.size) best = blob
    }
    context.drawImage(image, 0, 0)
    if (file.type === 'image/png') await encode('image/png')
    if (photo || (bandwidth && best.size >= 2 * 1024 * 1024) || best.size > maxImageBytes) {
      await encode('image/webp')
      while (best.size > maxImageBytes && (canvas.width > 1 || canvas.height > 1)) {
        scale *= 0.75
        canvas.width = Math.max(1, Math.round(image.width * scale))
        canvas.height = Math.max(1, Math.round(image.height * scale))
        context.imageSmoothingQuality = 'high'
        context.drawImage(image, 0, 0, canvas.width, canvas.height)
        await encode('image/webp')
      }
    }
    return best === file ? null : best
  } finally {
    image.close()
  }
}

self.onmessage = (event: MessageEvent<ImagePlan>) => {
  void compress(event.data).then(
    blob => self.postMessage(blob),
    () => self.postMessage(null),
  )
}
