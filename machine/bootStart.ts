// The outbound connection's boot start, kept in the execution account itself so
// setup needs no administrator: a systemd user service when the account may run
// services while logged out (lingering), or else an entry in its crontab.
import { execFile, spawn } from 'node:child_process'
import { existsSync, mkdirSync, openSync, rmSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { promisify } from 'node:util'
import { windowsQuery } from './windows'
import { quote } from '../shared/shell'
import { machineExecutable, state, statePath } from './state'

const execute = promisify(execFile)
const unit = 'outpost-machine.service'
/** Marks the crontab line Outpost owns. */
const marker = '# outpost-machine'

type BootStart = 'systemd' | 'cron' | 'windows-logon'

const home = () => dirname(state.directory)
const unitDirectory = () => join(process.env.XDG_CONFIG_HOME || join(home(), '.config'), 'systemd', 'user')
const log = () => statePath('logs', 'outbound.log')

const run = (program: string, ...args: string[]) => execute(program, args, { timeout: 30_000 })
const succeeds = (program: string, ...args: string[]) =>
  run(program, ...args).then(
    () => true,
    () => false,
  )

const unitFile = () => `[Unit]
Description=Outpost enrolled machine connection
After=network-online.target
Wants=network-online.target
[Service]
ExecStart=${quote(machineExecutable())} connect
Restart=on-failure
RestartSec=5s
KillMode=process
[Install]
WantedBy=default.target
`

/** Every minute, start the connection unless it runs: `connect` exits at once while
 * another holds its lock. This also starts it after boot and after a crash. */
const cronLine = () => `* * * * * ${quote(machineExecutable())} connect >>${quote(log())} 2>&1 ${marker}`

/** The account's user manager runs at boot and after logout. An account may
 * usually turn this on for itself; where it may not, its user service would stop
 * at logout, so it is not used. */
async function lingering() {
  if (!(await succeeds('systemctl', '--user', 'show-environment'))) return false
  const uid = String(process.getuid!())
  const linger = async () =>
    (
      await run('loginctl', 'show-user', uid, '--property=Linger', '--value').catch(() => ({ stdout: '' }))
    ).stdout.trim()
  if ((await linger()) === 'yes') return true
  await succeeds('loginctl', 'enable-linger')
  return (await linger()) === 'yes'
}

/** The account's crontab lines, or null when it cannot be read: rewriting a table
 * that could not be read would lose its entries. Listing an account that has none
 * fails: "no crontab for dev" (cronie, Debian's cron), "can't open 'dev': No such
 * file or directory" (BusyBox). */
async function crontab(): Promise<string[] | null> {
  try {
    return (await run('crontab', '-l')).stdout.split('\n').filter(Boolean)
  } catch (error) {
    const message = String((error as { stderr?: unknown }).stderr ?? '')
    return /no crontab|no such file/i.test(message) ? [] : null
  }
}

function writeCrontab(lines: string[]) {
  return new Promise<void>((resolve, reject) => {
    const child = spawn('crontab', ['-'], { stdio: ['pipe', 'ignore', 'pipe'] })
    let error = ''
    child.stderr.on('data', data => (error += data))
    child.on('error', reject)
    child.on('exit', code => (code === 0 ? resolve() : reject(Error(error.trim() || 'crontab failed.'))))
    child.stdin.end(lines.length ? lines.join('\n') + '\n' : '')
  })
}

/** Start the connection now, outside this setup's shell. */
function startNow() {
  mkdirSync(dirname(log()), { recursive: true, mode: 0o700 })
  const output = openSync(log(), 'a', 0o600)
  spawn(machineExecutable(), ['connect'], {
    detached: true,
    windowsHide: true,
    stdio: ['ignore', output, output],
  }).unref()
}

// A Startup shortcut runs in this user's interactive desktop and can be disabled
// in Windows Startup Apps. Service accounts have a different system clipboard.
function windowsStartup(action: 'install' | 'remove' | 'status') {
  return windowsQuery(
    `
$startup = [Environment]::GetFolderPath('Startup')
if (!$startup) { $startup = Join-Path $env:APPDATA 'Microsoft\\Windows\\Start Menu\\Programs\\Startup' }
if ('${action}' -eq 'install') { [void][IO.Directory]::CreateDirectory($startup) }
$path = Join-Path $startup 'Outpost Machine.lnk'
$shell = New-Object -ComObject WScript.Shell
$link = $shell.CreateShortcut($path)
$owned = (Test-Path -LiteralPath $path) -and ([IO.Path]::GetDirectoryName($link.TargetPath) -eq (Split-Path $env:OUTPOST_MACHINE_EXE)) -and ($link.Arguments -eq 'connect')
if ('${action}' -eq 'status') { $owned; return }
if ((Test-Path -LiteralPath $path) -and !$owned) { throw 'The shortcut belongs to another application' }
if ('${action}' -eq 'remove') { if ($owned) { Remove-Item -LiteralPath $path }; return }
$link.TargetPath = $env:OUTPOST_MACHINE_EXE
$link.Arguments = 'connect'
$link.Description = 'Connect this Windows account to its enrolled Outpost server'
$link.WindowStyle = 7
$link.Save()
`,
    { ...process.env, OUTPOST_MACHINE_EXE: machineExecutable() },
  )
}

/** Start the connection at boot and now. Returns how it starts at boot, or null
 * when this account has no way to (it then runs until the machine restarts). */
export async function installBootStart(): Promise<BootStart | null> {
  if (process.platform === 'win32') {
    windowsStartup('install')
    startNow()
    return 'windows-logon'
  }
  await removeBootStart()
  if (await lingering()) {
    const directory = unitDirectory()
    mkdirSync(directory, { recursive: true, mode: 0o700 })
    writeFileSync(join(directory, unit), unitFile(), { mode: 0o600 })
    await run('systemctl', '--user', 'daemon-reload')
    await run('systemctl', '--user', 'enable', unit)
    await run('systemctl', '--user', 'restart', unit)
    return 'systemd'
  }
  const lines = await crontab()
  // An account cron does not serve (cron.allow, say) cannot write one.
  const cron =
    lines !== null &&
    (await writeCrontab([...lines, cronLine()]).then(
      () => true,
      () => false,
    ))
  startNow()
  return cron ? 'cron' : null
}

/** How the connection starts at boot, as installed. */
export async function bootStart(): Promise<BootStart | null> {
  if (process.platform === 'win32') return windowsStartup('status') === 'True' ? 'windows-logon' : null
  if (existsSync(join(unitDirectory(), unit))) return 'systemd'
  return (await crontab())?.some(line => line.endsWith(marker)) ? 'cron' : null
}

/** Stop starting the connection at boot. A running connection stops by itself
 * once its enrollment is released. */
export async function removeBootStart() {
  if (process.platform === 'win32') {
    windowsStartup('remove')
    return
  }
  const path = join(unitDirectory(), unit)
  if (existsSync(path)) {
    await succeeds('systemctl', '--user', 'disable', unit)
    // Without a reachable user manager, removing its files is what disabling does.
    rmSync(join(unitDirectory(), 'default.target.wants', unit), { force: true })
    rmSync(path, { force: true })
    await succeeds('systemctl', '--user', 'daemon-reload')
  }
  const lines = await crontab()
  if (lines?.some(line => line.endsWith(marker))) await writeCrontab(lines.filter(line => !line.endsWith(marker)))
}
