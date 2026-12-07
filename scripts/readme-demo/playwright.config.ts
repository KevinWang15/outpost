import { defineConfig } from '@playwright/test'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('../../', import.meta.url))
const api = 'http://127.0.0.1:4197'
const web = 'http://127.0.0.1:4198'

export default defineConfig({
  testDir: '.',
  testMatch: 'scenes.spec.ts',
  outputDir: root + 'test-results/readme-demo/' + process.env.OUTPOST_DEMO_SCENE,
  workers: 1,
  timeout: 90_000,
  expect: { timeout: 15_000 },
  use: {
    baseURL: web,
    actionTimeout: 8000,
    channel: process.env.OUTPOST_DEMO_BROWSER || undefined,
    viewport: { width: 1120, height: 740 },
    // The promo video records at twice the GIFs' resolution.
    deviceScaleFactor: process.env.OUTPOST_DEMO_VIDEO ? 2 : 1,
    colorScheme: 'light',
    locale: 'en-US',
    timezoneId: 'UTC',
    // The DevTools screencast paints at the screen's scale, which only this flag raises.
    launchOptions: {
      args: ['--disable-webgl', ...(process.env.OUTPOST_DEMO_VIDEO ? ['--force-device-scale-factor=2'] : [])],
    },
  },
  webServer: [
    {
      command: 'node --import tsx tests/browser/server.ts',
      cwd: root,
      url: api + '/health',
      env: { PORT: '4197', PYTHONDONTWRITEBYTECODE: '1', ...(process.platform === 'darwin' ? { TMPDIR: '/tmp' } : {}) },
      gracefulShutdown: { signal: 'SIGTERM', timeout: 10_000 },
      reuseExistingServer: false,
    },
    {
      command: 'node node_modules/vite/bin/vite.js --host 127.0.0.1 --port 4198 --strictPort',
      cwd: root,
      url: web,
      env: { API_PROXY_TARGET: api },
      reuseExistingServer: false,
    },
  ],
})
