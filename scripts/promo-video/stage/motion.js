// Easing, interpolation and DOM helpers. Every animation is a pure function of time.
export const clamp = (value, low = 0, high = 1) => Math.min(high, Math.max(low, value))
export const lerp = (a, b, t) => a + (b - a) * t
export const easeOut = t => 1 - (1 - t) ** 3
export const easeIn = t => t * t * t
export const easeInOut = t => (t < 0.5 ? 4 * t * t * t : 1 - (-2 * t + 2) ** 3 / 2)
export const easeOutBack = (t, s = 1.70158) => (t <= 0 ? 0 : 1 + (s + 1) * (t - 1) ** 3 + s * (t - 1) ** 2)
export const springy = t => (t <= 0 ? 0 : t >= 1 ? 1 : 1 - Math.exp(-7 * t) * Math.cos(9 * t))

/** 0 → 1 over [start, start + length]. */
export const prog = (t, start, length = 0.5) => clamp((t - start) / length)
/** Fades in at `a` and out by `b`. */
export const win = (t, a, b, fadeIn = 0.35, fadeOut = 0.35) =>
  clamp((t - a) / fadeIn) * (1 - clamp((t - (b - fadeOut)) / fadeOut))
/** A quick overshooting entrance. */
export const pop = (t, at, length = 0.5) => easeOutBack(prog(t, at, length), 1.9)

/** Interpolates [time, ...values] keyframes with easeInOut. */
export function track(keys, t) {
  if (t <= keys[0][0]) return keys[0].slice(1)
  for (let i = 1; i < keys.length; i++) {
    if (t <= keys[i][0]) {
      const [t0, ...a] = keys[i - 1]
      const [t1, ...b] = keys[i]
      const k = easeInOut((t - t0) / (t1 - t0))
      return a.map((v, j) => lerp(v, b[j], k))
    }
  }
  return keys.at(-1).slice(1)
}

export function rng(seed) {
  return () => {
    seed |= 0
    seed = (seed + 0x6d2b79f5) | 0
    let r = Math.imul(seed ^ (seed >>> 15), 1 | seed)
    r = (r + Math.imul(r ^ (r >>> 7), 61 | r)) ^ r
    return ((r ^ (r >>> 14)) >>> 0) / 4294967296
  }
}

export const typed = (text, t, start, perSecond = 20) => text.slice(0, Math.max(0, Math.floor((t - start) * perSecond)))

/** Sets an element's opacity and transform in one go. */
export function style(el, { o, x = 0, y = 0, s = 1, r = 0, rx = 0, ry = 0, blur, origin } = {}) {
  if (o !== undefined) {
    el.style.opacity = o
    el.style.visibility = o <= 0.001 ? 'hidden' : 'visible'
  }
  el.style.transform = `translate3d(${x}px, ${y}px, 0) rotateX(${rx}deg) rotateY(${ry}deg) rotate(${r}deg) scale(${s})`
  if (blur !== undefined) el.style.filter = blur > 0.05 ? `blur(${blur}px)` : 'none'
  if (origin) el.style.transformOrigin = origin
}

/** Fades a block up into place at `at`, and out again before `until`. */
export function reveal(
  el,
  t,
  at,
  { until = Infinity, length = 0.55, out = 0.35, y = 30, x = 0, s = 1, blur = 8 } = {},
) {
  const p = easeOut(prog(t, at, length))
  const q = prog(t, until - out, out)
  style(el, {
    o: p * (1 - q),
    x: x * (1 - p),
    y: y * (1 - p) - q * 14,
    s: s + (1 - s) * p,
    blur: blur * (1 - p) + q * 6,
  })
}

/** Centers an element on a projected point of the 3D world. */
export function pin(el, point, { o = 1, s = 1, dx = 0, dy = 0 } = {}) {
  el.style.opacity = point.behind ? 0 : o
  el.style.visibility = o <= 0.001 ? 'hidden' : 'visible'
  el.style.transform = `translate(${point.x + dx}px, ${point.y + dy}px) translate(-50%, -50%) scale(${s})`
}

export function html(markup) {
  const template = document.createElement('template')
  template.innerHTML = markup.trim()
  return template.content.firstElementChild
}

export const refs = root => Object.fromEntries([...root.querySelectorAll('[data-r]')].map(el => [el.dataset.r, el]))
