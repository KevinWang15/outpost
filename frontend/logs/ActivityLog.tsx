import { useEffect, useEffectEvent, useMemo, useRef, useState } from 'react'
import type { LogView } from '../../shared/logs'
import LogFiltersBar from './LogFiltersBar'
import { filterParams, navigateToFilters, readFilters } from './filters'
import viewerStyles from './viewer.css?inline'

export default function ActivityLog({ view, search }: { view: LogView; search: string }) {
  const filters = useMemo(() => readFilters(search), [search])
  const viewerQuery = useRef<string | null>(null)
  const [ready, setReady] = useState(false)
  const frame = useRef<HTMLIFrameElement>(null)

  const syncViewer = useEffectEvent(() => {
    const criteria = readFilters(window.location.search)
    const query = filterParams(criteria).toString()
    if (viewerQuery.current === query) return
    viewerQuery.current = query
    frame.current?.contentWindow?.postMessage({ logViewer: 'setCriteria', criteria }, window.location.origin)
  })
  useEffect(() => {
    const listen = (event: MessageEvent) => {
      if (event.origin !== window.location.origin || event.source !== frame.current?.contentWindow) return
      if (event.data?.logViewer === 'ready') {
        // A freshly loaded widget starts with an empty filter.
        viewerQuery.current = ''
        syncViewer()
        setReady(true)
      } else if (
        event.data?.logViewer === 'filterChanged' &&
        event.data.source === 'user' &&
        window.location.pathname === '/logs'
      ) {
        // Back/Forward may have changed the URL while the widget was applying a filter.
        if (filterParams(readFilters(window.location.search)).toString() !== viewerQuery.current) return
        viewerQuery.current = filterParams(event.data.criteria).toString()
        navigateToFilters(event.data.criteria)
      }
    }
    window.addEventListener('message', listen)
    return () => window.removeEventListener('message', listen)
  }, [])
  useEffect(() => {
    if (ready) syncViewer()
  }, [ready, search])

  const source = `${view.path}embed.html?${new URLSearchParams({
    channel: view.channel,
    title: 'Event stream',
    allowOrigin: window.location.origin,
  })}`

  return (
    <div className="log-console">
      <LogFiltersBar filters={filters} />
      <iframe
        ref={frame}
        className="log-frame"
        title="Activity log"
        src={source}
        onLoad={event => {
          const doc = event.currentTarget.contentDocument
          if (!doc) return
          const style = doc.createElement('style')
          style.textContent = viewerStyles
          doc.head.append(style)
        }}
      />
    </div>
  )
}
