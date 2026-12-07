// Scene choreography. Each scene builds its DOM once and exposes update(t, w, r),
// where t is seconds since the scene started and w is the 3D world. Timings come
// from `cue`: the moment the narration says a phrase.
import * as THREE from 'three'
import { C } from './textures.js'
import {
  clamp,
  easeIn,
  easeInOut,
  easeOut,
  easeOutBack,
  lerp,
  pin,
  pop,
  prog,
  reveal,
  style,
  track,
  win,
} from './motion.js'
import { chip, clipPresence, device, drawClip, heading, icon } from './ui.js'

const V = (x, y, z) => new THREE.Vector3(x, y, z)
const WORK = {
  'Claude Code': [
    ['› Move ledger writes to the new schema', '#ffffff'],
    ['• Read migrations/0042_ledger.sql'],
    ['• Edit src/ledger/writer.ts +51 -19'],
    ['• Running the migration tests', C.cyan],
  ],
  Codex: [
    ['› Rewrite the getting started guide', '#ffffff'],
    ['• Updated docs/getting-started.md'],
    ['• Added docs/images/first-run.png'],
    ['• Checking 38 links', C.cyan],
  ],
  'Kimi Code': [
    ['› Why does reindexing slow down?', '#ffffff'],
    ['• Read src/index/batch.rs'],
    ['• Ran cargo bench --bench reindex'],
    ['• Comparing flush strategies', C.mint],
  ],
}
const TITLES = { 'Claude Code': 'Payments migration', Codex: 'Open-source docs', 'Kimi Code': 'Search indexer' }
// Which coding tools run on which machine.
const LAYOUT = [
  ['Codex', 'Claude Code'],
  ['Claude Code', 'Kimi Code', 'Codex'],
  ['Kimi Code', 'Claude Code'],
]
const HOSTS = [
  ['Home workstation', 'workstation'],
  ['gpu-02', 'GPU box'],
  ['build-01', 'cloud server'],
]
const hostChip = i => `<div class="host" data-r="host${i}"><b>${HOSTS[i][0]}</b> · ${HOSTS[i][1]}</div>`

function panelState(tool, t, { status = 'working', typedFrom = -10, perSecond = 28, ...rest } = {}) {
  return {
    tool,
    title: TITLES[tool],
    lines: WORK[tool],
    typed: Math.floor((t - typedFrom) * perSecond),
    status,
    phase: t * 5,
    cursor: true,
    ...rest,
  }
}

/** Where panel j of a machine floats: an arc above it. */
function panelSlot(machine, j, count, t, { radius = 2.7, height = 4.6, bob = 0.12 } = {}) {
  const spread = count === 1 ? 0 : (j / (count - 1) - 0.5) * 2.1
  const p = machine.group.position
  return V(
    p.x + Math.sin(spread * 0.55) * radius * 0.95,
    p.y + height + Math.cos(spread * 1.1) * 0.55 + Math.sin(t * 1.3 + j * 2 + p.x) * bob,
    p.z + Math.cos(spread * 0.55) * 0.9 - 0.4,
  )
}

function placePanels(w, t, appear, opts = {}) {
  w.machines.forEach((machine, i) => {
    if (opts.only && !opts.only.includes(i)) return
    LAYOUT[i].forEach((tool, j) => {
      const panel = machine.panels[j]
      const at = appear(i, j)
      const p = clamp((t - at) / 0.6)
      if (p <= 0) return
      const slot = panelSlot(machine, j, LAYOUT[i].length, t, opts)
      panel.group.position.copy(slot)
      panel.group.position.y -= (1 - easeOut(p)) * 1.4
      panel.group.lookAt(w.camera.position.x * 0.6 + slot.x * 0.4, slot.y - 0.5, w.camera.position.z)
      const state = typeof opts.state === 'function' ? opts.state(i, j, tool) : {}
      panel.show(panelState(tool, t, { typedFrom: at + 0.2, ...state }), {
        opacity: easeOut(p) * (opts.opacity ?? 1),
        scale: (0.6 + 0.4 * easeOutBack(p)) * (opts.scale ?? 0.95),
        glow: state.glow ?? 0.3,
        glowColor: state.glowColor,
      })
    })
  })
}

function showMachines(w, t, { from = -5, stagger = 0.22, rise = 0.8, only, alert = [] } = {}) {
  w.machines.forEach((m, i) => {
    if (only && !only.includes(i)) return
    const p = clamp((t - from - i * stagger) / rise)
    if (p <= 0) return
    m.group.visible = true
    m.group.position.y = m.home.y - (1 - easeOut(p)) * 4
    m.group.scale.setScalar(0.4 + 0.6 * easeOutBack(p, 1.2))
    w.animateMachine(m, t, { alert: alert.includes(i) && Math.floor(t * 4) % 2 === 0 })
  })
}

function pinHosts(w, r, t, at = -5) {
  w.machines.forEach((m, i) => {
    if (!m.group.visible) return
    pin(r[`host${i}`], w.project(m.group.position.clone().add(V(0, -0.45, 1.2))), {
      o: easeOut(prog(t, at + i * 0.12, 0.4)),
    })
  })
}

/** A dim, slowly moving 3D backdrop for scenes that show recordings. */
function backdrop(w, t, { orbit = 0, height = 7, distance = 24, exposure = 0.55, offset = 0 } = {}) {
  const a = orbit + t * 0.025
  w.setCamera([Math.sin(a) * distance, height, Math.cos(a) * distance], [0, 3, 0], 34, offset)
  w.renderer.toneMappingExposure = exposure
  showMachines(w, t)
  placePanels(w, t, () => -5, { opacity: 0.85 })
}

/** Builds the frames for a scene's clips, sized to `width` (a number, or per clip). */
function frames(scene, root, width) {
  return scene.clips.map((clip, i) => device(root, clip, typeof width === 'function' ? width(clip, i) : width))
}

/** Shows one clip in its frame at a position, with an entrance from `from`. */
function placeClip(
  view,
  t,
  { x, y, ry = 0, rx = 0, s = 1, from = { x: 80, ry: -10 }, fade = 0.35, until, slide = true },
) {
  const clip = view.clip
  const o = clipPresence(until === undefined ? clip : { ...clip, end: until }, t, fade)
  if (o <= 0) {
    view.el.style.visibility = 'hidden'
    view.el.style.opacity = 0
    return
  }
  const enter = easeOut(prog(t, clip.start, 0.7))
  const leave = slide ? easeIn(prog(t, until ?? clip.end, fade)) : 0
  style(view.el, {
    o,
    x: x + (1 - enter) * (from.x ?? 0) - leave * 40,
    y: y + (1 - enter) * (from.y ?? 0),
    ry: ry + (1 - enter) * (from.ry ?? 0),
    rx: rx + (1 - enter) * (from.rx ?? 0),
    s: s * lerp(from.s ?? 0.96, 1, enter),
  })
  drawClip(view, t)
}

