// The film runtime: mounts the 3D world and the scenes, and draws any moment t on
// request through window.renderAt(t). Nothing depends on wall-clock time.
import { createWorld } from './world.js'
import { factories, shaded, shadedRight } from './scenes.js'
import { decoded } from './ui.js'
import { clamp, easeInOut, html, refs } from './motion.js'

const plan = await (await fetch('/timeline.json')).json()
await document.fonts.load('600 20px Inter')
await document.fonts.load('600 20px "JetBrains Mono"')
await document.fonts.ready

const stage = html(`<div class="stage">
  <canvas class="gl" width="1920" height="1080"></canvas>
  <div class="shade"></div>
  <canvas class="grain" width="480" height="270"></canvas>
  <div class="scenes"></div>
  <div class="vignette"></div>
  <div class="chapter"></div>
  <div class="captions"><div></div></div>
  <div class="dip"></div>
  <div class="progress"></div>
</div>`)
document.body.append(stage)

const world = createWorld(stage.querySelector('canvas.gl'))
const logo = new Image()
logo.src = '/public/outpost.svg'
await logo.decode()
world.logoTexture.update({ image: logo })

const container = stage.querySelector('.scenes')
const scenes = plan.scenes.map((data, index) => {
  const spec = factories[data.id](data)
  const el = html(`<div class="scene" data-scene="${data.id}">${spec.markup}</div>`)
  container.append(el)
  spec.build?.(el)
  // Everything starts hidden; each scene reveals what it needs.
  for (const child of el.children) {
    if (child.classList.contains('device')) continue
    child.style.opacity = 0
    child.style.visibility = 'hidden'
  }
  return { ...data, spec, index, el, r: refs(el) }
})

const caption = stage.querySelector('.captions div')
const chapter = stage.querySelector('.chapter')
const dip = stage.querySelector('.dip')
const shade = stage.querySelector('.shade')
const progress = stage.querySelector('.progress')

// Film grain on the 3D world, shifted each frame. Recordings sit above it, clean.
const grain = stage.querySelector('canvas.grain')
{
  const ctx = grain.getContext('2d')
  const image = ctx.createImageData(480, 270)
  let seed = 99
  for (let i = 0; i < image.data.length; i += 4) {
    seed = (seed * 1664525 + 1013904223) >>> 0
    const v = seed >>> 24
    image.data[i] = image.data[i + 1] = image.data[i + 2] = v
    image.data[i + 3] = 255
  }
  ctx.putImageData(image, 0, 0)
  grain.style.width = '2000px'
  grain.style.height = '1160px'
}

let current = null
window.renderAt = async t => {
  t = clamp(t, 0, plan.duration - 1e-6)
  const scene = scenes.findLast(s => t >= s.start) ?? scenes[0]
  if (current !== scene) {
    for (const s of scenes) s.el.style.display = s === scene ? 'block' : 'none'
    current = scene
  }
  const local = t - scene.start
  world.reset()
  scene.spec.update(local, world, scene.r)
  world.render(t)

  // A short dip through black between scenes.
  const toEnd = scene.end - t
  const inT = scene.index === 0 ? 1 : clamp(local / 0.26)
  const outT = scene.index === scenes.length - 1 ? 1 : clamp(toEnd / 0.26)
  let dark = 1 - easeInOut(Math.min(inT, outT))
  if (scene.index === 0) dark = Math.max(dark, 1 - clamp(t / 0.6))
  if (scene.index === scenes.length - 1) dark = Math.max(dark, clamp((t - (plan.duration - 1.2)) / 1.2))
  dip.style.opacity = dark
  shade.style.opacity = (shaded[scene.id] ?? 0) * clamp(local / 0.5)
  shade.style.transform = shadedRight.has(scene.id) ? 'scaleX(-1)' : 'none'
  chapter.innerHTML = scene.spec.chapter ? scene.spec.chapter.replace(/^(\d+) · /, '<b>$1</b>') : ''
  chapter.style.opacity = scene.spec.chapter ? 0.9 * clamp((local - 0.3) / 0.4) * clamp(toEnd / 0.3) : 0

  const line = plan.captions.find(c => t >= c.start - 0.05 && t < c.until)
  caption.parentElement.style.opacity = line ? 1 : 0
  if (line) caption.textContent = line.text
  progress.style.width = `${(t / plan.duration) * 100}%`
  grain.style.transform = `translate(${-((Math.floor(t * 24) * 37) % 40)}px, ${-((Math.floor(t * 24) * 23) % 40)}px)`
  await decoded()
  await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))
}
window.stageReady = true
