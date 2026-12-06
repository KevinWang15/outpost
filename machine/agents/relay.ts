import { platformCommand } from '../windows'
// The stdio relay under each `outpost-terminal agent <tool>` transport: newline-
// delimited JSON-RPC between Outpost's chat host and a coding tool's own ACP
// server, which a transport may adjust in either direction.
import { spawn } from 'node:child_process'
import { createInterface } from 'node:readline'

export type Message = Record<string, unknown> & { id?: unknown; method?: unknown; params?: unknown }

export const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value)

interface Adjust {
  /** A message from the chat host, changed in place before the tool reads it. */
  toAgent?(message: Message): void
  /** A message from the tool. Return the messages the chat host receives instead (none drops it). */
  toClient?(message: Message): Message[]
}

export async function relay(command: string, args: string[], adjust: Adjust) {
  const child = spawn(...platformCommand(command, args), { windowsHide: true, stdio: ['pipe', 'pipe', 'inherit'] })
  const lines = (input: NodeJS.ReadableStream, each: (message: Message) => void) =>
    createInterface({ input, crlfDelay: Infinity }).on('line', line => {
      let message: unknown
      try {
        message = JSON.parse(line)
      } catch {
        child.kill()
        return
      }
      if (!isRecord(message)) return void child.kill()
      each(message)
    })
  lines(child.stdout, message => {
    for (const out of adjust.toClient ? adjust.toClient(message) : [message])
      process.stdout.write(`${JSON.stringify(out)}\n`)
  })
  lines(process.stdin, message => {
    adjust.toAgent?.(message)
    child.stdin.write(`${JSON.stringify(message)}\n`)
  })
  process.stdin.on('end', () => child.stdin.end())
  // A dead native server must close the ACP transport even while ours stays open.
  const code = await new Promise<number>(resolve => child.on('exit', status => resolve(status ?? 1)))
  process.exit(code)
}