const centered = (view, cx, cy) => ({ x: cx - view.width / 2, y: cy - view.total / 2 })

/**
 * Clips that follow each other in one frame. Only the first enters; each later
 * one dissolves in on top of the one before, which stays until it is covered, so
 * the frame never empties or jumps between clips.
 */
function placeInSequence(views, view, t, i, spot) {
  const next = views[i + 1]?.clip
  placeClip(view, t, {
    ...spot,
    from: i === 0 ? spot.from : { s: 1 },
    fade: i === 0 ? 0.35 : 0.3,
    until: next ? next.start + 0.3 : undefined,
    slide: !next,
  })
}

// ------------------------------------------------------------------ 1 · HOOK

function hook(scene) {
  const cue = scene.cues
  return {
    chapter: 'Coding today',
    markup: `
      <div class="kinetic" data-r="k1" style="top:640px">Coding agents changed<br>how we <em>build software.</em></div>
      <div class="kinetic" data-r="k2" style="top:640px">They work for <em>hours</em><br>on their own.</div>
      ${[0, 1, 2].map(hostChip).join('')}
      ${heading({ x: 104, y: 92, eyebrow: 'Where agents work', title: 'On remote machines.\n<em>Usually more than one.</em>', width: 1100 })}`,
    update(t, w, r) {
      // Close on one working agent, then back far enough to see three machines.
      const cam = track(
        [
          [0, 0, 4.4, 6.6],
          [cue.hours, 0, 4.5, 8.8],
          [cue.machine, 0.4, 5.2, 14],
          [cue.gpu, 0, 8, 22],
          [scene.duration, 1.2, 8.6, 24.5],
        ],
        t,
      )
      const look = track(
        [
          [0, 0, 4.2, 0],
          [cue.machine, 0, 4.1, 0],
          [cue.gpu, 0, 4.2, 0],
          [scene.duration, 0, 4.3, 0],
        ],
        t,
      )
      w.setCamera(cam, look, 34)
      w.renderer.toneMappingExposure = 0.25 + 0.8 * easeOut(prog(t, 0, 1.2))
      reveal(r.k1, t, 0.1, { until: cue.hours - 0.15, length: 0.6, y: 40 })
      reveal(r.k2, t, cue.hours - 0.1, { until: cue.machine - 0.1, length: 0.5, y: 30 })
      const tools = ['Codex', 'Claude Code', 'Kimi Code']
      const centre = w.machines[1]
      tools.forEach((tool, j) => {
        const at = [cue.codex, 0, cue.kimi][j] - 0.2
        const p = clamp((t - at) / 0.6)
        if (p <= 0) return
        const panel = w.machines[j].panels[0]
        // Free-floating at first, the three agents settle onto machines.
        const settle = easeInOut(prog(t, cue.machine - 0.3, 1.6))
        const free = V((j - 1) * 2.9, 4.3 + Math.sin(t * 1.2 + j) * 0.08, 0.6 - Math.abs(j - 1) * 0.5)
        const target = panelSlot(w.machines[j], 0, 1, t, { height: 4.9 })
        const pos = free.clone().lerp(target, settle)
        panel.group.position.copy(pos)
        panel.group.position.y -= (1 - easeOut(p)) * 0.8
        panel.group.lookAt(w.camera.position.x * 0.5, pos.y - 0.3, w.camera.position.z)
        const busy = t > cue.hours && t < cue.machine
        panel.show(panelState(tool, t, { typedFrom: at + 0.3, perSecond: busy ? 60 : 28 }), {
          opacity: easeOut(p),
          scale: (0.55 + 0.45 * easeOutBack(p)) * 0.95,
          glow: 0.35 + (busy ? 0.25 : 0),
        })
      })
      centre.group.visible = false
      showMachines(w, t, { from: cue.machine - 0.2, stagger: 0.25 })
      w.machines.forEach((m, i) => {
        if (!m.group.visible) return
        const at = [cue.workstation, cue.gpu, cue.cloud][i]
        pin(r[`host${i}`], w.project(m.group.position.clone().add(V(0, -0.45, 1.2))), { o: easeOut(prog(t, at, 0.4)) })
        for (let j = 1; j < LAYOUT[i].length; j++) {
          const start = cue.more + (i * 2 + j) * 0.14
          const p = clamp((t - start) / 0.5)
          if (p <= 0) continue
          const panel = m.panels[j]
          const slot = panelSlot(m, j, LAYOUT[i].length, t, { height: 4.9 })
          panel.group.position.copy(slot)
          panel.group.lookAt(w.camera.position.x * 0.5, slot.y - 0.3, w.camera.position.z)
          panel.show(panelState(LAYOUT[i][j], t, { typedFrom: start }), {
            opacity: easeOut(p),
            scale: (0.5 + 0.5 * easeOutBack(p)) * 0.9,
          })
        }
      })
      // The first panel of each machine keeps its place once settled.
      w.machines.forEach((m, i) => {
        if (!m.group.visible || t < cue.machine + 1.3) return
        const panel = m.panels[0]
        const slot = panelSlot(m, 0, LAYOUT[i].length, t, { height: 4.9 })
        panel.group.position.lerp(slot, easeInOut(prog(t, cue.more, 0.6)))
      })
      reveal(r.head, t, cue.more - 0.2, { length: 0.6 })
      w.floor.material.uniforms.uPulse.value = t > cue.machine - 0.2 ? clamp((t - cue.machine + 0.2) / 2.6) : 0
    },
  }
}

// ------------------------------------------------------------------ 2 · FRICTION

