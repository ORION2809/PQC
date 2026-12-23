import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

export default defineConfig({
  plugins: [react()],
  base: './',
  clearScreen: false,
  server: {
    port: 5173,
    strictPort: true,
    proxy: { '/engine': { target: 'ws://127.0.0.1:4173', ws: true } },
  },
  build: { target: ['es2022', 'safari16', 'chrome111'], sourcemap: false },
  worker: { format: 'es' },
})
