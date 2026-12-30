import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

/** Before iOS 16.4 a pattern that looks at what stands before it stops the whole page. A library could bring one. */
const forOldPhones = {
  name: 'for-old-phones',
  generateBundle(_: unknown, files: Record<string, { type: string; code?: string }>) {
    for (const [name, file] of Object.entries(files)) if (file.type === 'chunk') {
      if (/\(\?<[=!]/.test(file.code!)) throw new Error(`${name} has a pattern that iOS 16.0 can’t read: (?<= or (?<!`)
      // On an older one the app starts and then stops in the middle.
      const newer = /\.(toSorted|toReversed|toSpliced)\(/.exec(file.code!)
      if (newer) throw new Error(`${name} uses ${newer[1]}, which Android’s web view only has since version 110`)
    }
  },
}

export default defineConfig({
  plugins: [react(), forOldPhones],
  base: './',
  clearScreen: false,
  server: {
    port: 5173,
    strictPort: true,
    proxy: { '/engine': { target: 'ws://127.0.0.1:4173', ws: true } },
  },
  build: {
    target: ['es2022', 'safari16', 'chrome111'],
    sourcemap: false,
    // The page's policy allows fonts from files only, so even a small one must not become a data: URL.
    assetsInlineLimit: (file) => (/\.woff2?$/.test(file) ? false : undefined),
  },
  worker: { format: 'es' },
})