function friction(scene) {
  const cue = scene.cues
  const items = [
    ['wifi-off', 'The connection drops', 'and the agent goes down with it.'],
    ['image-off', "Screenshots don't paste", 'into a remote terminal.'],
    ['circle-help', 'Which one needs you?', 'Sessions on every machine.'],
  ]
  return {
    chapter: 'The problem',
    markup: `
      ${heading({ x: 104, y: 96, eyebrow: 'Reaching your agents', title: 'Still rough.', width: 700 })}
      <div class="list" data-r="list" style="left:104px;top:330px;width:640px">
        ${items.map(([ic, a, b], i) => `<div class="item" data-r="i${i}"><span class="num">${icon(ic, 28)}</span><div>${a}<small>${b}</small></div></div>`).join('')}
      </div>
      ${chip('lost', 'Connection lost', 'wifi-off', 'red')}
      ${chip('stopped', 'Agent stopped', 'triangle-alert', 'red')}
      <img class="flyimg" data-r="img" src="/docs/images/workspace.png">
      <div class="keycap" data-r="keys"><span>Ctrl</span><span>V</span></div>
      ${chip('nope', 'Image paste not supported', 'image-off', 'red')}
      ${[0, 1, 2].map(hostChip).join('')}
      <div class="statement" data-r="cost" style="top:130px;font-size:76px">An agent left waiting<br>gets <em>nothing done.</em></div>`,
    update(t, w, r) {
      const act = t < cue.screenshot - 0.3 ? 1 : t < cue.sessions - 0.25 ? 2 : 3
      const cam = track(
        [
          [0, 6.6, 4.8, 15],
          [cue.screenshot - 0.4, 6.2, 4.4, 14],
          [cue.screenshot, 4.6, 3.6, 11.5],
          [cue.sessions - 0.3, 4.6, 3.4, 11.2],
          [cue.sessions, 3.4, 8, 24],
          [scene.duration, 2.6, 8.6, 26],
        ],
        t,
      )
      const look = track(
        [
          [0, 5.2, 2.6, 0.5],
          [cue.screenshot - 0.4, 5.2, 2.6, 0.5],
          [cue.screenshot, 3.4, 1.9, 2.5],
          [cue.sessions - 0.3, 3.4, 1.9, 2.5],
          [cue.sessions, 3.6, 3.6, 0],
          [scene.duration, 3.6, 3.8, 0],
        ],
        t,
      )
      w.setCamera(cam, look, 34, 0.16 * easeInOut(prog(t, cue.sessions - 0.3, 0.7)))
      w.renderer.toneMappingExposure = 1.05 - 0.45 * prog(t, cue.costs - 0.2, 0.8)
      reveal(r.head, t, 0.1, { until: cue.costs - 0.1, length: 0.5 })
      reveal(r.list, t, 0.25, { until: cue.costs - 0.1, length: 0.6, x: -30, y: 0 })
      const on = [cue.drops, cue.screenshot, cue.sessions]
      on.forEach((at, i) => {
        r[`i${i}`].classList.toggle('on', t >= at - 0.1 && (i === 2 || t < on[i + 1] - 0.1))
        r[`i${i}`].style.opacity = t < at - 0.1 ? 0.45 : 1
      })

      const laptop = w.devices.laptop
      const machine = w.machines[0]
      const lp = V(4.4, 0, 4.2)
      laptop.group.visible = act < 3
      laptop.group.position.copy(lp)
      laptop.group.rotation.y = 0.5
      laptop.hinge.rotation.x = -0.24
      const dropped = t > cue.drops
      laptop.screen.update({
        mode: 'terminal',
        title: 'ssh dev@build-01',
        lines: [
          ['$ claude', C.dim],
          ['› Move ledger writes to the new schema', '#fff'],
          ['• Running the migration tests'],
          dropped ? ['Connection to build-01 closed.', C.red] : ['• 14 of 23 tests pass'],
        ],
        status: t > cue.down ? 'stopped' : 'working',
        phase: t * 5,
        dim: act === 2 ? 0.25 : 0,
      })
      machine.group.visible = true
      machine.group.position.set(act < 3 ? 9.6 : machine.home.x, 0, act < 3 ? -1 : 0)
      machine.group.scale.setScalar(1)
      w.animateMachine(machine, t, { alert: act === 1 && t > cue.down })
      if (act === 1) {
        const a = lp.clone().add(V(0, 1.8, -0.6))
        const b = machine.group.position.clone().add(V(0, 3, 0.4))
        w.beams[0].show({
          a,
          b,
          lift: 2.2,
          draw: easeOut(prog(t, 0.2, 1)),
          gap: dropped
            ? [0.5 - 0.3 * easeOut(prog(t, cue.drops, 0.5)), 0.5 + 0.3 * easeOut(prog(t, cue.drops, 0.5))]
            : null,
          color: dropped ? C.red : C.cyan,
          pulse: dropped ? null : t * 0.6,
          opacity: 1 - 0.6 * prog(t, cue.drops + 0.8, 1),
        })
        if (dropped)
          w.sparks.add({
            origin: a
              .clone()
              .lerp(b, 0.5)
              .add(V(0, 1.1, 0)),
            age: t - cue.drops,
            seed: 11,
            count: 180,
            speed: 4,
            hex: C.red,
          })
        const panel = machine.panels[0]
        const slot = panelSlot(machine, 0, 1, t, { height: 4.7 })
        panel.group.position.copy(slot)
        panel.group.lookAt(w.camera.position)
        const stopped = t > cue.down
        panel.show(
          panelState('Claude Code', t, {
            typedFrom: -5,
            status: stopped ? 'stopped' : 'working',
            alert: stopped ? 'Session ended' : undefined,
          }),
          {
            opacity: 1,
            scale: 0.9,
            glow: stopped ? 0.55 : 0.3,
            glowColor: stopped ? '#e11d48' : '#3b82f6',
          },
        )
      }
      pin(r.lost, w.project(V(7, 4.6, 1.6)), {
        o: act === 1 ? pop(t, cue.drops + 0.1) : 0,
        s: 0.6 + 0.4 * pop(t, cue.drops + 0.1),
        dy: -40,
      })
      pin(r.stopped, w.project(V(9.6, 6.6, -1)), {
        o: act === 1 ? pop(t, cue.down) : 0,
        s: 0.6 + 0.4 * pop(t, cue.down),
      })

      // A screenshot flies at the remote terminal and bounces off.
      const screen = w.project(lp.clone().add(V(-0.3, 1.2, -1.1)))
      if (act === 2) {
        const p2 = prog(t, cue.screenshot - 0.15, 1.9)
        const fly = easeInOut(clamp(p2 / 0.55))
        const bounce = clamp((p2 - 0.55) / 0.45)
        const x = lerp(1500, screen.x - 180, fly) + bounce * 260
        const y = lerp(320, screen.y - 140, fly) - Math.sin(bounce * Math.PI) * 120 + bounce * 30
        style(r.img, { o: (1 - bounce * 0.4) * clamp(p2 * 6), x, y, s: lerp(1, 0.55, fly), r: bounce * 14 })
        r.img.style.filter = bounce > 0 ? `grayscale(${bounce}) brightness(${1 - bounce * 0.3})` : 'none'
        pin(
          r.keys,
          { x: screen.x + 330, y: screen.y + 60 },
          {
            o: win(t, cue.screenshot + 0.1, cue.sessions - 0.4, 0.25, 0.25),
            s: 0.9 + 0.1 * pop(t, cue.screenshot + 0.1),
          },
        )
        pin(
          r.nope,
          { x: screen.x + 60, y: screen.y - 250 },
          {
            o: pop(t, cue.paste + 0.2) * (1 - prog(t, cue.sessions - 0.5, 0.25)),
            s: 0.7 + 0.3 * pop(t, cue.paste + 0.2),
          },
        )
      } else {
        r.img.style.opacity = 0
        r.keys.style.opacity = 0
        r.nope.style.opacity = 0
      }

      // Sessions everywhere, all unknown; one has been waiting.
      if (act === 3) {
        showMachines(w, t, { from: cue.sessions - 0.3, stagger: 0.1, rise: 0.45 })
        placePanels(w, t, (i, j) => cue.sessions - 0.1 + (i * 3 + j) * 0.08, {
          state: (i, j) => {
            const waiting = i === 1 && j === 1
            const known = t > cue.waiting - 0.3 + (i + j) * 0.06
            return {
              question: known && !waiting,
              status: waiting && known ? 'waiting' : 'unknown',
              highlight: waiting && known,
              glow: waiting && known ? 0.5 + 0.35 * Math.sin(t * 6) : 0.25,
              glowColor: waiting && known ? '#f59e0b' : '#3b82f6',
            }
          },
        })
        pinHosts(w, r, t, cue.sessions + 0.2)
        ;[0, 1, 2].forEach(i => (r[`host${i}`].style.opacity *= 1 - prog(t, cue.costs - 0.2, 0.4)))
      } else [0, 1, 2].forEach(i => (r[`host${i}`].style.opacity = 0))
      reveal(r.cost, t, cue.nothing - 0.6, { length: 0.6, y: 30 })
    },
  }
}

