// Launch the shared phone UI with a browser renderer and a loopback dev server.
import { execFile } from 'node:child_process'
import { copyFile, mkdir } from 'node:fs/promises'
import { join, resolve } from 'node:path'
import { setTimeout as delay } from 'node:timers/promises'
import { parseArgs, promisify } from 'node:util'
import { createServer, normalizePath } from 'vite'
import react from '@vitejs/plugin-react-swc'
import { mobileProxy } from './mobile-proxy.mjs'

const { values } = parseArgs({ options: { server: { type: 'string' }, 'no-open': { type: 'boolean' } } })
const address = values.server ?? 'http://127.0.0.1:6620'
const proxy = mobileProxy(address)
const run = promisify(execFile)
const target = 'wasm32-unknown-unknown'
const root = resolve('mobile/web/site')
const assets = resolve('target/mobile-web/public')

async function prepare() {
  await mkdir(assets, { recursive: true })
  const { stdout } = await run(
    'cargo',
    [
      'metadata',
      '--format-version=1',
      '--locked',
      '--filter-platform',
      target,
      '--features',
      'outpost-mobile/web-preview',
    ],
    { maxBuffer: 16 * 1024 * 1024 },
  )
  const { packages } = JSON.parse(stdout)
  const version = packages.find(p => p.name === 'wasm-bindgen').version
  const installed = await run('wasm-bindgen', ['--version']).catch(() => null)
  if (installed?.stdout.trim() !== 'wasm-bindgen ' + version)
    throw Error('Install the matching WASM tools with cargo install wasm-bindgen-cli --locked --version ' + version)
  await copyFile('public/outpost.svg', join(assets, 'outpost.svg'))
}

async function build() {
  const start = Date.now()
  console.log('Building phone preview…')
  const { stderr } = await run(
    'cargo',
    [
      'build',
      '--locked',
      '-p',
      'outpost-mobile',
      '--bin',
      'phone',
      '--features',
      'web-preview',
      '--target',
      target,
      '--target-dir',
      resolve('target'),
    ],
    { env: { ...process.env, CARGO_PROFILE_DEV_DEBUG: '0' }, maxBuffer: 4 * 1024 * 1024 },
  )
  if (stderr.includes('warning: `outpost')) console.warn(stderr)
  await run('wasm-bindgen', [
    '--target',
    'web',
    '--no-typescript',
    '--out-dir',
    assets,
    resolve('target', target, 'debug/phone.wasm'),
  ])
  console.log('Phone ready in ' + ((Date.now() - start) / 1000).toFixed(1) + 's')
}

try {
  await prepare()
  await build()
} catch (err) {
  console.error(err.stderr || err.message)
  process.exit(1)
}

const server = await createServer({
  configFile: false,
  plugins: [react(), proxy],
  define: { 'import.meta.env.OUTPOST_LIVE': JSON.stringify(!!values.server) },
  root,
  publicDir: assets,
  optimizeDeps: { entries: ['browser.html'] },
  server: {
    open: !values['no-open'],
    fs: { allow: [root, assets, resolve('frontend'), resolve('shared')] },
    watch: { ignored: [normalizePath(assets) + '/**'] },
  },
})
const dirs = [
  'mobile/src',
  'mobile/web/main.rs',
  'mobile/web/device.rs',
  'public/apple-touch-icon.png',
  ...[
    'outpost-client',
    'outpost-native-ui',
    'outpost-terminal-view',
    'outpost-protocol',
    'outpost-vt',
    'alacritty_terminal',
  ].map(name => 'crates/' + name + '/src'),
].map(path => normalizePath(resolve(path)))

let building = false
let pending = false
server.watcher.add(dirs)
server.watcher.on('all', async (_event, file) => {
  const changed = normalizePath(file)
  if (!dirs.some(path => changed === path || changed.startsWith(path + '/'))) return
  pending = true
  if (building) return
  building = true
  server.ws.send({ type: 'custom', event: 'phone:building' })
  do {
    // Group files saved together by the editor or rustfmt into one build.
    await delay(100)
    pending = false
    try {
      await build()
      if (!pending) server.ws.send({ type: 'full-reload' })
    } catch (err) {
      const message = err.stderr || err.message
      console.error(message)
      server.ws.send({ type: 'error', err: { message, stack: '' } })
    }
  } while (pending)
  building = false
})
await server.listen()
server.printUrls()
console.log('Live server · ' + new URL(address).origin)
