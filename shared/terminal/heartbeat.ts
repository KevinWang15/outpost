import { terminalConnectionPolicy as policy } from '../protocol'

// Browser WebSockets don't expose transport pings. Check the application
// after wake and while idle, with at most one outstanding probe per attachment.
export class TerminalHeartbeat {
  private timer?: ReturnType<typeof setTimeout>
  private pending?: { id: string; deadline: number }

  constructor(
    private send: (id: string) => void,
    private lost: () => void,
  ) {}

  start() {
    this.stop()
    this.timer = setTimeout(() => this.check(policy.probeMs), policy.heartbeatMs)
  }

  wake() {
    this.check(policy.wakeProbeMs)
  }

  private check(timeout: number) {
    clearTimeout(this.timer)
    const sending = !this.pending
    const id = this.pending?.id ?? crypto.randomUUID()
    // Wake events can shorten the deadline, never extend it.
    const deadline = Math.min(this.pending?.deadline ?? Infinity, Date.now() + timeout)
    this.pending = { id, deadline }
    this.timer = setTimeout(this.lost, Math.max(0, deadline - Date.now()))
    if (sending) this.send(id)
  }

  accept(id: string, ok: boolean) {
    if (id !== this.pending?.id) return false
    if (ok) this.start()
    else this.lost()
    return true
  }

  stop() {
    clearTimeout(this.timer)
    this.pending = undefined
  }
}
