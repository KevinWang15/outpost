// OpenCode's server plugin hooks run in the TUI worker. Keep ACP stdout strictly JSON-RPC.
import { spawnSync } from 'node:child_process'

const sessionArg = argv => {
  for (let i = 2; i < argv.length; i++) {
    const a = argv[i]
    if ((a === '--session' || a === '-s') && argv[i + 1]) return argv[i + 1]
    if (a.startsWith('--session=')) return a.slice('--session='.length)
  }
}

export default async function outpost() {
  if (!process.stdout.isTTY || process.env.OUTPOST_DRIVER !== 'terminal') return {}

  const [command, ...args] = JSON.parse(process.env.OUTPOST_OPENCODE_HOOK)
  const children = new Set()
  let active = sessionArg(process.argv)
  // State to report when OpenCode settles into `idle`:
  // 'done' (normal completion), 'error' (unrecovered error), or 'idle' (user Esc abort).
  let idleState = 'done'
  let last
  const report = state => {
    if (last === state) return
    last = state
    process.stdout.write(`\x1b]7501;state=${state}:app=opencode\x07`)
  }

  return {
    'chat.message': async ({ sessionID }) => {
      if (children.has(sessionID)) return
      active = sessionID
      idleState = 'done'
      spawnSync(command, args, {
        input: JSON.stringify({ hook_event_name: 'UserPromptSubmit', session_id: sessionID }),
        stdio: ['pipe', 'ignore', 'ignore'],
        timeout: 3000,
      })
      report('working')
    },
    event: async ({ event: { type, properties: p } }) => {
      if (type === 'session.created' && p?.info?.parentID) children.add(p.info.id)
      if (!active || p?.sessionID !== active) return
      if (type === 'session.error') {
        const name = p?.error?.name
        if (name === 'MessageAbortedError') {
          idleState = 'idle'
        } else if (name === 'ContextOverflowError') {
          // OpenCode emits ContextOverflowError right before auto-compacting into `busy`,
          // or goes straight to `idle` when auto-compaction is disabled. Wait for
          // `session.status` so auto-compaction neither flashes an error badge nor fails delivery.
          idleState = 'error'
        } else {
          idleState = 'error'
          report('error')
        }
      } else if (type === 'permission.asked') report('blocked:kind=permission')
      else if (type === 'question.asked') report('blocked:kind=question')
      else if (['permission.replied', 'question.replied', 'question.rejected'].includes(type)) {
        idleState = 'done'
        report('working')
      } else if (type === 'session.status') {
        const status = p?.status?.type
        if (status === 'idle') {
          if (idleState === 'error' || last === 'working' || last?.startsWith('blocked')) {
            report(idleState)
          }
        } else if (status) {
          // Resuming work (e.g. auto-compaction `busy` or transient `retry`) clears any error latch.
          idleState = 'done'
          report('working')
        }
      }
    },
  }
}
