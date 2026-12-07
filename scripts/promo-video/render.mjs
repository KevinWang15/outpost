// Render the Outpost promo video: build its timeline from the narration and the
// recorded demos, draw every frame in Chromium, and mix the soundtrack.
//
//   node scripts/promo-video/render.mjs              the whole video
//   node scripts/promo-video/render.mjs --still 42   one frame at 42 s, as a PNG (or 12,48.5 for several)
//   node scripts/promo-video/render.mjs --from 30 --to 60   part of the video
//   node scripts/promo-video/render.mjs --mix        a new soundtrack over the rendered picture
//   node scripts/promo-video/render.mjs --plan       only the timeline
//
// Inputs: test-results/promo-video/audio (audio.mjs) and the demo recordings
// (record.mjs). Output: test-results/promo-video/outpost.mp4.
import { execFileSync, spawn } from 'node:child_process'
import { existsSync } from 'node:fs'
import { mkdir, readFile, readdir, writeFile } from 'node:fs/promises'
import { createServer } from 'node:http'
import { extname, join, normalize } from 'node:path'
import { chromium } from '@playwright/test'
import { timelines as nativeTimelines } from '../readme-demo/timelines.mjs'
import { takes } from './audio.mjs'
import { audioDir, out, recordings, root } from './paths.mjs'
import { scenes as script } from './script.mjs'

const fps = 30

// ---------------------------------------------------------------- narration