// ------------------------------------------------------------------ 3 · REVEAL

function revealScene(scene) {
  const cue = scene.cues
  return {
    chapter: 'Meet Outpost',
    markup: `<div class="brand" data-r="brand" style="top:700px"><div class="name">Outpost</div><div class="tag" data-r="tag">All of that, fixed.</div></div>`,
    update(t, w, r) {
      w.setCamera([0, 4.2, lerp(13, 12, easeInOut(prog(t, 0, scene.duration)))], [0, 4.2, 0], 34)
      // The logo blooms on the music's entry.
      const logoIn = easeOutBack(prog(t, cue.meet - 0.25, 0.8), 1.4)
      w.logo.visible = true
      w.logo.position.set(0, 5.0, 0)
      w.logo.scale.setScalar(Math.max(0.001, logoIn))
      w.logo.lookAt(w.camera.position)
      w.logo.rotateZ((1 - easeOut(prog(t, cue.meet - 0.25, 1))) * -0.6)
      w.ring.scale.setScalar(1 + prog(t, cue.meet, 1.3) * 2.8)
      w.ring.material.opacity = (1 - prog(t, cue.meet, 1.3)) * 0.9
      w.logoGlow.material.opacity = 0.85
      w.renderer.toneMappingExposure = 1.05 + 0.55 * Math.exp(-((t - cue.meet - 0.25) ** 2) * 6)
      if (t > cue.meet - 0.1)
        w.sparks.add({
          origin: V(0, 5, 0),
          age: t - cue.meet + 0.1,
          seed: 41,
          count: 300,
          speed: 6.5,
          gravity: -0.6,
          life: 2,
          hex: '#7cc4ff',
        })
      reveal(r.brand, t, cue.meet + 0.1, { length: 0.5 })
      reveal(r.tag, t, cue.fixes - 0.1, { length: 0.5, y: 16 })
      w.floor.material.uniforms.uPulse.value = t > cue.meet ? clamp((t - cue.meet) / 2.4) : 0
    },
  }
}

// ------------------------------------------------------------------ 4 · HOW IT WORKS

