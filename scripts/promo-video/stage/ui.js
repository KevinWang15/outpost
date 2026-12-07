// DOM building blocks: headings, chips, and recordings in their frames, with the
// pointer and highlight boxes drawn over them.
import { icon } from './icons.js'
import { clamp, easeInOut, easeOut, lerp, prog, style } from './motion.js'

export { icon }

export const heading = ({
  r = 'head',
  x = 104,
  y = 92,
  eyebrow,
  title,
  sub = '',
  width = 760,
  align = 'left',
  small = false,
}) => `
  <div class="head${small ? ' small' : ''}" data-r="${r}" style="left:${x}px;top:${y}px;width:${width}px;text-align:${align}">
    <div class="eyebrow">${eyebrow}</div>
    <h2>${title.replaceAll('\n', '<br>')}</h2>
    ${sub ? `<p>${sub}</p>` : ''}
  </div>`

export const chip = (r, label, iconName, tone = 'blue', small = '') =>
  `<div class="pinchip tone-${tone}" data-r="${r}">${iconName ? icon(iconName, 22, 2.2) : '<i class="dot"></i>'}<span>${label}</span>${small ? `<small>${small}</small>` : ''}</div>`

const cursorSvg =
  '<svg viewBox="0 0 24 24" width="32" height="32"><path d="M4.5 2.8 19.2 13.1l-6.6.9 3.9 7.3-2.7 1.4-3.9-7.4-4.7 4.6z" fill="#fff" stroke="#0b1020" stroke-width="1.6" stroke-linejoin="round"/></svg>'

let pending = []
/** Shows `src` in `img`; the frame is captured once every new image has decoded. */
export function show(img, src) {
  if (img.dataset.src === src) return
  img.dataset.src = src
  img.src = src
  pending.push(img.decode().catch(() => {}))
}
export const decoded = () => {
  const waiting = pending
  pending = []
  return Promise.all(waiting)
}

/**
 * Builds the frame for one recorded clip: a browser window, a phone, or the native
 * app's own window. `width` is the frame's width in pixels on the stage.
 */
export function device(parent, clip, width) {
  const phone = clip.device === 'phone'
  const chrome = clip.device === 'browser' ? 40 : phone ? 52 : 0
  const scale = width / clip.size.width
  const height = Math.round(clip.size.height * scale) + chrome
  const el = document.createElement('div')
  el.className = 'device' + (phone ? ' phone' : '')
  Object.assign(el.style, { width: width + 'px', height: height + 'px', left: '0px', top: '0px' })
  if (chrome && !phone)
    el.insertAdjacentHTML(
      'beforeend',
      '<div class="chrome"><i></i><i></i><i></i><div class="url">127.0.0.1:6620</div></div>',
    )
  if (phone)
    el.insertAdjacentHTML(
      'beforeend',
      '<div class="island"></div><div class="status"><span>9:41</span><span>●●● ▮</span></div>',
    )
  const viewport = document.createElement('div')
  viewport.className = 'viewport'
  viewport.style.top = chrome + 'px'
  el.append(viewport)
  const under = document.createElement('img')
  const over = document.createElement('img')
  viewport.append(under, over)
  const marks = clip.marks.map(() => {
    const mark = document.createElement('div')
    mark.className = 'mark'
    viewport.append(mark)
    return mark
  })
  let cursor, ripple
  if (clip.kind === 'web') {
    cursor = document.createElement('div')
    cursor.className = 'cursor'
    if (phone)
      Object.assign(cursor.style, {
        width: '36px',
        height: '36px',
        borderRadius: '50%',
        background: 'rgba(255,255,255,0.35)',
        border: '2px solid rgba(255,255,255,0.85)',
      })
    else cursor.innerHTML = cursorSvg
    ripple = document.createElement('div')
    ripple.className = 'ripple'
    viewport.append(ripple, cursor)
  }
  parent.append(el)
  return { el, under, over, marks, cursor, ripple, width, height: height - chrome, total: height, clip }
}

/** Draws a clip at time t (seconds of the scene's own clock, as the clip's times are). */
export function drawClip(view, t) {
  const { clip } = view
  const frames = clip.frames
  let index = 0
  while (index + 1 < frames.length && frames[index + 1].t <= t) index++
  if (clip.kind === 'native' && index > 0) {
    // A short dissolve into each new native frame.
    show(view.under, frames[index - 1].src)
    show(view.over, frames[index].src)
    view.over.style.display = 'block'
    view.over.style.opacity = String(clamp((t - frames[index].t) / 0.12))
  } else {
    show(view.under, frames[index].src)
    view.over.style.display = 'none'
  }
  // Boxes around what the narration points at, with the rest dimmed.
  clip.marks.forEach((m, i) => {
    const el = view.marks[i]
    const p = easeOut(prog(t, m.start, 0.35)) * (1 - prog(t, m.end - 0.3, 0.3))
    if (p <= 0) {
      el.style.display = 'none'
      return
    }
    el.style.display = 'block'
    const [x0, y0, x1, y1] = m.rect
    const grow = lerp(1.06, 1, p)
    const w = (x1 - x0) * view.width,
      h = (y1 - y0) * view.height
    Object.assign(el.style, {
      left: x0 * view.width + 'px',
      top: y0 * view.height + 'px',
      width: w + 'px',
      height: h + 'px',
      opacity: String(p),
      transform: `scale(${grow})`,
    })
  })
  if (clip.kind !== 'web') return
  // The pointer eases along each recorded move; clicks leave a ripple.
  const css = clip.css
  let pos = null,
    shown = 0
  for (const m of clip.moves) {
    if (t < m.start) break
    const u = easeInOut(clamp((t - m.start) / Math.max(0.05, m.end - m.start + 0.1)))
    pos = [lerp(m.from[0], m.to[0], u), lerp(m.from[1], m.to[1], u)]
    shown = 1
  }
  const first = clip.moves[0]
  if (first && t < first.start) {
    pos = first.from
    shown = clamp((t - first.start + 0.4) / 0.4)
  }
  if (!pos) {
    view.cursor.style.opacity = '0'
    view.ripple.style.opacity = '0'
    return
  }
  const phone = clip.device === 'phone'
  const px = (pos[0] / css.width) * view.width,
    py = (pos[1] / css.height) * view.height
  const click = clip.clicks.findLast(c => c.t <= t && t - c.t < 0.5)
  const press = click ? clamp(1 - Math.abs((t - click.t) / 0.12 - 1)) : 0
  style(view.cursor, { o: shown, x: px - (phone ? 18 : 6), y: py - (phone ? 18 : 4), s: 1 - press * 0.12 })
  if (click) {
    const r = easeOut(clamp((t - click.t) / 0.45))
    const size = 14 + r * 46
    Object.assign(view.ripple.style, {
      opacity: String(1 - r),
      width: size + 'px',
      height: size + 'px',
      transform: `translate(${(click.x / css.width) * view.width - size / 2}px, ${(click.y / css.height) * view.height - size / 2}px)`,
    })
  } else view.ripple.style.opacity = '0'
}

/** Whether a clip is on screen at t, with its fade in and out. */
export function clipPresence(clip, t, fade = 0.35) {
  return clamp((t - clip.start) / fade) * (1 - clamp((t - clip.end) / fade))
}
