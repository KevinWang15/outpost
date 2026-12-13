// OpenCode's server plugin hooks run in the TUI worker. Keep ACP stdout strictly JSON-RPC.
import { spawnSync } from 'node:child_process'

export default async function outpost() {
  if (!process.stdout.isTTY || process.env.OUTPOST_DRIVER !== 'terminal') return {}

  const [command, ...args] = JSON.parse(process.env.OUTPOST_OPENCODE_HOOK)
  const children = new Set()
  let active
  let failed = false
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
      failed = false
      spawnSync(command, args, {
        input: JSON.stringify({ hook_event_name: 'UserPromptSubmit', session_id: sessionID }),
        stdio: ['pipe', 'ignore', 'ignore'],
        timeout: 3000,
      })
      report('working')
    },
    event: async ({ event: { type, properties: p } }) => {
      if (type === 'session.created' && p.info.parentID) children.add(p.info.id)
      if (!active || p?.sessionID !== active) return
      if (type === 'session.error') {
        failed = true
        report('error')
      } else if (type === 'permission.asked') report('blocked:kind=permission')
      else if (type === 'question.asked') report('blocked:kind=question')
      else if (['permission.replied', 'question.replied', 'question.rejected'].includes(type)) report('working')
      else if (type === 'session.status' && !failed) report(p.status.type === 'idle' ? 'done' : 'working')
    },
  }
}