function how(scene) {
  const cue = scene.cues
  return {
    chapter: 'How it works',
    markup: `
      ${[0, 1, 2].map(i => chip(`svc${i}`, 'Outpost service', 'square-terminal', 'cyan')).join('')}
      ${chip('srv', 'Outpost server', 'network', 'blue', 'local or hosted')}
      ${chip('lap', 'Outpost Desktop', 'laptop', 'blue')}
      ${chip('ph', 'Web terminal', 'smartphone', 'blue')}
      ${chip('keeps', 'Sessions run on the machine', 'loader-circle', 'cyan')}
      ${[0, 1, 2].map(hostChip).join('')}`,
    update(t, w, r) {
      const cam = track(
        [
          [0, 0, 10, 30],
          [cue.server, -2, 10.5, 30],
          [scene.duration, 2.5, 9.5, 28.5],
        ],
        t,
      )
      w.setCamera(cam, [0, 2.4, 3], 36)
      w.renderer.toneMappingExposure = 1.0
      // The middle machine steps back to leave room for the server in front of it.
      w.machines[1].home.z = -3.5
      showMachines(w, t, { from: -5 })
      pinHosts(w, r, t, -5)
      placePanels(w, t, (i, j) => cue.sessions + (i * 3 + j) * 0.09, { state: () => ({ status: 'working' }) })
      w.machines.forEach((m, i) =>
        pin(r[`svc${i}`], w.project(m.group.position.clone().add(V(0, 1.9, 1.3))), {
          o: pop(t, cue.service + i * 0.12) * (1 - prog(t, cue.sessions + 1, 0.4)),
          s: 0.7 + 0.3 * pop(t, cue.service + i * 0.12),
        }),
      )
      const keepAt = w.machines[1].group.position.clone().add(V(0, 7.6, 0))
      pin(r.keeps, w.project(keepAt), {
        o: pop(t, cue.sessions + 0.6) * (1 - prog(t, cue.server - 0.3, 0.3)),
        s: 0.7 + 0.3 * pop(t, cue.sessions + 0.6),
      })
      const hubPos = V(0, 1.1, 4.4)
      const hubIn = easeOutBack(prog(t, cue.server - 0.2, 0.8), 1.3)
      w.server.group.visible = hubIn > 0
      w.server.group.position.set(hubPos.x, hubPos.y + Math.sin(t * 1.1) * 0.08, hubPos.z)
      w.server.group.scale.setScalar(Math.max(0.001, hubIn * 0.85))
      w.server.group.rotation.y = t * 0.25
      w.animateServer(t)
      pin(r.srv, w.project(hubPos.clone().add(V(0, -1.4, 1.6))), { o: easeOut(prog(t, cue.server + 0.4, 0.4)) })
      w.machines.forEach((m, i) => {
        const start = cue.server + 0.3 + i * 0.15
        w.beams[i].show({
          a: m.group.position.clone().add(V(0, 3.4, 0.3)),
          b: hubPos.clone().add(V(0, 0.4, 0)),
          lift: 1.4,
          draw: easeInOut(prog(t, start, 0.8)),
          pulse: t * 0.5 + i * 0.3,
          opacity: prog(t, start, 0.2) * 0.9,
        })
      })
      // The laptop and the phone connect through the server.
      const { laptop, phone } = w.devices
      const lp = V(-5.4, 0, 9.5)
      const pp = V(5.4, 1.4, 9.5)
      const li = easeOutBack(prog(t, cue.desktop - 0.3, 0.7), 1.2)
      const pi = easeOutBack(prog(t, cue.phone - 0.3, 0.7), 1.2)
      laptop.group.visible = li > 0
      laptop.group.position.set(lp.x, (1 - li) * -2, lp.z)
      laptop.group.rotation.y = 0.45
      laptop.group.scale.setScalar(Math.max(0.001, li))
      laptop.screen.update({ mode: 'desktop', phase: t })
      phone.group.visible = pi > 0
      phone.group.position.set(pp.x, pp.y + (1 - pi) * -2 + Math.sin(t * 1.3) * 0.05, pp.z)
      phone.group.rotation.set(-0.15, -0.4, 0)
      phone.group.scale.setScalar(Math.max(0.001, pi * 1.2))
      phone.screen.update({})
      pin(r.lap, w.project(lp.clone().add(V(-2.2, 0.3, 0.8))), { o: easeOut(prog(t, cue.desktop, 0.4)) })
      pin(r.ph, w.project(pp.clone().add(V(1.5, -1.3, 0.4))), { o: easeOut(prog(t, cue.phone, 0.4)) })
      w.beams[3].show({
        a: hubPos.clone().add(V(-0.6, 0.3, 0.4)),
        b: lp.clone().add(V(0, 1.9, -1.1)),
        lift: 1.6,
        draw: easeInOut(prog(t, cue.desktop, 0.8)),
        pulse: t * 0.5,
        opacity: prog(t, cue.desktop, 0.2),
      })
      w.beams[4].show({
        a: hubPos.clone().add(V(0.6, 0.3, 0.4)),
        b: pp.clone().add(V(0, 0.5, 0)),
        lift: 1.4,
        draw: easeInOut(prog(t, cue.phone, 0.8)),
        pulse: t * 0.5 + 0.5,
        opacity: prog(t, cue.phone, 0.2),
        color: '#7cc4ff',
      })
    },
  }
}

// ------------------------------------------------------------------ 5 · TOUR

const FEATURES = [
  ['panels-top-left', 'One window, every agent'],
  ['loader-circle', 'Sessions that keep running'],
  ['files', 'Files in both directions'],
  ['history', "Search every agent's history"],
  ['globe', 'A web app for setup'],
  ['messages-square', 'Agents that team up'],
  ['layers', 'Many servers'],
  ['shield-check', 'Proxies'],
  ['activity', 'Activity and webhooks'],
]
function tour(scene) {
  const cue = scene.cues
  return {
    chapter: 'The tour',
    markup: `
      <div class="kinetic" data-r="title" style="top:96px">A quick <em>tour.</em></div>
      ${FEATURES.map(([ic, label], i) => `<div class="tile" data-r="t${i}"><span class="ico">${icon(ic, 28)}</span><b>${label}</b><i>${String(i + 1).padStart(2, '0')}</i></div>`).join('')}`,
    update(t, w, r) {
      backdrop(w, t, { orbit: -0.3, exposure: 0.5 })
      reveal(r.title, t, 0.05, { until: scene.duration - 0.1, length: 0.5 })
      FEATURES.forEach((_, i) => {
        const col = i % 3,
          row = Math.floor(i / 3)
        const at = 0.15 + i * 0.09
        const p = easeOutBack(prog(t, at, 0.5), 1.4)
        const rush = easeIn(prog(t, scene.duration - 0.55 + (8 - i) * 0.02, 0.5))
        const x = 280 + col * 480
        const y = 300 + row * 185
        style(r[`t${i}`], {
          o: clamp(p * 1.5) * (1 - rush),
          x: x + (col - 1) * rush * 300,
          y: y + (1 - p) * 60 + (row - 1) * rush * 260,
          s: (0.85 + 0.15 * p) * (1 + rush * 0.9),
          ry: (1 - p) * -20,
        })
      })
      void cue
    },
  }
}

// ------------------------------------------------------------------ 6 · FEATURES

function feature(scene, spec) {
  return {
    chapter: spec.chapter,
    markup: (spec.markup ?? '') + heading(spec.heading),
    build(el) {
      this.views = frames(scene, el, spec.width)
    },
    update(t, w, r) {
      backdrop(w, t, spec.backdrop ?? {})
      reveal(r.head, t, 0.1, { until: scene.duration - 0.05, length: 0.5, x: spec.headFrom ?? -30, y: 0 })
      this.views.forEach((view, i) => spec.place(view, t, i, w, r, this.views))
      spec.extra?.(t, w, r, this.views)
    },
  }
}

function window_(scene) {
  const cue = scene.cues
  return feature(scene, {
    chapter: '01 · One window',
    heading: {
      x: 104,
      y: 84,
      eyebrow: 'Outpost Desktop',
      title: 'Every agent,\n<em>side by side.</em>',
      width: 560,
      small: true,
    },
    markup: `${chip('tabs', 'Tabs and split panes', 'panels-top-left', 'blue')}${chip('bell', 'A bell when one finishes', 'bell', 'amber')}`,
    width: 1300,
    backdrop: { orbit: 0.4 },
    place: (view, t) => placeClip(view, t, { ...centered(view, 1170, 560), ry: -6, from: { x: 120, ry: -22, s: 0.9 } }),
    extra(t, w, r) {
      pin(
        r.tabs,
        { x: 330, y: 470 },
        { o: pop(t, cue.side) * (1 - prog(t, scene.duration - 0.4, 0.3)), s: 0.7 + 0.3 * pop(t, cue.side) },
      )
      pin(
        r.bell,
        { x: 345, y: 550 },
        { o: pop(t, cue.bell) * (1 - prog(t, scene.duration - 0.4, 0.3)), s: 0.7 + 0.3 * pop(t, cue.bell) },
      )
    },
  })
}

