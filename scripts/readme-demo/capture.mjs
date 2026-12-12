// Each web scene gets its own short-lived server, machine account and activity log.
import { execFileSync } from 'node:child_process'
import { mkdirSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { timelines } from './timelines.mjs'

const root = fileURLToPath(new URL('../../', import.meta.url))
const native = [
  'desktop-agents',
  'desktop-history',
  'desktop-files',
  'desktop-upload',
  'desktop-servers',
  'desktop-images',
  'desktop-find',
  'desktop-todo',
  'desktop-delegate',
]
const web = [
  'local-machine',
  'new-session',
  'shared-files',
  'channel',
  'activity',
  'proxy',
  'providers',
  'web-terminal',
]
const requested = process.argv.slice(2)
const scenes = requested.length ? requested : [...native, ...web]
for (const name of scenes) {
  if (![...native, ...web].includes(name)) throw new Error('Choose a scene from ' + [...native, ...web].join(', '))
}
const run = (command, args, extra = {}) =>
  execFileSync(command, args, { cwd: root, stdio: 'inherit', env: { ...process.env, ...extra } })

if (scenes.some(name => native.includes(name))) {
  const frames = join(root, 'test-results/readme-demo/native')
  mkdirSync(frames, { recursive: true })
  run(
    'cargo',
    [
      'test',
      '--manifest-path',
      'desktop/Cargo.toml',
      '--locked',
      '--features',
      'ui-tests',
      '--test',
      'onboarding_screenshots',
    ],
    {
      OUTPOST_README_FRAMES: frames,
      OUTPOST_ONBOARDING_SCREENSHOTS: frames,
    },
  )
  for (const name of scenes.filter(s => native.includes(s))) {
    // The promo video reads the frames themselves; leave the GIFs alone.
    if (process.env.OUTPOST_DEMO_VIDEO) continue
    const shots = timelines[name]
    const timeline = join(frames, name + '.ffconcat')
    writeFileSync(
      timeline,
      shots.map(([file, seconds]) => "file '" + file + ".png'\nduration " + seconds + '\n').join('') +
        "file '" +
        shots.at(-1)[0] +
        ".png'\n",
    )
    const crop = name === 'desktop-find' ? 'crop=iw*0.76:ih*0.53:0:0,' : ''
    run('ffmpeg', [
      '-hide_banner',
      '-loglevel',
      'error',
      '-y',
      '-f',
      'concat',
      '-i',
      timeline,
      // The concat format repeats the last image so its duration applies; stop
      // at the timeline's end so that image is not held twice as long.
      '-t',
      String(shots.reduce((total, [, seconds]) => total + seconds, 0)),
      '-vf',
      crop +
        'fps=8,scale=1120:-1:flags=lanczos,split[a][b];[a]palettegen[p];[b][p]paletteuse=dither=bayer:bayer_scale=4:diff_mode=rectangle',
      '-loop',
      '0',
      join(root, 'docs/images', name + '.gif'),
    ])
  }
}
for (const name of scenes.filter(s => web.includes(s))) {
  run(
    process.execPath,
    [
      'node_modules/@playwright/test/cli.js',
      'test',
      '--config',
      'scripts/readme-demo/playwright.config.ts',
      '--grep',
      name + '$',
    ],
    { OUTPOST_DEMO_SCENE: name },
  )
}
