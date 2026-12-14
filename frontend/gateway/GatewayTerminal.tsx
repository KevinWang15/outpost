import { useEffect, useRef, useState } from 'react'
import type { GatewayServer } from '../../shared/auth'
import type { Session, Target } from '../../shared/model'
import { maxInputMessage, terminalConnectionPolicy, type ServerMessage } from '../../shared/protocol'
import { TerminalHeartbeat } from '../../shared/terminal/heartbeat'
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
  const [attempt, setAttempt] = useState(0)
  const [retry, setRetry] = useState(false)
  const ref = useRef<HTMLDivElement>(null)
  function reconnect() {
    setRetry(false)
    setStatus('Restoring terminal…')
    setAttempt(n => n + 1)
  }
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
    const heartbeat = new TerminalHeartbeat(
      id => {
        if (socket.readyState === WebSocket.OPEN) socket.send(JSON.stringify({ type: 'ping', id }))
      },
      () => lost('The Gateway stopped responding.'),
    )
    const attachTimer = window.setTimeout(
      () => lost('The terminal did not become ready.'),
      terminalConnectionPolicy.clientAttachMs,
    )
    function lost(reason: string) {
      if (stopped) return
      // A fresh attachment rechecks admission. Never replay unconfirmed input.
      stop(reason)
      if (ready && navigator.onLine) reconnect()
      else setRetry(true)
    }
    function stop(reason: string) {
      if (stopped) return
      stopped = true
      heartbeat.stop()
      clearTimeout(attachTimer)
      setStatus(reason)
      socket.close()
    }
    const refHost = ref.current!
    const screen = remoteScreen(refHost, true, stop)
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
      for (let offset = 0; offset < bytes.length; offset += maxInputMessage)
        socket.send(bytes.subarray(offset, offset + maxInputMessage))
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
            clearTimeout(attachTimer)
            heartbeat.start()
            setStatus('Connected')
            screen.term.focus()
          })
          break
        case 'geometry':
        case 'restore':
        case 'clear':
          screen.renderer.restore(message, () => credit(encoder.encode(event.data).length))
          break
        case 'result':
          if (!heartbeat.accept(message.id, message.ok)) stop('Unexpected terminal reply.')
          break
        case 'closed':
          stop(message.message)
          break
        default:
          stop('Unexpected terminal message.')
      }
    }
    socket.onclose = event => {
      if (event.code === 1006) lost('The Gateway connection was lost.')
      else stop('Disconnected. Open the terminal again to reconnect.')
    }
    const wake = () => {
      if (ready && !stopped && !document.hidden) heartbeat.wake()
    }
    const events = new AbortController()
    for (const event of ['online', 'pageshow', 'focus']) window.addEventListener(event, wake, { signal: events.signal })
    document.addEventListener('visibilitychange', wake, { signal: events.signal })
    return () => {
      stopped = true
      events.abort()
      heartbeat.stop()
      clearTimeout(attachTimer)
      clearTimeout(timer)
      socket.close()
      screen.dispose()
      refHost.replaceChildren()
    }
  }, [server.id, server.revision, session.id, target.id, attempt])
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
          {retry && (
            <button className="button" onClick={reconnect}>
              Reconnect
            </button>
          )}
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
