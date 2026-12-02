import { AppError } from './errors'

/** Bounded, short-lived buckets for unauthenticated authorization endpoints. */
export class RateLimit {
  private buckets = new Map<string, { count: number; until: number }>()
  consume(key: string, limit: number) {
    const now = Date.now()
    if (this.buckets.size >= 10000) {
      for (const [name, entry] of this.buckets) if (entry.until <= now) this.buckets.delete(name)
      if (this.buckets.size >= 10000 && !this.buckets.has(key))
        throw new AppError('Too many requests. Please try again later.', 429)
    }
    const previous = this.buckets.get(key)
    const bucket = previous && previous.until > now ? previous : { count: 0, until: now + 15 * 60_000 }
    if (bucket.count >= limit) throw new AppError('Too many attempts. Please try again in 15 minutes.', 429)
    bucket.count++
    this.buckets.set(key, bucket)
  }
}

/** Bounded concurrent transfer slots (per account and globally) so buffered transfers cannot exhaust memory. */
export function transferLimiter(perUser: number, globalLimit: number, message: string) {
  const counts = new Map<string, number>()
  let total = 0
  return (userId: string) => {
    if ((counts.get(userId) ?? 0) >= perUser || total >= globalLimit) throw new AppError(message, 429)
    counts.set(userId, (counts.get(userId) ?? 0) + 1)
    total++
    let released = false
    return () => {
      if (released) return
      released = true
      total--
      const remaining = (counts.get(userId) ?? 1) - 1
      if (remaining) counts.set(userId, remaining)
      else counts.delete(userId)
    }
  }
}
