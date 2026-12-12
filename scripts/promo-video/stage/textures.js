// Canvas drawing for what appears inside the 3D world: floating session
// terminals, the screens of the laptop and the phone, and the logo.
import * as THREE from 'three'

export const C = {
  glass: 'rgba(12, 20, 38, 0.92)',
  text: '#dbe6f7',
  dim: '#7d8fb0',
  blue: '#4f8dff',
  cyan: '#2fd6f0',
  mint: '#34d399',
  amber: '#fbbf24',
  red: '#fb5a6e',
}
export const TOOL_COLOR = { Codex: C.cyan, 'Claude Code': '#f6a26b', 'Kimi Code': '#a78bfa' }
const STATUS = {
  working: { label: 'Working', color: C.blue },
  idle: { label: 'Idle', color: C.dim },
  waiting: { label: 'Waiting for you', color: C.amber },
  stopped: { label: 'Disconnected', color: C.red },
  done: { label: 'Needs you', color: C.amber },
  unknown: { label: '?', color: C.dim },
}
const MONO = '"JetBrains Mono", monospace'
const SANS = '"Inter", sans-serif'

function roundRect(ctx, x, y, w, h, r) {
  ctx.beginPath()
  ctx.roundRect(x, y, w, h, r)
}

/** A texture that only uploads again when its drawing state changes. */
export class Painted {
  constructor(width, height, draw) {
    this.canvas = document.createElement('canvas')
    this.canvas.width = width
    this.canvas.height = height
    this.ctx = this.canvas.getContext('2d')
    this.draw = draw
    this.texture = new THREE.CanvasTexture(this.canvas)
    this.texture.colorSpace = THREE.SRGBColorSpace
    this.texture.anisotropy = 4
    this.key = ''
  }
  update(state) {
    const key = JSON.stringify(state, (k, v) => (v instanceof Image ? v.src : v))
    if (key === this.key) return
    this.key = key
    this.ctx.clearRect(0, 0, this.canvas.width, this.canvas.height)
    this.draw(this.ctx, this.canvas.width, this.canvas.height, state)
    this.texture.needsUpdate = true
  }
}

function spinner(ctx, x, y, r, phase, color) {
  ctx.strokeStyle = color
  ctx.lineWidth = r * 0.38
  ctx.lineCap = 'round'
  ctx.beginPath()
  ctx.arc(x, y, r, phase, phase + Math.PI * 1.4)
  ctx.stroke()
}

function statusChip(ctx, x, y, s, phase, scale = 1) {
  const st = STATUS[s.status] ?? STATUS.idle
  const label = s.statusLabel ?? st.label
  ctx.font = `600 ${22 * scale}px ${SANS}`
  const w = ctx.measureText(label).width + 58 * scale
  const h = 40 * scale
  roundRect(ctx, x - w, y, w, h, h / 2)
  ctx.fillStyle = st.color + '26'
  ctx.fill()
  ctx.strokeStyle = st.color + '88'
  ctx.lineWidth = 2
  ctx.stroke()
  const cx = x - w + 22 * scale
  const cy = y + h / 2
  if (s.status === 'working') spinner(ctx, cx, cy, 8 * scale, phase, st.color)
  else {
    ctx.fillStyle = st.color
    ctx.beginPath()
    ctx.arc(cx, cy, 6.5 * scale, 0, Math.PI * 2)
    ctx.fill()
  }
  ctx.fillStyle = st.color
  ctx.textBaseline = 'middle'
  ctx.fillText(label, cx + 18 * scale, cy + 1)
}

/**
 * One coding session as a floating terminal.
 * state: { tool, title, lines: [[text, color?]], typed, status, phase, cursor, alert, question, highlight }
 */
