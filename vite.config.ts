import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react-swc'

const loopbackHosts = new Set(['127.0.0.1', 'localhost', '::1', '[::1]'])

function loopbackHost(value: string | undefined, name: string): string {
  const host = (value ?? '').trim()
  if (!host) return '127.0.0.1'
  if (loopbackHosts.has(host.toLowerCase())) return host
  throw new Error(`${name} must be a loopback address (got ${host})`)
}

export default defineConfig({
  plugins: [
    react(),
    {
      name: 'outpost-loopback',
      configResolved(config) {
        if (config.command !== 'serve') return
        loopbackHost(String(config.server.host), 'VITE_HOST')
        loopbackHost(String(config.preview.host), 'VITE_HOST')
      },
    },
  ],
  build: { outDir: 'dist/client' },
  server: {
    host: loopbackHost(process.env.VITE_HOST, 'VITE_HOST'),
    proxy: {
      '/api': { target: process.env.API_PROXY_TARGET ?? 'http://127.0.0.1:3000', ws: true },
      '/health': process.env.API_PROXY_TARGET ?? 'http://127.0.0.1:3000',
    },
  },
  preview: { host: loopbackHost(process.env.VITE_HOST, 'VITE_HOST') },
})
