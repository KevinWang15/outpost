// Record the README demos at video quality for the promo video. Web scenes run
// at twice the GIFs' resolution with every painted frame and the pointer's path;
// native scenes keep their full-size frames. GIFs and docs/images are untouched.
// Needs what `npm run docs:demo` needs: see scripts/readme-demo/README.md.
import { execFileSync } from 'node:child_process'
import { cp, mkdir, readdir, rm } from 'node:fs/promises'
import { join } from 'node:path'
import { recordings, root } from './paths.mjs'

const native = [
  'desktop-agents',
  'desktop-history',
  'desktop-files',
  'desktop-upload',
  'desktop-servers',
  'desktop-images',
  'desktop-find',
]
const web = ['local-machine', 'new-session', 'channel', 'shared-files', 'activity', 'proxy', 'phone']
const requested = process.argv.slice(2)
const scenes = requested.length ? requested : [...native, ...web]

for (const name of scenes.filter(s => web.includes(s)))
  await rm(join(recordings.web, name), { recursive: true, force: true })
await mkdir(recordings.web, { recursive: true })
execFileSync(process.execPath, ['scripts/readme-demo/capture.mjs', ...scenes], {
  cwd: root,
  stdio: 'inherit',
  env: { ...process.env, OUTPOST_DEMO_VIDEO: recordings.web },
})
if (scenes.some(s => native.includes(s))) {
  const frames = join(root, 'test-results/readme-demo/native')
  await mkdir(recordings.native, { recursive: true })
  for (const file of (await readdir(frames)).filter(f => f.endsWith('.png')))
    await cp(join(frames, file), join(recordings.native, file))
}
console.log('Recordings in', join(recordings.web, '..'))
