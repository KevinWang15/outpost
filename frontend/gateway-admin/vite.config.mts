import { defineConfig } from 'vite'

// Keep the review application outside the public client and its service worker.
export default defineConfig({
  publicDir: false,
  build: {
    outDir: 'dist/audit',
    lib: {
      entry: 'frontend/gateway-admin/review.ts',
      formats: ['es'],
      fileName: () => 'review.js',
      cssFileName: 'review',
    },
  },
})
