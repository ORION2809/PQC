// npm run build: one folder, dist/, that any web server can hand out as it is.
import { build } from 'esbuild'
import { cpSync, mkdirSync, readFileSync, writeFileSync, existsSync } from 'node:fs'
import { gzipSync } from 'node:zlib'
const at = (p) => new URL(p, import.meta.url).pathname
mkdirSync(at('dist/stills'), { recursive: true })
const shrink = { name: 'glsl', setup(b) { b.onLoad({ filter: /shaders\.js$/ }, (a) => ({ contents: readFileSync(a.path, 'utf8').replace(/^\s*\/\/.*$/gm, '').replace(/([;{}])\s*\/\/[^\n]*/g, '$1').replace(/\n[ \t]+/g, '\n'), loader: 'js' })) } }
await build({ entryPoints: [at('src/main.js')], bundle: true, minify: true, format: 'iife', target: ['es2022', 'safari16'], outfile: at('dist/main.js'), legalComments: 'eof', plugins: [shrink] })
await build({ entryPoints: [at('src/style.css')], bundle: true, minify: true, external: ['*.woff2'], outfile: at('dist/style.css') })
for (const f of ['index.html', 'icon.svg', 'grotesk.woff2', 'grotesk-OFL.txt']) cpSync(at('src/' + f), at('dist/' + f))
if (existsSync(at('stills'))) cpSync(at('stills'), at('dist/stills'), { recursive: true })
const kb = (f) => (gzipSync(readFileSync(at('dist/' + f))).length / 1024).toFixed(1)
console.log('gzipped, in KB:', ['index.html', 'style.css', 'main.js'].map((f) => `${f} ${kb(f)}`).join(', '), 'font', (readFileSync(at('dist/grotesk.woff2')).length / 1024).toFixed(1))
