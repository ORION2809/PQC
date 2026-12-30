// npm run build: one folder, dist/, that any web server can hand out as it is.
import { build } from 'esbuild'
import { cpSync, mkdirSync, rmSync, readFileSync, existsSync } from 'node:fs'
import { gzipSync } from 'node:zlib'
import { writePages, FLAT } from './pages.mjs'
const at = (p) => new URL(p, import.meta.url).pathname
rmSync(at('dist'), { recursive: true, force: true })
mkdirSync(at('dist/stills'), { recursive: true })
const shrink = { name: 'glsl', setup(b) { b.onLoad({ filter: /shaders\.js$/ }, (a) => ({ contents: readFileSync(a.path, 'utf8').replace(/^\s*\/\/.*$/gm, '').replace(/([;{}])\s*\/\/[^\n]*/g, '$1').replace(/\n[ \t]+/g, '\n'), loader: 'js' })) } }
await build({ entryPoints: [at('src/main.js')], bundle: true, minify: true, format: 'iife', target: ['es2022', 'safari16'], outfile: at('dist/main.js'), legalComments: 'eof', plugins: [shrink] })
for (const f of ['style', 'read']) await build({ entryPoints: [at(`src/${f}.css`)], bundle: true, minify: true, external: ['*.woff2'], outfile: at(`dist/${f}.css`) })
for (const f of ['icon.svg', 'icon-96.png', 'icon-512.png', 'grotesk.woff2', 'grotesk-OFL.txt']) cpSync(at('src/' + f), at('dist/' + f))
if (existsSync(at('stills'))) cpSync(at('stills'), at('dist/stills'), { recursive: true })
if (existsSync(at('share'))) cpSync(at('share'), at('dist/share'), { recursive: true })
cpSync(at('tools'), at('dist'), { recursive: true })
if (existsSync(at('films'))) cpSync(at('films'), at('dist/films'), { recursive: true })
const pages = writePages('dist')
const kb = (f) => (gzipSync(readFileSync(at('dist/' + f))).length / 1024).toFixed(1)
console.log('gzipped, in KB:', ['index.html', 'style.css', 'main.js', 'read.css', pages[0].slug + (FLAT ? '.html' : '/index.html')].map((f) => `${f} ${kb(f)}`).join(', '), 'font', (readFileSync(at('dist/grotesk.woff2')).length / 1024).toFixed(1))
