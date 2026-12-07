// Generate the promo video's narration and music with ElevenLabs.
// Usage: ELEVENLABS_API_KEY=… node scripts/promo-video/audio.mjs [voice] [music]
// Files go to test-results/promo-video/audio/. A take is recorded again when its
// line changes; other files are kept, so delete the music to compose it again.
import { existsSync } from 'node:fs'
import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { execFileSync } from 'node:child_process'
import { audioDir } from './paths.mjs'
import { model, scenes, voices } from './script.mjs'

const key = process.env.ELEVENLABS_API_KEY
const api = 'https://api.elevenlabs.io/v1'

async function post(path, body, accept = 'application/json') {
  for (let attempt = 1; ; attempt++) {
    const response = await fetch(api + path, {
      method: 'POST',
      headers: { 'xi-api-key': key, 'Content-Type': 'application/json', Accept: accept },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(600_000),
    })
    if (response.ok) return response
    const text = await response.text()
    if (attempt < 3 && (response.status === 429 || response.status >= 500)) {
      await new Promise(resolve => setTimeout(resolve, 5000 * attempt))
      continue
    }
    throw new Error(`${path}: HTTP ${response.status} ${text.slice(0, 300)}`)
  }
}

const duration = file =>
  Number(
    execFileSync('ffprobe', ['-v', 'error', '-show_entries', 'format=duration', '-of', 'csv=p=0', file]).toString(),
  )

/** Every line of the script in order, with the file its take is kept in. */
export const takes = scenes.flatMap(scene =>
  scene.lines.map(([speaker, text], index) => ({
    scene: scene.id,
    index,
    speaker,
    text,
    file: `voice-${scene.id}-${index}`,
  })),
)

/** One take per line, with character timings for the captions, cues and trimming. */
async function narration() {
  for (const [i, take] of takes.entries()) {
    const audio = join(audioDir, `${take.file}.mp3`)
    const timing = join(audioDir, `${take.file}.json`)
    if (existsSync(audio) && existsSync(timing)) {
      const kept = JSON.parse(await readFile(timing, 'utf8'))
      if (kept.text === take.text && kept.speaker === take.speaker) continue
    }
    const voice = voices[take.speaker]
    const response = await post(`/text-to-speech/${voice.id}/with-timestamps?output_format=mp3_44100_192`, {
      text: take.text,
      model_id: model,
      voice_settings: voice.settings,
      // Neighbouring lines keep the delivery continuous across separate takes.
      previous_text: takes[i - 1]?.text,
      next_text: takes[i + 1]?.text,
    })
    const { audio_base64, alignment } = await response.json()
    await writeFile(audio, Buffer.from(audio_base64, 'base64'))
    await writeFile(timing, JSON.stringify({ ...take, alignment, duration: duration(audio) }))
    console.log(`${take.file} (${take.speaker}): ${duration(audio).toFixed(2)} s`)
  }
}

// The score follows the story: gentle while the problem is set up, tense as it
// sharpens, a lift on "Meet Outpost", a steady groove under the tour, and a
// resolved ending. Its sections are cut to the timeline (render.mjs --plan).
const shared = ['no vocals', 'no singing', 'no lyrics', 'no harsh distortion']
const sections = [
  [
    'hook',
    'Intro',
    ['sparse soft analog pluck arpeggio', 'warm pad swell', 'curious and hopeful', 'very gentle, no drums'],
  ],
  [
    'friction',
    'Tension',
    [
      'same motif in a minor colour',
      'muted pulsing bass',
      'subtle ticking hi-hat',
      'restrained, slightly unsettled',
      'builds toward a lift',
    ],
  ],
  [
    'reveal',
    'Lift',
    ['bright major lift', 'kick and claps enter', 'rising synth arpeggio', 'optimistic, energetic arrival'],
  ],
  [
    'tour',
    'Groove A',
    [
      'steady driving mid-tempo electronic groove',
      'warm rounded bass',
      'crisp hats',
      'airy plucks',
      'energetic but voice-over friendly',
    ],
  ],
  [
    'history',
    'Groove B',
    [
      'groove continues with fresh variation',
      'glassy plucks and light percussion fills',
      'keeps momentum',
      'voice-over friendly',
    ],
  ],
  [
    'outro',
    'Resolve',
    ['broad warm pads', 'groove thins out', 'confident uplifting ending', 'final chord rings out and fades to silence'],
  ],
]
export const musicFile = 'music.mp3'

async function score() {
  const file = join(audioDir, musicFile)
  if (existsSync(file)) return
  const planFile = join(audioDir, '..', 'timeline.json')
  if (!existsSync(planFile)) throw new Error('Build the timeline first: node scripts/promo-video/render.mjs --plan')
  const plan = JSON.parse(await readFile(planFile, 'utf8'))
  const ms = seconds => Math.round(seconds * 1000)
  const starts = sections.map(([id]) => plan.scenes.find(scene => scene.id === id).start)
  const composition = {
    positive_global_styles: [
      'modern minimal electronic',
      'tech product launch film score',
      'clean polished production',
      '110 bpm',
      'D major',
      'instrumental',
      'warm, confident and optimistic',
    ],
    negative_global_styles: ['vocals', 'lyrics', 'heavy metal', 'dubstep', 'lo-fi hiss', 'cinematic trailer braams'],
    sections: sections.map(([, section_name, positive_local_styles], i) => ({
      section_name,
      positive_local_styles,
      negative_local_styles: shared,
      duration_ms: ms((starts[i + 1] ?? plan.duration) - starts[i]),
      lines: [],
    })),
  }
  const response = await post(
    '/music?output_format=mp3_44100_192',
    { composition_plan: composition, model_id: 'music_v1', respect_sections_durations: true },
    'audio/mpeg',
  )
  await writeFile(file, Buffer.from(await response.arrayBuffer()))
  await writeFile(join(audioDir, 'music.json'), JSON.stringify({ composition, duration: plan.duration }, null, 2))
  console.log(`music: ${duration(file).toFixed(1)} s`)
}

if (import.meta.url === `file://${process.argv[1]}`) {
  if (!key) throw new Error('Set ELEVENLABS_API_KEY.')
  await mkdir(audioDir, { recursive: true })
  const parts = process.argv.slice(2)
  const all = parts.length === 0
  if (all || parts.includes('voice')) await narration()
  if (all || parts.includes('music')) await score()
}
