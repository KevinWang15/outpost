import { spawn } from 'node:child_process'
import { createInterface } from 'node:readline'
import macProgram from './clipboard-macos.jxa' with { type: 'text' }
import windowsProgram from './clipboard-windows.ps1' with { type: 'text' }
import { locked } from './state'
import type { TerminalClipboard } from './terminalFileRequests'

/** Mac and Windows harnesses read the interactive account's system clipboard.
 * Serialize offers across Outpost workers so two sessions cannot exchange images. */
export function systemClipboard(powershell?: string, pasteboard?: string): TerminalClipboard & { close(): void } {
  const lifetime = new AbortController()
  const command = powershell || '/usr/bin/osascript'
  const args = powershell
    ? [
        '-NoLogo',
        '-NoProfile',
        '-NonInteractive',
        '-STA',
        '-EncodedCommand',
        Buffer.from(windowsProgram, 'utf16le').toString('base64'),
      ]
    : ['-l', 'JavaScript', '-e', macProgram, ...(pasteboard ? [pasteboard] : [])]
  return {
    close: () => lifetime.abort(),
    async paste(image, viewer, sendKey) {
      const signal = AbortSignal.any([viewer, lifetime.signal])
      return locked(
        'system-clipboard',
        async () => {
          signal.throwIfAborted()
          const decoded = new Bun.Image(image.bytes, { maxPixels: 32 * 1024 * 1024 })
          const { width, height } = await decoded.metadata()
          if (!width || !height || width * height > 32 * 1024 * 1024)
            throw Error('Clipboard image exceeds the pixel limit.')
          const png = image.mime === 'image/png' ? image.bytes : await decoded.png().bytes()
          signal.throwIfAborted()
          const child = spawn(command, args, { stdio: ['pipe', 'pipe', 'ignore'], windowsHide: true })
          const done = new Promise<number | null>((resolve, reject) => {
            child.once('error', reject)
            child.once('close', resolve)
          })
          void done.catch(() => {})
          const lines = createInterface({ input: child.stdout })
          child.stdin.on('error', () => {}) // A helper can exit before reading its input.
          child.stdin.end(png)
          const timeout = setTimeout(() => child.kill(), 20_000)
          let sent = false
          let read = false
          try {
            for await (const line of lines) {
              if (line === 'offered' && !sent) {
                signal.throwIfAborted()
                sendKey()
                sent = true
              } else if (line === 'read' && sent) read = true
            }
            if ((await done) !== 0) throw Error('Could not offer the image on the target system clipboard.')
            signal.throwIfAborted()
            return read
          } finally {
            clearTimeout(timeout)
            // On cancellation, give the provider time to finish its bounded offer and preserve the image.
            if (child.exitCode === null && child.signalCode === null) {
              const cleanup = setTimeout(() => child.kill(), 10_000)
              try {
                await done
              } finally {
                clearTimeout(cleanup)
              }
            }
          }
        },
        0,
      )
    },
  }
}
