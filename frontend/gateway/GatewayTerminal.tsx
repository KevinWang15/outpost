import { useEffect, useRef, useState } from 'react'
import type { GatewayServer } from '../../shared/auth'
import type { Session, Target } from '../../shared/model'
import type { ServerMessage } from '../../shared/protocol'
import { outpostVersion } from '../../shared/outpostRelease'
import { useAuth } from '../auth/useAuth'
import { remoteScreen } from '../terminal/remoteScreen'
import { Dialog } from '../ui/Dialog'

export default function GatewayTerminal({
  server,
  target,
  session,
  onClose,
}: {
  server: GatewayServer
  target: Target
  session: Session
  onClose: () => void
}) {
  const { gateway } = useAuth()
  const [status, setStatus] = useState('Restoring terminal…')
  const ref = useRef<HTMLDivElement>(null)
  useEffect(() => {
    const url = new URL('/api/gateway/terminal', location.href)
    url.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:'
    const socket = new WebSocket(url)
    socket.binaryType = 'arraybuffer'
    const encoder = new TextEncoder()
    let ready = false
    let stopped = false
    let credits = 0
    let timer: number | undefined
    function stop(reason: string) {
      if (stopped) return
      stopped = true
      setStatus(reason)
      socket.close()
    }
    const screen = remoteScreen(ref.current!, true, stop)
    function credit(n: number) {
      if (stopped) return
      credits += n
      timer ??= window.setTimeout(() => {
        timer = undefined
        if (!stopped && socket.readyState === WebSocket.OPEN)
          socket.send(JSON.stringify({ type: 'ack', bytes: credits }))
        credits = 0
      }, 25)
    }
    screen.term.onData(data => {
      if (!ready || stopped || socket.readyState !== WebSocket.OPEN) return
      const bytes = encoder.encode(data)
      if (!bytes.length) return
      if (socket.bufferedAmount + bytes.length > 1024 * 1024) {
        stop('Input is too large. Disconnected.')
        return
      }
      for (let offset = 0; offset < bytes.length; offset += 65536) socket.send(bytes.subarray(offset, offset + 65536))
    })
    socket.onopen = () =>
      socket.send(
        JSON.stringify({
          serverId: server.id,
          revision: server.revision,
          version: outpostVersion,
          targetId: target.id,
          sessionId: session.id,
        }),
      )
    socket.onmessage = event => {
      if (stopped) return
      if (event.data instanceof ArrayBuffer) {
        const bytes = new Uint8Array(event.data)
        screen.renderer.output(bytes, () => credit(bytes.length))
        return
      }
      const message: ServerMessage = JSON.parse(event.data)
      switch (message.type) {
        case 'ready':
          screen.renderer.flush(() => {
            if (stopped) return
            ready = true
            setStatus('Connected')
            screen.term.focus()
          })
          break
        case 'geometry':
        case 'restore':
        case 'clear':
          screen.renderer.restore(message, () => credit(encoder.encode(event.data).length))
          break
        case 'closed':
          stop(message.message)
          break
        default:
          stop('Unexpected terminal message.')
      }
    }
    socket.onclose = () => stop('Disconnected. Open the terminal again to reconnect.')
    return () => {
      stopped = true
      clearTimeout(timer)
      socket.close()
      screen.dispose()
    }
  }, [server.id, server.revision, session.id, target.id])
  return (
    <Dialog
      title={session.name}
      description={
        [...new Set([server.name, target.name])].join(' · ') +
        ' · ' +
        (gateway?.notice ? 'Screen recording required' : 'Auditing off')
      }
      onClose={onClose}
      className="gateway-terminal"
      footer={
        <>
          <span role="status">{status}</span>
          <button className="button" onClick={onClose}>
            Disconnect
          </button>
        </>
      }
    >
      <div ref={ref} className="gateway-screen" />
    </Dialog>
  )
}