function resume(scene) {
  const cue = scene.cues
  // The agent's progress, which keeps counting after the laptop closes.
  const work = t => [
    ['› Move ledger writes to the new schema', '#ffffff'],
    ['• Edit src/ledger/writer.ts +51 -19'],
    [`• Migration tests: ${Math.min(23, 9 + Math.floor(Math.max(0, t - cue.close) * 2.4))} of 23 pass`, C.cyan],
  ]
  return {
    chapter: '02 · Always on',
    markup: `
      ${heading({ x: 104, y: 84, eyebrow: 'Always on', title: 'Close the laptop.\n<em>Pick it up anywhere.</em>', width: 760, small: true })}
      ${chip('running', 'Still running', 'loader-circle', 'mint', 'on build-01')}
      ${chip('lapchip', 'Outpost Desktop', 'laptop', 'blue')}
      ${chip('offline', 'Laptop closed', 'wifi-off', 'dim')}`,
    build(el) {
      this.views = frames(scene, el, 330)
    },
    update(t, w, r) {
      const phoneIn = easeInOut(prog(t, scene.clips[0].start - 0.2, 0.8))
      w.setCamera(
        track(
          [
            [0, 7.2, 5.2, 18.5],
            [cue.pick, 6.9, 5.4, 19.5],
            [scene.duration, 6.6, 5.7, 20.5],
          ],
          t,
        ),
        [6.4, 2.2, 0.8],
        34,
      )
      w.renderer.toneMappingExposure = lerp(1.0, 0.6, phoneIn)
      reveal(r.head, t, 0.1, { until: scene.duration - 0.05, length: 0.5, x: -30, y: 0 })

      // The agent's machine keeps going.
      const machine = w.machines[2]
      machine.group.visible = true
      machine.group.position.set(9.6, 0, -1)
      w.animateMachine(machine, t)
      const slot = panelSlot(machine, 0, 1, t, { height: 4.2 })
      const panel = machine.panels[0]
      panel.group.position.copy(slot)
      panel.group.lookAt(w.camera.position)
      const alive = t > cue.working - 0.2
      panel.show(panelState('Claude Code', t, { typedFrom: -5, lines: work(t) }), {
        opacity: 1,
        scale: 0.9,
        glow: alive ? 0.45 + 0.15 * Math.sin(t * 4) : 0.3,
        glowColor: alive ? '#34d399' : '#3b82f6',
      })
      pin(r.running, w.project(slot.clone().add(V(-0.4, 1.7, 0.4))), {
        o: pop(t, cue.working - 0.1),
        s: 0.7 + 0.3 * pop(t, cue.working - 0.1),
      })

      // The laptop closes, and its link goes.
      const laptop = w.devices.laptop
      const lp = V(4.4, 0, 4.2)
      laptop.group.visible = true
      laptop.group.position.copy(lp)
      laptop.group.rotation.y = 0.5
      const shut = easeInOut(prog(t, cue.close + 0.35, 0.9))
      laptop.hinge.rotation.x = lerp(-0.24, 1.53, shut)
      laptop.screenGlow.material.opacity = 1 - shut
      laptop.screen.update({
        mode: 'terminal',
        title: 'Payments migration · build-01',
        lines: work(t),
        status: 'working',
        phase: t * 5,
        off: shut > 0.98,
      })
      const cut = easeOut(prog(t, cue.lose - 0.1, 0.6))
      w.beams[0].show({
        a: lp.clone().add(V(0, 1.8, -0.6)),
        b: machine.group.position.clone().add(V(0, 3, 0.4)),
        lift: 2.2,
        draw: easeOut(prog(t, 0, 0.8)),
        gap: cut > 0 ? [0.5 - 0.32 * cut, 0.5 + 0.32 * cut] : null,
        color: C.cyan,
        pulse: cut > 0 ? null : t * 0.6,
        opacity: (1 - 0.5 * shut) * (1 - 0.7 * cut),
      })
      const above = w.project(lp.clone().add(V(-0.9, lerp(3.1, 1.3, shut), 0.2)))
      pin(r.lapchip, above, { o: easeOut(prog(t, 0.2, 0.4)) * (1 - shut) })
      pin(r.offline, above, { o: pop(t, cue.close + 1.1) * (1 - phoneIn) })

      // Then the same kind of session, answered from a phone.
      this.views.forEach(view =>
        placeClip(view, t, { ...centered(view, 1600, 560), ry: -6, from: { y: 160, s: 0.85 } }),
      )
    },
  }
}

