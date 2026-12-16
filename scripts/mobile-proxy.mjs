// Browsers cannot set the native client's Origin or add Gateway headers to
// WebSocket upgrades. Relay app and sign-in requests to one configured origin.
import { randomUUID } from 'node:crypto'

const preview = new URL('http://127.0.0.1:5180')
const routing = ['authorization', 'x-outpost-server', 'x-outpost-revision', 'x-outpost-version']

export function mobileProxy(address) {
  const server = new URL(address)
  const local = ['localhost', '127.0.0.1', '[::1]'].includes(server.hostname)
  if (
    !(server.protocol === 'https:' || (local && server.protocol === 'http:')) ||
    server.href !== server.origin + '/' ||
    server.origin === preview.origin
  )
    throw Error('Use an HTTPS Outpost server origin or loopback HTTP, without a path or credentials.')

  const upgrades = new Map()
  // Loopback cookies are shared across ports. Keep the upstream web login
  // in memory, separate from the app token and any other localhost sites.
  const signIns = new Map()
  const browserSession = req => req.headers.cookie?.match(/(?:^|; *)outpost_preview=([a-f0-9-]+)(?:;|$)/)?.[1]
  const browserRoute = /^\/api\/(?:auth\/[^/]+|desktop\/authorizations\/[^/]+|gateway\/servers\/[^/]+\/acknowledge)$/

  const allowed = (req, ws = false) =>
    req.headers.host === preview.host &&
    (req.headers.origin === preview.origin || (!ws && !req.headers.origin)) &&
    (ws || req.headers['x-outpost-request'] === '1')

  function relay(req) {
    delete req.headers.cookie
    req.headers.origin = server.origin
  }

  return {
    name: 'outpost-mobile-proxy',
    config: () => ({
      define: { 'import.meta.env.OUTPOST_SERVER': JSON.stringify(server.origin) },
      server: {
        host: preview.hostname,
        port: Number(preview.port),
        strictPort: true,
        cors: false,
        headers: { 'X-Frame-Options': 'SAMEORIGIN' },
        proxy: {
          '^/api/(desktop|auth|gateway/servers|history)/': {
            target: server.origin,
            changeOrigin: true,
            bypass(req) {
              const { pathname } = new URL(req.url, preview)
              const browser = browserRoute.test(pathname)
              const history = /^\/api\/history\/(search|context|message)$/.test(pathname)
              if (!allowed(req) || !(browser || history || pathname.startsWith('/api/desktop/'))) return false
              const session = browser && signIns.get(browserSession(req))
              relay(req)
              if (session) req.headers.cookie = session
            },
            configure(proxy) {
              proxy.on('proxyRes', (response, req) => {
                const cookies = response.headers['set-cookie'] ?? []
                delete response.headers['set-cookie']
                delete response.headers.location
                if (!req.url.startsWith('/api/auth/')) return
                const session = cookies.find(c => c.startsWith('outpost_session='))?.split(';')[0]
                if (!session) return
                const key = session === 'outpost_session=' ? '' : randomUUID()
                if (key) {
                  signIns.set(key, session)
                  setTimeout(() => signIns.delete(key), 600_000).unref()
                }
                response.headers['set-cookie'] = [
                  `outpost_preview=${key}; Path=/api; HttpOnly; SameSite=Strict; Max-Age=${key ? 600 : 0}`,
                ]
              })
            },
          },
          '^/api/(terminal|chat)\\?': {
            target: server.origin,
            changeOrigin: true,
            ws: true,
            bypass(req, res) {
              if (res || !allowed(req, true)) return false
              const url = new URL(req.url, preview)
              const key = url.searchParams.get('_upgrade')
              if (url.pathname === '/api/chat' && !key) return false
              if (key !== null) {
                const headers = upgrades.get(key)
                if (!headers) return false
                upgrades.delete(key)
                Object.assign(req.headers, headers)
                url.searchParams.delete('_upgrade')
                req.url = url.pathname + url.search
              }
              relay(req)
            },
          },
        },
      },
    }),
    configureServer(vite) {
      // Serve the web app's authentication components in the phone. Keep
      // the real route so AuthGate can resume it after account sign-in.
      vite.middlewares.use((req, _, next) => {
        if (req.url.startsWith('/desktop/authorize?')) req.url = '/browser.html'
        next()
      })
      vite.middlewares.use('/__outpost/upgrade', (req, res) => {
        if (req.method !== 'POST' || !allowed(req) || !req.headers.authorization) {
          res.writeHead(403).end()
          return
        }
        // A single-use reference keeps bearer credentials out of URLs.
        const key = randomUUID()
        upgrades.set(
          key,
          Object.fromEntries(routing.filter(name => req.headers[name]).map(name => [name, req.headers[name]])),
        )
        setTimeout(() => upgrades.delete(key), 10000).unref()
        res.writeHead(200, { 'Cache-Control': 'no-store' }).end(key)
      })
    },
  }
}