const letter = /[\p{L}\p{N}]/u
const normal = text => text.toLowerCase().replace(/[^\p{L}\p{N}']/gu, '')

/** A take's words with their times, and where its last spoken letter ends. */
function spoken(alignment) {
  const words = []
  let current = null
  let last = 0
  alignment.characters.forEach((char, i) => {
    if (letter.test(char)) last = alignment.character_end_times_seconds[i]
    if (/\s/.test(char)) {
      current = null
      return
    }
    if (!current) {
      current = { text: '', start: alignment.character_start_times_seconds[i] }
      words.push(current)
    }
    current.text += char
    current.end = alignment.character_end_times_seconds[i]
  })
  return { words, last }
}

/** A take's loudness in 20 ms steps, in decibels. */
function loudness(file) {
  const raw = execFileSync('ffmpeg', ['-v', 'error', '-i', file, '-ac', '1', '-ar', '16000', '-f', 'f32le', '-'], {
    maxBuffer: 1 << 28,
  })
  const samples = new Float32Array(raw.buffer, raw.byteOffset, raw.length / 4)
  const step = 320
  const levels = []
  for (let i = 0; i + step <= samples.length; i += step) {
    let sum = 0
    for (let j = i; j < i + step; j++) sum += samples[j] * samples[j]
    levels.push(10 * Math.log10(sum / step + 1e-12))
  }
  return levels
}

/**
 * Where a take's speech ends. ElevenLabs takes can end in a stray half syllable
 * after the last word, separated from it by a short silence. The take ends at the
 * first 60 ms of silence after the last letter the alignment places.
 */
function speechEnd(levels, last, duration) {
  for (let i = Math.ceil(last / 0.02); i + 3 <= levels.length; i++)
    if (levels.slice(i, i + 3).every(level => level < -45)) return Math.min(duration, i * 0.02 + 0.04)
  return duration
}

/** The average loudness of a take's speech, ignoring its pauses. */
function speechLevel(levels) {
  const active = levels.filter(level => level > -40)
  return 10 * Math.log10(active.reduce((sum, level) => sum + 10 ** (level / 10), 0) / active.length)
}
// Each take is turned up or down to this speech level before mixing.
const speechTarget = -18

const takesFor = {}
for (const take of takes) {
  const data = JSON.parse(await readFile(join(audioDir, `${take.file}.json`), 'utf8'))
  const { words, last } = spoken(data.alignment)
  const levels = loudness(join(audioDir, `${take.file}.mp3`))
  const length = speechEnd(levels, last, data.duration)
  const gain = speechTarget - speechLevel(levels)
  ;(takesFor[take.scene] ??= []).push({ ...take, words, length, gain })
}

// ---------------------------------------------------------------- recordings

async function webRecording(name) {
  const rec = JSON.parse(await readFile(join(recordings.web, name, 'recording.json'), 'utf8'))
  // Skip most of the recorder's opening and closing pauses.
  const from = rec.started + 600,
    to = rec.ended - 900
  return { kind: 'web', name, rec, from, to, natural: (to - from) / 1000 }
}
function frameNamed(recording, name) {
  const frame = recording.frames.find(f => f.name === name)
  if (!frame) throw new Error(`${recording.name} has no frame ${name}`)
  return frame
}
function nativeRecording(name) {
  let at = 0
  const frames = nativeTimelines[name].map(([file, seconds]) => {
    const frame = { src: `/rec/native/${file}.png`, name: file, at, seconds }
    at += seconds
    return frame
  })
  return { kind: 'native', name, frames, natural: at }
}

// Feature scenes: their recordings, where each starts (a cue), and the boxes that
// point at what the narration is about. Rects are fractions of the recording.
// A clip starts `lead` seconds before its cue (0.35 unless given). `pin` shows a
// native frame as the narration says a cue; the frames between pins share the
// time in proportion to their own lengths.
const featureClips = {
  window: [
    {
      native: 'desktop-agents',
      pin: { 'agents-payments-done': 'finishes', 'agents-indexer-done': 'background' },
      marks: [
        { at: 'agents-payments-done', until: 'agents-indexer-done', rect: [0.033, 0.002, 0.207, 0.058] },
        { at: 'agents-indexer-done', until: 'agents-indexer', rect: [0.205, 0.002, 0.41, 0.058] },
      ],
    },
  ],
  resume: [
    {
      web: 'phone',
      cue: 'pick',
      device: 'phone',
      marks: [{ click: 0, delay: 0.1, untilClick: 1, rect: [0, 0.905, 0.86, 0.99] }],
    },
  ],
  history: [
    {
      native: 'desktop-history',
      cue: 'claude',
      marks: [
        { at: 'history-search', until: 'history-context', rect: [0.005, 0.225, 0.8, 0.33] },
        { at: 'history-answer', hold: 3.4, rect: [0.005, 0.43, 0.67, 0.56] },
      ],
    },
  ],
  files: [
    {
      native: 'desktop-upload',
      pin: { 'upload-menu': 'drag', 'upload-progress-0': 'uploaded', 'upload-pasted': 'path' },
      marks: [
        { at: 'upload-menu', until: 'upload-progress-0', rect: [0.31, 0.25, 0.675, 0.39] },
        { at: 'upload-progress-0', until: 'upload-pasted', rect: [0.005, 0.865, 0.29, 0.99] },
        { at: 'upload-pasted', until: 'upload-answer', rect: [0, 0.155, 0.88, 0.235] },
      ],
    },
    {
      // The prompt, then the placeholder Claude Code shows for a pasted image.
      native: 'desktop-paste',
      cue: 'paste',
      lead: 1,
      pin: { 'paste-image': 'screenshot', 'paste-answer': 'works' },
      marks: [{ at: 'paste-image', until: 'paste-answer', rect: [0.54, 0.142, 0.64, 0.196] }],
    },
    {
      native: 'desktop-files',
      cue: 'show',
      pin: { 'files-sent': 'sends', 'files-panel': 'corner', 'files-image': 'open' },
      marks: [
        // The request, the files button in the pane's top-right corner, then the files it lists.
        { at: 'files-start', until: 'files-sent', rect: [0.008, 0.145, 0.552, 0.217] },
        { at: 'files-sent', until: 'files-panel', rect: [0.935, 0.058, 0.99, 0.114] },
        { at: 'files-panel', until: 'files-image', rect: [0.655, 0.11, 0.99, 0.38] },
      ],
    },
  ],
  web: [{ web: 'local-machine' }, { web: 'new-session', cue: 'start' }],
  // The recording holds still on the test's result while it is pointed out.
  proxy: [{ web: 'proxy', marks: [{ click: 5, delay: 0.55, pause: 1.7, rect: [0.69, 0.898, 0.988, 0.978] }] }],
  chat: [
    { web: 'channel', marks: [{ click: 5, delay: 0.4, untilClick: 6, extra: 0.8, rect: [0.12, 0.72, 0.99, 0.99] }] },
    { web: 'shared-files', cue: 'share' },
  ],
  servers: [
    { native: 'desktop-servers', marks: [{ at: 'picker-0', until: 'selected', rect: [0.27, 0.12, 0.73, 0.76] }] },
  ],
  activity: [{ web: 'activity' }],
}
const maxSpeed = { native: 1.8, web: 2.4 }

// ---------------------------------------------------------------- the timeline

async function timeline() {
  const scenes = []
  const voice = []
  let t = 0
  for (const entry of script) {
    const start = t
    // Lines follow each other closely, a little wider when the speaker changes.
    let at = start + (entry.id === 'hook' ? 0.7 : 0.4)
    const words = []
    let previous = null
    for (const take of takesFor[entry.id]) {
      if (previous) at += previous.speaker === take.speaker ? 0.32 : 0.5
      const placed = take.words.map(w => ({ ...w, start: w.start + at, end: w.end + at }))
      voice.push({
        file: take.file,
        start: at,
        length: take.length,
        gain: take.gain,
        speaker: take.speaker,
        words: placed,
      })
      words.push(...placed)
      at += take.length
      previous = take
    }
    let end = at + entry.hold
    const cues = {}
    for (const [name, phrase] of Object.entries(entry.cues)) {
      const target = phrase.split(/\s+/).map(normal)
      const index = words.findIndex((_, i) => target.every((word, j) => normal(words[i + j]?.text ?? '') === word))
      if (index < 0) throw new Error(`The ${entry.id} narration never says "${phrase}"`)
      cues[name] = words[index].start - start
    }
    const scene = { id: entry.id, start, cues }
    if (featureClips[entry.id]) {
      const clips = []
      for (const spec of featureClips[entry.id]) {
        const recording = spec.native ? nativeRecording(spec.native) : await webRecording(spec.web)
        const skip = spec.from ? frameNamed(recording, spec.from).at : 0
        // A pinned frame fades in just before its cue is spoken.
        const pins = Object.entries(spec.pin ?? {})
          .map(([name, cue]) => ({ at: frameNamed(recording, name).at, t: start + cues[cue] - 0.15 }))
          .sort((a, b) => a.at - b.at)
        clips.push({ spec, recording, skip, pins })
      }
      const starts = clips.map((clip, i) =>
        clip.spec.cue ? start + cues[clip.spec.cue] - (clip.spec.lead ?? 0.35) : i === 0 ? start : null,
      )
      // The part of a clip that plays at its own speed: after its last pin, or all of it.
      const free = i => {
        const from = clips[i].pins.at(-1) ?? { at: clips[i].skip, t: starts[i] }
        return { t: from.t, natural: clips[i].recording.natural - from.at }
      }
      // Recordings may hold a scene a little past its narration, but no more. A
      // native recording's last frame needs only long enough to read; its long
      // hold is for the GIFs' loop.
      const last = free(clips.length - 1)
      const { kind, frames } = clips.at(-1).recording
      const hold = kind === 'native' ? frames.at(-1).seconds : 0
      const needed = last.t + (last.natural - hold) / maxSpeed[kind] + (kind === 'native' ? 1.6 : 0.4)
      end = Math.min(Math.max(end, needed), end + (end - start) * 0.12)
      scene.clips = clips.map((clip, i) => {
        const clipEnd = i + 1 < clips.length ? starts[i + 1] : end
        const held = (clip.spec.marks ?? []).reduce((sum, m) => sum + (m.pause ?? 0), 0)
        const fit = free(i).natural / Math.max(0.5, clipEnd - free(i).t - held)
        const speed = Math.min(maxSpeed[clip.recording.kind], Math.max(1, fit))
        return clipTimeline({
          ...clip,
          start: starts[i] - start,
          end: clipEnd - start,
          speed,
          pins: clip.pins.map(pin => ({ at: pin.at, t: pin.t - start })),
        })
      })
    }
    scene.end = end
    scene.duration = end - start
    scenes.push(scene)
    t = end
  }
  const reveal = scenes.find(s => s.id === 'reveal')
  return {
    fps,
    duration: t,
    scenes,
    voice,
    captions: captions(voice),
    music: reveal.start + reveal.cues.meet - musicLift(reveal.start),
  }
}

/**
 * Where the music lifts, in seconds of the track. The score's Lift section starts
 * with the reveal scene; its loudest rise near there lands on "Meet Outpost".
 */
function musicLift(near) {
  const levels = loudness(join(audioDir, 'music.mp3')).map(level => 10 ** (level / 10))
  const mean = (from, to) => levels.slice(from, to).reduce((a, b) => a + b, 0) / Math.max(1, to - from)
  let best = { ratio: 0, at: near }
  for (let i = Math.round((near - 2) / 0.02); i < Math.round((near + 6) / 0.02); i++) {
    const ratio = mean(i, i + 50) / mean(i - 100, i)
    if (ratio > best.ratio) best = { ratio, at: i * 0.02 }
  }
  return best.at
}

/** Where each frame, pointer move and box of a clip falls, in its scene's time. */
function clipTimeline({ spec, recording, start, end, speed, skip, pins }) {
  const video = recordingTime => start + recordingTime / speed
  const clip = { kind: recording.kind, name: recording.name, start, end, speed, marks: [] }
  if (recording.kind === 'native') {
    clip.device = 'native'
    clip.size = { width: 2240, height: 1440 }
    // Recording time to scene time: straight lines between the clip's start and its
    // pins, then the clip's speed.
    const anchors = [{ at: skip, t: start }, ...pins]
    anchors.forEach((a, i) => {
      if (i && (a.at <= anchors[i - 1].at || a.t <= anchors[i - 1].t || a.t >= end))
        throw new Error(`${recording.name}: each pinned frame needs a later cue, inside the clip`)
    })
    const sceneTime = at => {
      const i = anchors.findLastIndex(a => a.at <= at)
      const a = anchors[i],
        b = anchors[i + 1]
      return b ? a.t + ((at - a.at) * (b.t - a.t)) / (b.at - a.at) : a.t + (at - a.at) / speed
    }
    // A frame that would only flash before the clip leaves is left out.
    clip.frames = recording.frames
      .filter(f => f.at + f.seconds > skip)
      .map(f => ({ src: f.src, t: sceneTime(Math.max(skip, f.at)) }))
      .filter((f, i) => i === 0 || f.t < end - 0.8)
    const frameAt = name => sceneTime(frameNamed(recording, name).at)
    // A box goes before its clip hands over to the next one.
    for (const m of spec.marks ?? [])
      clip.marks.push({
        start: frameAt(m.at),
        end: Math.min(end, m.until ? frameAt(m.until) : frameAt(m.at) + m.hold),
        rect: m.rect,
      })
  } else {
    const { rec, from } = recording
    clip.device = spec.device ?? 'browser'
    clip.size = { width: rec.size.width * rec.scale, height: rec.size.height * rec.scale }
    clip.css = rec.size
    // A mark with a pause holds the recording still while it shows.
    const pauses = (spec.marks ?? [])
      .filter(m => m.pause)
      .map(m => ({ at: (rec.clicks[m.click].t - from) / 1000 + (m.delay ?? 0), seconds: m.pause }))
    const at = ms => {
      const seconds = (ms - from) / 1000
      return video(seconds) + pauses.filter(p => p.at < seconds).reduce((sum, p) => sum + p.seconds, 0)
    }
    // The frame on screen when the clip starts, then every later one.
    const first = rec.frames.findLastIndex(f => f.t <= from)
    clip.frames = rec.frames
      .slice(Math.max(0, first))
      .map(f => ({ src: `/rec/web/${recording.name}/${f.file}`, t: Math.max(start, at(f.t)) }))
    clip.moves = rec.moves.map(m => ({ start: at(m.start), end: at(m.end), from: m.from, to: m.to }))
    clip.clicks = rec.clicks.map(c => ({ t: at(c.t), x: c.x, y: c.y }))
    for (const m of spec.marks ?? []) {
      if (m.pause) {
        const begin = video((rec.clicks[m.click].t - from) / 1000 + m.delay)
        clip.marks.push({ start: begin, end: begin + m.pause + 0.2, rect: m.rect })
        continue
      }
      const begin = at(rec.clicks[m.click].t) + (m.delay ?? 0)
      const finish = m.untilClick !== undefined ? at(rec.clicks[m.untilClick].t) + (m.extra ?? 0) : begin + m.hold
      clip.marks.push({ start: begin, end: finish, rect: m.rect })
    }
  }
  return clip
}

/** Caption phrases: a sentence at a time, split at a comma or a length limit. */
function captions(voice) {
  const chunks = []
  for (const line of voice) {
    let part = []
    const flush = () => {
      if (part.length)
        chunks.push({ text: part.map(w => w.text).join(' '), start: part[0].start, end: part.at(-1).end })
      part = []
    }
    for (const word of line.words) {
      part.push(word)
      const text = part.map(w => w.text).join(' ')
      if (/[.?!]$/.test(word.text) || (/,$/.test(word.text) && text.length > 30) || text.length > 56) flush()
    }
    flush()
  }
  return chunks.map((chunk, i) => ({ ...chunk, until: Math.min(chunks[i + 1]?.start ?? Infinity, chunk.end + 0.5) }))
}

// ---------------------------------------------------------------- rendering

const types = {
  '.html': 'text/html',
  '.js': 'text/javascript',
  '.css': 'text/css',
  '.json': 'application/json',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.jpg': 'image/jpeg',
  '.woff2': 'font/woff2',
}
async function serve(plan) {
  const routes = [
    ['/rec/web/', recordings.web],
    ['/rec/native/', recordings.native],
    ['/node_modules/', join(root, 'node_modules')],
    ['/public/', join(root, 'public')],
    ['/docs/', join(root, 'docs')],
    ['/', join(root, 'scripts/promo-video/stage')],
  ]
  const server = createServer(async (request, response) => {
    const path = decodeURIComponent(new URL(request.url, 'http://stage').pathname)
    if (path === '/timeline.json') return response.end(JSON.stringify(plan))
    const [prefix, dir] = routes.find(([p]) => path.startsWith(p))
    const file = normalize(join(dir, path.slice(prefix.length) || 'index.html'))
    if (!file.startsWith(dir)) return response.writeHead(403).end()
    try {
      const body = await readFile(file)
      response.writeHead(200, { 'content-type': types[extname(file)] ?? 'application/octet-stream' })
      response.end(body)
    } catch {
      response.writeHead(404).end()
    }
  })
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
  return server
}

async function openStage(plan) {
  const server = await serve(plan)
  const browser = await chromium.launch({ args: ['--enable-unsafe-swiftshader', '--use-angle=swiftshader'] })
  const page = await browser.newPage({ viewport: { width: 1920, height: 1080 }, deviceScaleFactor: 1 })
  page.on('console', message => {
    if (message.type() === 'error' || message.type() === 'warning') console.log('stage:', message.text())
  })
  page.on('pageerror', error => console.log('stage error:', error.message))
  await page.goto(`http://127.0.0.1:${server.address().port}/`)
  await page.waitForFunction(() => globalThis.stageReady === true, null, { timeout: 120_000 })
  return {
    frame: async t => {
      await page.evaluate(t => globalThis.renderAt(t), t)
      return page.screenshot({ type: 'png' })
    },
    close: async () => {
      await browser.close()
      server.close()
    },
  }
}

function encoder(file, rate) {
  // prettier-ignore
  const args = ['-hide_banner', '-loglevel', 'error', '-y', '-f', 'image2pipe', '-framerate', String(rate), '-c:v', 'png', '-i', '-',
    '-c:v', 'libx264', '-preset', 'slow', '-crf', '15', '-pix_fmt', 'yuv420p', '-movflags', '+faststart', file]
  const ffmpeg = spawn('ffmpeg', args, { stdio: ['pipe', 'inherit', 'inherit'] })
  const done = new Promise((resolve, reject) =>
    ffmpeg.on('exit', code => (code === 0 ? resolve() : reject(new Error('ffmpeg exited with ' + code)))),
  )
  return {
    write: buffer =>
      new Promise(resolve => (ffmpeg.stdin.write(buffer) ? resolve() : ffmpeg.stdin.once('drain', resolve))),
    end: () => {
      ffmpeg.stdin.end()
      return done
    },
  }
}

const run = (command, args) =>
  new Promise((resolve, reject) => {
    const child = spawn(command, args, { stdio: 'inherit' })
    child.on('exit', code => (code === 0 ? resolve() : reject(new Error(`${command} exited with ${code}`))))
  })

/** Every take, trimmed after its last word and placed, over music that ducks under speech. */
async function mix(plan, file) {
  const inputs = ['-i', join(audioDir, 'music.mp3')]
  const filters = []
  const voices = []
  plan.voice.forEach((v, i) => {
    inputs.push('-i', join(audioDir, `${v.file}.mp3`))
    const ms = Math.round(v.start * 1000)
    const fade = Math.max(0, v.length - 0.07).toFixed(3)
    filters.push(
      `[${i + 1}:a]aresample=48000,aformat=channel_layouts=stereo,volume=${v.gain.toFixed(2)}dB,atrim=0:${v.length.toFixed(3)},` +
        `afade=t=out:st=${fade}:d=0.07,adelay=${ms}|${ms},apad[v${i}]`,
    )
    voices.push(`[v${i}]`)
  })
  const length = plan.duration.toFixed(3)
  // Line the music's entry up with the reveal: delay it, or start part-way in.
  const offset = plan.music
  const ms = Math.round(Math.max(0, offset) * 1000)
  const shift = offset >= 0 ? `adelay=${ms}|${ms},` : `atrim=start=${(-offset).toFixed(3)},asetpts=PTS-STARTPTS,`
  filters.push(
    `${voices.join('')}amix=inputs=${voices.length}:normalize=0:duration=longest,atrim=0:${length},asplit=2[vox][key]`,
    `[0:a]aresample=48000,aformat=channel_layouts=stereo,${shift}volume=0.22,afade=t=in:st=0:d=1.2,` +
      `afade=t=out:st=${(plan.duration - 3).toFixed(2)}:d=3,apad,atrim=0:${length}[bed]`,
    '[bed][key]sidechaincompress=threshold=0.025:ratio=6:attack=20:release=450:makeup=1[ducked]',
    '[vox][ducked]amix=inputs=2:normalize=0:duration=first,loudnorm=I=-15:TP=-1.5:LRA=9[mix]',
  )
  // prettier-ignore
  await run('ffmpeg', ['-hide_banner', '-loglevel', 'error', '-y', ...inputs, '-filter_complex', filters.join(';'),
    '-map', '[mix]', '-ar', '48000', '-ac', '2', '-c:a', 'pcm_s16le', file])
}

/** SubRip captions, from the same phrases the picture shows. */
function srt(plan) {
  const stamp = s => {
    const ms = Math.round(s * 1000)
    const pad = (n, w = 2) => String(n).padStart(w, '0')
    const h = Math.floor(ms / 3600000),
      m = Math.floor(ms / 60000) % 60,
      sec = Math.floor(ms / 1000) % 60
    return `${pad(h)}:${pad(m)}:${pad(sec)},${pad(ms % 1000, 3)}`
  }
  return plan.captions.map((c, i) => `${i + 1}\n${stamp(c.start)} --> ${stamp(c.until)}\n${c.text}\n`).join('\n')
}

/** Mix the soundtrack, write the captions, and put the picture and sound together. */
async function finish(plan, video) {
  const audio = join(out, 'soundtrack.wav')
  await mix(plan, audio)
  await writeFile(join(out, 'outpost.srt'), srt(plan))
  const final = join(out, 'outpost.mp4')
  // prettier-ignore
  await run('ffmpeg', ['-hide_banner', '-loglevel', 'error', '-y', '-i', video, '-i', audio,
    '-c:v', 'copy', '-c:a', 'aac', '-b:a', '256k', '-shortest', '-movflags', '+faststart', final])
  console.log(final)
}

async function main() {
  const args = process.argv.slice(2)
  const option = name => (args.includes(name) ? Number(args[args.indexOf(name) + 1]) : undefined)
  const plan = await timeline()
  await mkdir(out, { recursive: true })
  await writeFile(join(out, 'timeline.json'), JSON.stringify(plan, null, 2))
  console.log(`timeline: ${plan.duration.toFixed(1)} s, music offset ${plan.music.toFixed(2)} s`)
  for (const scene of plan.scenes) console.log(`  ${scene.start.toFixed(1).padStart(6)}  ${scene.id}`)
  if (args.includes('--plan')) return
  if (args.includes('--mix')) return finish(plan, join(out, 'video-only.mp4'))
  const stills = args.includes('--still') ? args[args.indexOf('--still') + 1].split(',').map(Number) : null
  const stage = await openStage(plan)
  try {
    if (stills) {
      for (const still of stills) {
        const file = join(out, `still-${still}.png`)
        await writeFile(file, await stage.frame(still))
        console.log(file)
      }
      return
    }
    const from = option('--from') ?? 0,
      to = Math.min(option('--to') ?? plan.duration, plan.duration)
    const partial = from > 0 || to < plan.duration
    const video = join(out, partial ? `part-${from}-${to}.mp4` : 'video-only.mp4')
    const encode = encoder(video, fps)
    const total = Math.round((to - from) * fps)
    const began = Date.now()
    for (let i = 0; i < total; i++) {
      await encode.write(await stage.frame(from + i / fps))
      if (i % 150 === 0) {
        const rate = (i + 1) / ((Date.now() - began) / 1000)
        console.log(`frame ${i}/${total}, ${rate.toFixed(1)} fps, ${((total - i) / rate / 60).toFixed(1)} min left`)
      }
    }
    await encode.end()
    if (partial) return console.log(video)
    await finish(plan, video)
  } finally {
    await stage.close()
  }
}

if (!existsSync(join(audioDir, 'music.mp3')))
  throw new Error('Generate the audio first: node scripts/promo-video/audio.mjs')
for (const dir of Object.values(recordings))
  if (!existsSync(dir) || !(await readdir(dir)).length)
    throw new Error('Record the demos first: node scripts/promo-video/record.mjs')
await main()