export function drawSession(ctx, w, h, s) {
  const accent = TOOL_COLOR[s.tool] ?? C.blue
  const border = s.alert ? C.red : s.status === 'waiting' || s.status === 'done' ? C.amber : accent
  roundRect(ctx, 6, 6, w - 12, h - 12, 26)
  ctx.fillStyle = C.glass
  ctx.fill()
  ctx.lineWidth = 4
  ctx.strokeStyle = border + (s.highlight ? 'ff' : '99')
  ctx.stroke()
  ctx.save()
  roundRect(ctx, 6, 6, w - 12, 76, 26)
  ctx.clip()
  ctx.fillStyle = 'rgba(255,255,255,0.045)'
  ctx.fillRect(0, 0, w, 82)
  ctx.restore()
  for (let i = 0; i < 3; i++) {
    ctx.fillStyle = ['#ff5f57', '#febc2e', '#28c840'][i] + 'cc'
    ctx.beginPath()
    ctx.arc(40 + i * 28, 44, 8.5, 0, Math.PI * 2)
    ctx.fill()
  }
  ctx.textBaseline = 'middle'
  ctx.font = `700 27px ${SANS}`
  ctx.fillStyle = accent
  ctx.fillText(s.tool, 136, 44)
  const toolWidth = ctx.measureText(s.tool).width
  ctx.font = `500 25px ${SANS}`
  ctx.fillStyle = C.dim
  if (s.title) ctx.fillText(`· ${s.title}`, 136 + toolWidth + 12, 45)
  ctx.font = `400 25px ${MONO}`
  let budget = s.typed ?? Infinity
  let y = 128
  let last = null
  for (const [text, color] of s.lines ?? []) {
    if (budget <= 0) break
    const shown = text.slice(0, budget)
    budget -= text.length
    ctx.fillStyle = color ?? C.text
    ctx.fillText(shown, 40, y)
    last = { x: 40 + ctx.measureText(shown).width, y }
    y += 42
  }
  if (s.cursor && last && Math.floor((s.phase ?? 0) * 1.6) % 2 === 0) {
    ctx.fillStyle = C.text
    ctx.fillRect(last.x + 4, last.y - 15, 13, 28)
  }
  if (s.status) statusChip(ctx, w - 30, h - 70, s, s.phase ?? 0)
  if (s.alert) {
    ctx.font = `700 26px ${SANS}`
    ctx.fillStyle = C.red
    ctx.fillText(s.alert, 40, h - 50)
  }
  if (s.question) {
    ctx.fillStyle = 'rgba(6,10,20,0.62)'
    roundRect(ctx, 6, 6, w - 12, h - 12, 26)
    ctx.fill()
    ctx.font = `800 150px ${SANS}`
    ctx.textAlign = 'center'
    ctx.fillStyle = 'rgba(219,230,247,0.85)'
    ctx.fillText('?', w / 2, h / 2 + 8)
    ctx.textAlign = 'left'
  }
}

