import { homedir, userInfo } from 'node:os'
import { harnesses } from '../shared/harnesses'
import { machineExecutable, statePath } from './state'
import chatAgents from '../shared/chatAgents.json' with { type: 'json' }
import { platformCommand, psArgs, psQuote, windowsShell } from './windows'
import { which } from './launch'
import { toolInstaller } from '../shared/node/toolInstaller'
import { locked } from './state'
import { runCommand } from '../shared/node/process'
import { loginShell } from '../shared/node/loginShell'
import type { SoftwareId } from '../shared/model'
import { inspectionScript } from '../shared/node/softwareInspection'

/** Inspect the current machine from its execution account's interactive login shell. */
export function inspectSoftware(ids: readonly SoftwareId[], marker: string) {
  if (process.platform === 'win32') return inspectWindowsSoftware(ids, marker)
  return runCommand(
    { executable: 'sh', args: ['-c', loginShell('interactive')], label: 'Software inspection' },
    inspectionScript(ids, marker),
    { timeoutMs: 45000, maxOutputBytes: 256 * 1024 },
  )
}

async function inspectWindowsSoftware(ids: readonly SoftwareId[], marker: string) {
  const shell = windowsShell()
  const fields = ['', marker, homedir(), '', userInfo().username, shell]
  const probes = await Promise.all(
    ids.map(async id => {
      const executable =
        id === 'outpost-terminal'
          ? machineExecutable()
          : id === 'claude-agent-acp'
            ? which('claude-agent-acp', statePath('bin'))
            : which(harnesses.find(tool => tool.id === id)?.command ?? id)
      if (!executable) return [id, '', '127', '']
      try {
        const [program, args] = platformCommand(executable, ['--version'])
        const result = await runCommand({ executable: program, args, label: 'Software inspection' }, '', {
          timeoutMs: 6000,
          maxOutputBytes: 16384,
        })
        return [
          id,
          executable,
          String(result.code ?? 1),
          (result.stdout || result.stderr).replaceAll('\0', '').slice(0, 4096),
        ]
      } catch {
        return [id, executable, '1', 'The Windows version check failed.']
      }
    }),
  )
  return { code: 0, stdout: [...fields, ...probes.flat(), 'END', ''].join('\0'), stderr: '' }
}

export function installTool(id: SoftwareId) {
  if (process.platform === 'win32') {
    const tool = harnesses.find(h => h.id === id)
    const pkg =
      id === 'codex'
        ? '@openai/codex'
        : id === 'claude'
          ? '@anthropic-ai/claude-code'
          : id === 'claude-agent-acp'
            ? chatAgents.claude.package + '@' + chatAgents.claude.version
            : tool?.installer && 'npm' in tool.installer
              ? tool.installer.npm
              : null
    if (!pkg) throw new Error('Install ' + (tool?.label ?? id) + ' for this Windows account and refresh Software.')
    const npm = which('npm')
    if (!npm) throw new Error('Install Node.js and npm for this Windows account, then run setup again.')
    const args = ['install', '--global', '--prefix', statePath('bin'), pkg]
    return locked(`software-install-${id}`, () =>
      runCommand(
        {
          executable: windowsShell(),
          args: psArgs('& ' + [npm, ...args].map(psQuote).join(' ') + '\nexit $LASTEXITCODE'),
          label: 'Software installation',
        },
        '',
        { timeoutMs: 15 * 60000, maxOutputBytes: 256 * 1024 },
      ),
    )
  }
  return locked(`software-install-${id}`, () =>
    runCommand(
      { executable: 'sh', args: ['-c', loginShell('noninteractive')], label: 'Software installation' },
      toolInstaller(id),
      { timeoutMs: 15 * 60_000, maxOutputBytes: 256 * 1024 },
    ),
  )
}