function history(scene) {
  const cue = scene.cues
  return {
    chapter: '04 · History search',
    markup: `
      ${heading({ x: 104, y: 84, eyebrow: "The one you'll love", title: 'Every agent can search\n<em>every other agent.</em>', width: 1200 })}
      ${chip('tools', 'Every coding tool', 'square-terminal', 'cyan')}
      ${chip('machines', 'Every machine', 'server', 'blue')}
      ${chip('meaning', 'Searched by meaning', 'sparkles', 'amber')}`,
    build(el) {
      this.views = frames(scene, el, 1220)
    },
    update(t, w, r) {
      const toUi = easeInOut(prog(t, cue.claude - 0.6, 0.8))
      // A machine's conversations orbit it; a scan finds two that match.
      const m = w.machines[1]
      m.group.visible = true
      m.group.position.set(0, 0, 0)
      w.animateMachine(m, t, { intensity: 1.2 })
      w.setCamera(
        track(
          [
            [0, 3, 6, 21],
            [cue.tools, -1, 4.6, 14],
            [cue.claude, -1.8, 4.6, 12.5],
            [scene.duration, -2.4, 4.8, 12],
          ],
          t,
        ),
        [0, 2.9, 0],
        36,
      )
      w.renderer.toneMappingExposure = lerp(1.05, 0.55, toUi)
      const showCards = prog(t, cue.every - 0.5, 0.7)
      w.history.forEach(card => {
        const { i, hit } = card.userData
        card.visible = showCards > 0
        const layer = i % 3
        const angle = (i / 40) * Math.PI * 2 * 3 + t * (0.14 + layer * 0.05)
        const radius = 2.4 + layer * 0.6
        const y = 0.6 + (i % 7) * 0.45
        const base = V(Math.cos(angle) * radius, y, Math.sin(angle) * radius)
        const lift = hit ? easeInOut(prog(t, cue.meaning - 0.1 + (i === 26 ? 0.25 : 0), 1)) : 0
        const target = V(i === 9 ? -3.4 : -1.2, 4.1, 4.2)
        card.position.copy(base.lerp(target, lift))
        card.lookAt(w.camera.position)
        card.scale.setScalar((0.6 + 0.4 * showCards) * (1 + lift * 1.1))
        const scanY = 0.4 + (((t - cue.every) * 1.5) % 3.4)
        const lit = !hit && Math.abs(card.position.y - scanY) < 0.25 && t > cue.every
        card.material.opacity = showCards * (hit ? 1 : lit ? 1 : 0.55) * (1 - toUi * 0.8)
      })
      w.scanRing.visible = t > cue.every && toUi < 1
      w.scanRing.position.set(0, 0.4 + (((t - cue.every) * 1.5) % 3.4), 0)
      w.scanRing.scale.setScalar(1.45)
      w.scanRing.material.opacity = 0.8 * prog(t, cue.every, 0.3) * (1 - toUi)
      reveal(r.head, t, 0.1, { until: cue.claude - 0.3, length: 0.5 })
      ;[
        ['tools', cue.tools, V(3.6, 4.6, 1)],
        ['machines', cue.tools + 0.5, V(3.2, 2.4, 1.8)],
        ['meaning', cue.meaning, V(-2.4, 5.2, 4.2)],
      ].forEach(([name, at, at3]) =>
        pin(r[name], w.project(at3), { o: pop(t, at) * (1 - toUi), s: 0.7 + 0.3 * pop(t, at) }),
      )
      this.views.forEach(view => placeClip(view, t, { ...centered(view, 960, 530), from: { y: 80, s: 0.9 } }))
    },
  }
}

function files(scene) {
  const cue = scene.cues
  return feature(scene, {
    chapter: '03 · Files',
    heading: { x: 104, y: 84, eyebrow: 'Files', title: 'Both directions.', width: 900, small: true },
    markup: `
      ${chip('to', 'You → the machine', 'upload', 'blue')}
      ${chip('from', 'The machine → you', 'arrow-right', 'cyan')}
      <div class="keycap" data-r="keys"><span>Ctrl</span><span>V</span></div>`,
    width: 1180,
    backdrop: { orbit: 0.9 },
    place: (view, t, i, w, r, views) =>
      placeInSequence(views, view, t, i, { ...centered(view, 1150, 565), ry: -5, from: { x: 120, ry: -18 } }),
    extra(t, w, r, views) {
      const [, paste, back] = views.map(v => v.clip)
      const out = 1 - prog(t, scene.duration - 0.4, 0.3)
      pin(
        r.to,
        { x: 260, y: 290 },
        { o: win(t, cue.drag - 0.3, back.start + 0.1, 0.3, 0.3), s: 0.8 + 0.2 * pop(t, cue.drag - 0.3) },
      )
      pin(
        r.from,
        { x: 260, y: 290 },
        { o: prog(t, back.start + 0.2, 0.3) * out, s: 0.8 + 0.2 * pop(t, back.start + 0.2) },
      )
      // The keys go down as the narration says "Paste".
      pin(
        r.keys,
        { x: 270, y: 560 },
        { o: win(t, cue.paste - 0.15, paste.end - 0.3, 0.25, 0.3), s: 0.9 + 0.1 * pop(t, cue.paste - 0.15) },
      )
    },
  })
}

function web(scene) {
  return feature(scene, {
    chapter: '05 · Web app',
    heading: {
      x: 104,
      y: 84,
      eyebrow: 'Web app',
      title: 'Set up machines\n<em>in the browser.</em>',
      width: 600,
      small: true,
    },
    width: 1100,
    backdrop: { orbit: -0.8 },
    place: (view, t, i, w, r, views) =>
      placeInSequence(views, view, t, i, { ...centered(view, 1300, 580), ry: -4, from: { x: 100, ry: -16 } }),
  })
}

function proxy(scene) {
  return feature(scene, {
    chapter: '08 · Proxies',
    heading: {
      x: 104,
      y: 820,
      eyebrow: 'Behind a proxy?',
      title: 'Set it once. <em>Use it anywhere.</em>',
      width: 1400,
      small: true,
    },
    headFrom: 0,
    width: 1200,
    backdrop: { orbit: 1.4 },
    place: (view, t) => placeClip(view, t, { x: 600, y: 62, rx: 4, from: { y: -80, rx: -12 } }),
  })
}

function chat(scene) {
  const cue = scene.cues
  return feature(scene, {
    chapter: '06 · Chat',
    heading: { x: 104, y: 84, eyebrow: 'Chat', title: 'Agents that\n<em>team up.</em>', width: 560, small: true },
    markup: `
      ${chip('builder', 'Builder', 'square-terminal', 'cyan', 'build-01')}
      ${chip('reviewer', 'Reviewer', 'search', 'amber', 'gpu-02')}
      <svg class="links" data-r="links"><path data-r="l1" d="" fill="none" stroke="#2fd6f0" stroke-width="3" stroke-dasharray="10 10"/><path data-r="l2" d="" fill="none" stroke="#fbbf24" stroke-width="3" stroke-dasharray="10 10"/></svg>`,
    width: 1200,
    backdrop: { orbit: -1.2 },
    place: (view, t, i, w, r, views) =>
      placeInSequence(views, view, t, i, { ...centered(view, 1200, 570), ry: -5, from: { x: 120, ry: -16 } }),
    extra(t, w, r) {
      const b = pop(t, cue.builder),
        v = pop(t, cue.reviewer)
      pin(r.builder, { x: 260, y: 470 }, { o: b * (1 - prog(t, scene.duration - 0.4, 0.3)), s: 0.7 + 0.3 * b })
      pin(r.reviewer, { x: 260, y: 600 }, { o: v * (1 - prog(t, scene.duration - 0.4, 0.3)), s: 0.7 + 0.3 * v })
      r.links.style.opacity = String(prog(t, cue.channel - 0.2, 0.4) * (1 - prog(t, scene.duration - 0.4, 0.3)))
      r.links.style.visibility = 'visible'
      const dash = String(-t * 40)
      r.l1.setAttribute('d', 'M 360 470 C 480 470 520 420 610 420')
      r.l2.setAttribute('d', 'M 380 600 C 500 600 520 560 610 560')
      r.l1.setAttribute('stroke-dashoffset', dash)
      r.l2.setAttribute('stroke-dashoffset', dash)
    },
  })
}

