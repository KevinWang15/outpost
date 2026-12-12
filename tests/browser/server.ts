// Backend for browser tests: spawns compiled Rust `outpost-server` in local mode
// with a disposable fixture home where each local target gets its own isolated
// machine home populated with fixture coding tools and Rust `outpost-terminal`.
import { execFileSync, spawn } from 'node:child_process'
import { createHash } from 'node:crypto'
import { chmod, copyFile, mkdir, mkdtemp, readFile, realpath, rm, symlink, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { quote } from '../../shared/shell'

const root = fileURLToPath(new URL('../..', import.meta.url))
const fixtures = join(root, 'tests', 'fixtures')
const ext = process.platform === 'win32' ? '.exe' : ''
const serverBin = process.env.OUTPOST_SERVER_BIN ?? join(root, 'target', 'debug', `outpost-server${ext}`)
const terminalBin = process.env.OUTPOST_TERMINAL_BIN ?? join(root, 'target', 'debug', `outpost-terminal${ext}`)

async function populateFixtureHome(home: string, copyGitFrom?: string) {
  const bin = join(home, 'bin')
  const stateDir = join(home, '.outpost')
  const service = join(stateDir, 'bin')
  await mkdir(bin, { recursive: true })
  await mkdir(stateDir, { recursive: true, mode: 0o700 })
  await chmod(stateDir, 0o700)
  await mkdir(service, { recursive: true, mode: 0o700 })
  await symlink(terminalBin, join(service, 'outpost-terminal'))
  for (const tool of ['claude', 'codex', 'kimi', 'dsh', 'agy', 'pi', 'omp', 'opencode', 'nex']) {
    const dest = join(bin, tool)
    await copyFile(join(fixtures, 'coding-tool-fixture.py'), dest)
    await chmod(dest, 0o700)
  }
  await copyFile(join(fixtures, 'pi-rpc-fixture.py'), join(bin, 'pi-rpc-fixture'))
  await chmod(join(bin, 'pi-rpc-fixture'), 0o700)
  await copyFile(join(fixtures, 'acp-agent-fixture.py'), join(bin, 'acp-agent-fixture'))
  await chmod(join(bin, 'acp-agent-fixture'), 0o700)
  await copyFile(join(fixtures, 'opencode_store.py'), join(bin, 'opencode_store.py'))
  await copyFile(join(fixtures, 'acp-agent-fixture.py'), join(service, 'claude-agent-acp'))
  await chmod(join(service, 'claude-agent-acp'), 0o700)
  for (const name of ['.bash_profile', '.zprofile']) {
    await writeFile(join(home, name), `export PATH=${quote(bin)}:"$PATH"\n`)
  }
  await writeFile(join(home, '.hushlogin'), '')
  if (copyGitFrom) {
    execFileSync('cp', ['-a', copyGitFrom, join(home, 'fork-project')], { stdio: 'pipe' })
  }
  const shared = join(home, 'shared-terminal')
  await mkdir(shared, { recursive: true })
  await Promise.all(['capture-input', 'answer-prompts'].map(file => writeFile(join(shared, file), '')))
}

const directory = await realpath(await mkdtemp(join(tmpdir(), 'outpost-browser-')))
const home = join(directory, "home with 'quotes")
const templateHome = join(directory, 'template-home')
const nodesDir = join(directory, 'nodes')
const dataDir = join(directory, 'data')
const assetsDir = join(directory, 'assets')
await mkdir(nodesDir, { recursive: true })
await mkdir(dataDir, { recursive: true })
await mkdir(assetsDir, { recursive: true })

// Prepare offline machine asset dir for the host architecture.
const platformName =
  process.platform === 'darwin'
    ? `outpost-terminal-darwin-${process.arch}`
    : `outpost-terminal-linux-${process.arch === 'arm64' ? 'arm64' : 'x64'}`
await symlink(terminalBin, join(assetsDir, platformName))
const digest = createHash('sha256')
  .update(await readFile(terminalBin))
  .digest('hex')
await writeFile(join(assetsDir, 'SHA256SUMS'), `${digest}  ${platformName}\n`)

// Initialize a template git repo for fork-worktree tests.
const project = join(directory, 'fork-project-seed')
const gitEnv: NodeJS.ProcessEnv = { ...process.env, HOME: directory }
execFileSync('git', ['init', '-b', 'main', project], { env: gitEnv, stdio: 'pipe' })
execFileSync(
  'git',
  [
    '-C',
    project,
    '-c',
    'user.name=Fixture',
    '-c',
    'user.email=fixture@example.com',
    'commit',
    '--allow-empty',
    '-m',
    'Initial commit',
  ],
  { env: gitEnv, stdio: 'pipe' },
)

await populateFixtureHome(home, project)
await populateFixtureHome(templateHome, project)

// Wrap `$HOME/.outpost/bin/outpost-terminal` so every local target's distinct socket path
// lazily provisions and routes to its own isolated machine fixture home.
const binPath = join(home, '.outpost', 'bin', 'outpost-terminal')
const realBinPath = `${binPath}.real`
await rm(binPath, { force: true })
await symlink(terminalBin, realBinPath)
await writeFile(
  binPath,
  `#!/bin/sh
set -eu
case "\${1:-}:\${2:-}" in
  node:--socket|--version:--socket)
    sock="$3"
    # Key the isolated fixture machine home by the active local target UUID (from outpost.sqlite)
    # so deleting & re-adding a local target in Playwright tests provisions a fresh machine home
    # even though outpost-server faithfully preserves local_node_id across re-adds.
    tid=$(python3 -c 'import sqlite3,sys
try:
 c=sqlite3.connect(sys.argv[1],timeout=2)
 r=c.execute("SELECT id FROM targets WHERE kind=? LIMIT 1", ("local",)).fetchone()
 print(r[0] if r else "")
except Exception:
 pass' ${quote(join(dataDir, 'outpost.sqlite'))} 2>/dev/null || true)
    key="\${tid:-\${sock##*/}}"
    machine=${quote(nodesDir)}/"$key"
    if [ ! -d "$machine" ]; then
      lock="$machine.lock"
      while ! mkdir "$lock" 2>/dev/null; do
        sleep 0.02
      done
      tmp=""
      cleanup_lock() {
        [ -n "$tmp" ] && rm -rf "$tmp" 2>/dev/null || true
        rmdir "$lock" 2>/dev/null || true
      }
      trap cleanup_lock EXIT INT TERM HUP
      if [ ! -d "$machine" ]; then
        tmp="$machine.tmp.$$"
        cp -a ${quote(templateHome)} "$tmp"
        chmod 700 "$tmp/.outpost"
        printf 'export PATH="%s":"$PATH"\\n' "$machine/bin" > "$tmp/.bash_profile"
        printf 'export PATH="%s":"$PATH"\\n' "$machine/bin" > "$tmp/.zprofile"
        HOME="$tmp" "$tmp/.outpost/bin/outpost-terminal" enroll ssh "$sock" </dev/null >/dev/null 2>&1
        mv "$tmp" "$machine"
        tmp=""
      fi
      trap - EXIT INT TERM HUP
      rmdir "$lock" 2>/dev/null || true
    fi
    export HOME="$machine"
    export CODEX_HOME="$machine/.codex"
    export CLAUDE_CONFIG_DIR="$machine/.claude"
    export KIMI_CODE_HOME="$machine/.kimi-code"
    export DSH_HOME="$machine/.dsh"
    export ANTIGRAVITY_GEMINI_DIR="$machine/.gemini"
    export PATH="$machine/bin:$PATH"
    exec "$machine/.outpost/bin/outpost-terminal" "$@"
    ;;
esac
exec ${quote(realBinPath)} "$@"
`,
  { mode: 0o700 },
)
await chmod(binPath, 0o700)

const env: NodeJS.ProcessEnv = { ...process.env }
for (const key of Object.keys(env)) {
  if (key.startsWith('OUTPOST_')) delete env[key]
}
delete env.TMUX
delete env.PI_IMAGE_PROTOCOL
delete env.PI_FORCE_IMAGE_PROTOCOL
Object.assign(env, {
  HOME: home,
  CODEX_HOME: join(home, '.codex'),
  CLAUDE_CONFIG_DIR: join(home, '.claude'),
  KIMI_CODE_HOME: join(home, '.kimi-code'),
  DSH_HOME: join(home, '.dsh'),
  ANTIGRAVITY_GEMINI_DIR: join(home, '.gemini'),
  SHELL: '/bin/bash',
  PATH: `${join(home, 'bin')}:${process.env.PATH ?? '/usr/bin:/bin'}`,
  OUTPOST_MODE: 'local',
  OUTPOST_DATA_DIR: dataDir,
  OUTPOST_TERMINAL_ASSET_DIR: assetsDir,
  OUTPOST_HISTORY: '0',
  OUTPOST_SSH_MULTIPLEX: '0',
  HOST: '127.0.0.1',
  PORT: String(Number(process.env.PORT ?? 4179)),
})

const child = spawn(serverBin, [], { env, stdio: ['ignore', 'inherit', 'inherit'] })
console.log(`browser test backend starting; home ${directory}`)

let shuttingDown = false
async function cleanup(code: number) {
  if (shuttingDown) return
  shuttingDown = true
  if (child.exitCode === null) {
    child.kill('SIGTERM')
    await new Promise<void>(resolve => {
      const timer = setTimeout(() => {
        child.kill('SIGKILL')
        resolve()
      }, 4000)
      child.once('exit', () => {
        clearTimeout(timer)
        resolve()
      })
    })
  }
  // Stop any detached `outpost-terminal` daemons spawned under our temp homes before deleting them.
  if (process.platform === 'linux') {
    try {
      execFileSync(
        'python3',
        [
          '-c',
          `import os, signal, sys
from pathlib import Path
needle = sys.argv[1].encode()
me = os.getpid()
for entry in os.listdir('/proc'):
    if not entry.isdigit() or int(entry) == me:
        continue
    try:
        if needle in Path('/proc', entry, 'environ').read_bytes():
            os.kill(int(entry), signal.SIGTERM)
    except OSError:
        pass`,
          directory,
        ],
        { stdio: 'ignore' },
      )
    } catch {
      // Best-effort cleanup.
    }
  }
  await rm(directory, { recursive: true, force: true }).catch(() => {})
  process.exit(code)
}

child.once('exit', code => {
  void cleanup(code ?? 0)
})
for (const signal of ['SIGINT', 'SIGTERM'] as const) {
  process.once(signal, () => {
    void cleanup(0)
  })
}
