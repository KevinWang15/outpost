// Each web scene gets its own short-lived server, machine account and activity log.
import { execFileSync } from 'node:child_process'
import { mkdirSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('../../', import.meta.url))
const native = [
  'desktop-agents',
  'desktop-history',
  'desktop-files',
  'desktop-upload',
  'desktop-servers',
  'desktop-images',
  'desktop-find',
]
const web = ['local-machine', 'new-session', 'shared-files', 'channel', 'activity', 'proxy', 'phone']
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
  // Hold the starting point and result long enough to read. Intermediate frames
  // come from changing the input and selecting the match inside GPUI.
  const typing = (prefix, count) => Array.from({ length: count }, (_, i) => [prefix + i, i === count - 1 ? 1.7 : 0.16])
  const timelines = {
    'desktop-agents': [
      ['agents-start', 2.6],
      ['agents-step-0', 0.9],
      ['agents-step-1', 0.9],
      ['agents-payments-done', 2.6],
      ['agents-indexer-done', 2.2],
      ['agents-indexer', 4],
    ],
    'desktop-history': [
      ['history-ask', 2.4],
      ['history-search', 2.6],
      ['history-context', 1.6],
      ['history-answer', 5],
    ],
    'desktop-files': [
      ['files-start', 1.8],
      ['files-sent', 2.6],
      ['files-panel', 2.2],
      ['files-image', 2.8],
      ['files-proposal', 4],
    ],
    'desktop-upload': [
      ['upload-start', 2],
      ['upload-menu', 2.6],
      ['upload-progress-0', 0.5],
      ['upload-progress-1', 0.5],
      ['upload-progress-2', 0.5],
      ['upload-progress-3', 0.5],
      ['upload-pasted', 2.4],
      ['upload-answer', 4.5],
    ],
    'desktop-servers': [
      ['desktop-two-servers-split', 2.2],
      ['desktop-two-servers', 2.6],
      ['desktop-two-servers-picker', 1.8],
      ...typing('picker-', 8),
      ['selected', 3],
    ],
    'desktop-images': [
      ['image-start', 1.2],
      ['image-inline', 3],
      ['image-viewer', 3],
    ],
    'desktop-find': [['selected', 1.6], ['find', 1.3], ...typing('find-', 6), ['next-match', 2.6]],
  }
  for (const name of scenes.filter(s => native.includes(s))) {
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