/** A laptop screen: an SSH terminal, Outpost Desktop with two panes, or off. */
export function drawScreen(ctx, w, h, s) {
  ctx.fillStyle = '#060a14'
  ctx.fillRect(0, 0, w, h)
  if (s.off) return
  if (s.mode === 'desktop') {
    ctx.fillStyle = '#0b0e16'
    ctx.fillRect(0, 0, w, h)
    ctx.fillStyle = '#161c2a'
    ctx.fillRect(0, 0, w, 70)
    const tabs = s.tabs ?? ['#4ade80', '#fbbf24', '#6aa7ff']
    tabs.forEach((color, i) => {
      ctx.fillStyle = i === 0 ? '#0b0e16' : '#1c2333'
      ctx.fillRect(110 + i * 300, 12, 285, 58)
      ctx.fillStyle = color
      ctx.beginPath()
      ctx.arc(140 + i * 300, 41, 10, 0, Math.PI * 2)
      ctx.fill()
      ctx.fillStyle = 'rgba(201,212,238,0.5)'
      ctx.fillRect(165 + i * 300, 35, 150, 12)
    })
    ctx.fillStyle = '#1e2535'
    ctx.fillRect(w / 2 - 2, 70, 4, h - 70)
    ctx.font = `600 30px ${MONO}`
    const panes = [
      [
        24,
        [
          ['#ff9e6d', 'Claude Code'],
          ['#4ade80', '● Edit writer.ts'],
          ['#6aa7ff', '● Bash make test'],
          ['#c9d4ee', '  ✔ 14 tests pass'],
        ],
      ],
      [
        w / 2 + 24,
        [
          ['#4fd0ff', 'OpenAI Codex'],
          ['#4ade80', '✓ Updated docs'],
          ['#c9d4ee', '• Checking links'],
        ],
      ],
    ]
    for (const [x, rows] of panes)
      rows.forEach(([color, text], i) => {
        ctx.fillStyle = color
        ctx.fillText(text, x, 130 + i * 50)
      })
    const lines = Math.floor((s.phase ?? 0) * 2.2)
    for (let i = 0; i < 9; i++) {
      const width = 160 + ((i * 97 + lines * 53) % 360)
      ctx.fillStyle = 'rgba(201,212,238,0.2)'
      ctx.fillRect(24, 350 + i * 42, width, 12)
      ctx.fillRect(w / 2 + 24, 300 + i * 42, (width * 0.8) | 0, 12)
    }
  } else if (s.mode === 'browser') {
    // The web terminal in a browser: a tab strip, the address bar, then the session.
    ctx.fillStyle = '#0d1628'
    ctx.fillRect(0, 0, w, h)
    ctx.fillStyle = '#1c2436'
    ctx.fillRect(0, 0, w, 120)
    ctx.fillStyle = '#0d1628'
    ctx.fillRect(110, 12, 380, 52)
    ;['#ff5f57', '#febc2e', '#28c840'].forEach((color, i) => {
      ctx.fillStyle = color + 'cc'
      ctx.beginPath()
      ctx.arc(30 + i * 26, 38, 8, 0, Math.PI * 2)
      ctx.fill()
    })
    ctx.textBaseline = 'middle'
    ctx.font = `600 24px ${SANS}`
    ctx.fillStyle = C.text
    ctx.fillText(s.title ?? 'Web terminal', 132, 39)
    ctx.fillStyle = '#121a2a'
    ctx.fillRect(24, 74, w - 48, 36)
    ctx.font = `400 22px ${SANS}`
    ctx.fillStyle = C.dim
    ctx.fillText(s.url ?? '127.0.0.1:6620/terminal', 44, 93)
    ctx.font = `400 30px ${MONO}`
    let y = 172
    for (const [text, color] of s.lines ?? []) {
      ctx.fillStyle = color ?? C.text
      ctx.fillText(text, 36, y)
      y += 50
    }
    if (s.status) statusChip(ctx, w - 30, h - 80, s, s.phase ?? 0, 1.25)
  } else if (s.mode === 'terminal') {
    ctx.fillStyle = '#0d1628'
    ctx.fillRect(0, 0, w, h)
    ctx.fillStyle = '#16223a'
    ctx.fillRect(0, 0, w, 64)
    ctx.textBaseline = 'middle'
    ctx.font = `600 28px ${SANS}`
    ctx.fillStyle = C.dim
    ctx.fillText(s.title ?? 'ssh dev@build-01', 32, 33)
    ctx.font = `400 32px ${MONO}`
    let y = 124
    for (const [text, color] of s.lines ?? []) {
      ctx.fillStyle = color ?? C.text
      ctx.fillText(text, 36, y)
      y += 52
    }
    if (s.status) statusChip(ctx, w - 30, h - 80, s, s.phase ?? 0, 1.25)
  }
  if (s.dim) {
    ctx.fillStyle = `rgba(0,0,0,${s.dim})`
    ctx.fillRect(0, 0, w, h)
  }
}

/** The phone's screen: the web terminal on one session. */
export function drawPhone(ctx, w, h, s) {
  ctx.fillStyle = '#0d1422'
  ctx.fillRect(0, 0, w, h)
  if (s.off) return
  ctx.fillStyle = '#141c2c'
  ctx.fillRect(0, 0, w, 96)
  ctx.fillStyle = '#e8eefc'
  ctx.font = `600 30px ${SANS}`
  ctx.textBaseline = 'middle'
  ctx.fillText('Payments migration', 34, 56)
  ctx.fillStyle = C.mint
  ctx.beginPath()
  ctx.arc(w - 40, 56, 9, 0, Math.PI * 2)
  ctx.fill()
  const rows = ['#ff9e6d', '#c9d4ee', '#4ade80', '#4ade80', '#6aa7ff', '#c9d4ee', '#c9d4ee']
  rows.forEach((color, i) => {
    ctx.fillStyle = color
    ctx.fillRect(34, 150 + i * 54, 150 + ((i * 71) % 230), 16)
  })
  for (let i = 0; i < 5; i++) {
    ctx.fillStyle = '#1b2539'
    ctx.fillRect(22 + i * 98, h - 220, 86, 70)
  }
  ctx.fillStyle = '#18223a'
  ctx.fillRect(22, h - 130, w - 44, 80)
  ctx.fillStyle = '#3b82f6'
  ctx.fillRect(w - 110, h - 122, 78, 64)
}

/** The Outpost logo, once loaded. */
export function drawLogo(ctx, w, h, s) {
  if (s.image) ctx.drawImage(s.image, 0, 0, w, h)
}