function servers(scene) {
  const cue = scene.cues
  return feature(scene, {
    chapter: '07 · Many servers',
    heading: {
      x: 104,
      y: 84,
      eyebrow: 'Many servers',
      title: 'Work and personal,\n<em>never mixed.</em>',
      width: 900,
      small: true,
    },
    markup: `
      <div class="place" data-r="work"><span class="ico">${icon('building-2', 30)}</span><b>Company network</b><small>A local server reaches build hosts on your VPN.</small></div>
      <div class="place" data-r="home"><span class="ico">${icon('cloud', 30)}</span><b>In the cloud</b><small>A hosted server reaches your home machine.</small></div>`,
    width: 1060,
    backdrop: { orbit: 2.1 },
    place: (view, t) => placeClip(view, t, { ...centered(view, 960, 620), from: { y: 80, s: 0.92 } }),
    extra(t, w, r) {
      const a = easeOutBack(prog(t, cue.company - 0.2, 0.6), 1.3)
      const b = easeOutBack(prog(t, cue.cloud - 0.2, 0.6), 1.3)
      const out = 1 - prog(t, scene.duration - 0.4, 0.3)
      style(r.work, { o: clamp(a * 1.4) * out, x: 60 + (1 - a) * -80, y: 420 })
      style(r.home, { o: clamp(b * 1.4) * out, x: 1530 + (1 - b) * 80, y: 420 })
    },
  })
}

function activity(scene) {
  const cue = scene.cues
  const events = [
    ['server', 'Workstation was added', 'machine'],
    ['square-terminal', 'API review started', 'session'],
    ['bell', 'Payments migration needs you', 'agent'],
    ['webhook', 'Sent to your webhook', 'webhook'],
  ]
  return feature(scene, {
    chapter: '09 · Activity',
    heading: {
      x: 1300,
      y: 84,
      eyebrow: 'Activity',
      title: 'Everything,\n<em>on the record.</em>',
      width: 560,
      small: true,
    },
    headFrom: 30,
    markup: `<div class="events" data-r="events" style="left:1300px;top:420px">${events
      .map(
        ([ic, text, kind], i) =>
          `<div class="event" data-r="e${i}"><span class="ico">${icon(ic, 22)}</span>${text}<small>${kind}</small></div>`,
      )
      .join('')}</div>`,
    width: 1120,
    backdrop: { orbit: -1.8 },
    place: (view, t) => placeClip(view, t, { ...centered(view, 680, 560), ry: 5, from: { x: -110, ry: 16 } }),
    extra(t, w, r) {
      r.events.style.opacity = 1
      r.events.style.visibility = 'visible'
      events.forEach((_, i) =>
        reveal(r[`e${i}`], t, 0.5 + i * 0.35 + (i === 3 ? cue.webhooks - 1.6 : 0), {
          length: 0.4,
          x: 40,
          y: 0,
          until: scene.duration,
        }),
      )
    },
  })
}

// ------------------------------------------------------------------ 7 · OUTRO

function outro(scene) {
  const cue = scene.cues
  return {
    chapter: '',
    markup: `
      <div class="brand" data-r="brand" style="top:560px"><div class="name">Outpost</div><div class="tag">Your agents. Your machines. Your servers.</div></div>
      <div class="cta" data-r="cta" style="top:800px"><div class="pill primary"><code>github.com/KevinWang15/outpost</code></div><div class="pill">Free and open source · MIT</div></div>`,
    update(t, w, r) {
      const orbit = t * 0.07
      const converge = easeInOut(prog(t, cue.name - 0.6, 1.2))
      const radius = lerp(26, 13, converge)
      w.setCamera(
        [Math.sin(orbit) * radius, lerp(10, 4.6, converge), Math.cos(orbit) * radius],
        [0, lerp(3, 4.4, converge), 0],
        34,
      )
      showMachines(w, t)
      w.machines.forEach(m => {
        m.group.scale.setScalar(Math.max(0.001, 1 - converge))
        m.group.position.y = -converge * 2
      })
      placePanels(w, t, () => -5, { opacity: 1 - converge })
      const logoIn = easeOutBack(prog(t, cue.name - 0.3, 0.9), 1.3)
      w.logo.visible = logoIn > 0
      w.logo.position.set(0, 5.7, 0)
      w.logo.scale.setScalar(Math.max(0.001, logoIn * 0.85))
      w.logo.lookAt(w.camera.position)
      w.ring.scale.setScalar(1 + prog(t, cue.name - 0.1, 1.5) * 3)
      w.ring.material.opacity = (1 - prog(t, cue.name - 0.1, 1.5)) * 0.9
      w.logoGlow.material.opacity = 0.9
      if (t > cue.name - 0.2)
        w.sparks.add({
          origin: V(0, 5.7, 0),
          age: t - cue.name + 0.2,
          seed: 41,
          count: 260,
          speed: 6,
          gravity: -0.6,
          life: 2.2,
          hex: '#7cc4ff',
        })
      w.renderer.toneMappingExposure = 1.05 + 0.4 * Math.exp(-((t - cue.name) ** 2) * 5)
      w.floor.material.uniforms.uPulse.value = t > cue.name - 0.2 ? clamp((t - cue.name + 0.2) / 2.6) : 0
      reveal(r.brand, t, cue.agents - 0.2, { length: 0.6, s: 0.96 })
      reveal(r.cta, t, cue.free - 0.2, { length: 0.5, y: 20 })
    },
  }
}

export const factories = {
  hook,
  friction,
  reveal: revealScene,
  how,
  tour,
  window: window_,
  resume,
  files,
  history,
  web,
  chat,
  servers,
  proxy,
  activity,
  outro,
}
/** How much each scene darkens the 3D world on its left, for text over it. */
/** Scenes whose text sits on the right darken that side instead. */
export const shadedRight = new Set(['activity'])
export const shaded = {
  friction: 0.85,
  hook: 0.35,
  reveal: 0.3,
  tour: 0.3,
  window: 0.7,
  resume: 0.6,
  history: 0.4,
  files: 0.6,
  web: 0.4,
  proxy: 0.4,
  chat: 0.6,
  servers: 0.4,
  activity: 0.4,
}
