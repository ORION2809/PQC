// Runs the built page in jsdom, with real WebGL2 behind its canvas, and uses it like a visitor would.
// jsdom has no layout, so each section is given a height here. How things look is for a real browser.
import { readFileSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { fork } from 'node:child_process'
import assert from 'node:assert/strict'
import { webcrypto } from 'node:crypto'
import { JSDOM, VirtualConsole } from 'jsdom'
import { createCanvas, ImageData } from '@napi-rs/canvas'
import { studio } from './still.mjs'
const require = createRequire(import.meta.url), createGL = require('gl'), at = (p) => new URL(p, import.meta.url)
export async function open({ webgl = true, reduced = false, width = 1280, height = 800, phone = false, live = true, ratio = 1 } = {}) {
  const errors = [], vc = new VirtualConsole(); vc.on('jsdomError', (e) => { if (!/Not implemented/.test(e.message)) errors.push(e.message) }); vc.on('error', (e) => errors.push(String(e)))
  const html = readFileSync(at('../dist/index.html'), 'utf8').replace(/<script src[^>]*><\/script>/, '').replace(/<link rel="(stylesheet|preload)"[^>]*>/g, '')
  const dom = new JSDOM(html, { url: 'http://localhost/' + (live ? '' : '?still'), runScripts: 'outside-only', pretendToBeVisual: true, virtualConsole: vc }), w = dom.window, d = w.document
  Object.defineProperty(w, 'innerWidth', { value: width }); Object.defineProperty(w, 'innerHeight', { value: height }); Object.defineProperty(w, 'devicePixelRatio', { value: ratio }); Object.defineProperty(w, 'crypto', { value: webcrypto })
  let y = 0; Object.defineProperty(w, 'scrollY', { get: () => y })
  const order = [...d.querySelectorAll('.scene, .paper')], tall = new Map(order.map((s) => [s, s.matches('.paper') ? 4000 : s.matches('.first') ? 1.7 * height : 2.4 * height])); const top = (s) => order.slice(0, order.indexOf(s)).reduce((n, x) => n + tall.get(x), 0)
  w.HTMLElement.prototype.getBoundingClientRect = function () { if (!tall.has(this)) return { top: 0, bottom: 0, left: 0, right: 0, width: 0, height: 0 }; const t = top(this) - y; return { top: t, bottom: t + tall.get(this), height: tall.get(this), width } }
  Object.defineProperty(d.getElementById('stage'), 'clientWidth', { value: width }); Object.defineProperty(d.getElementById('stage'), 'clientHeight', { value: height })
  w.matchMedia = (q) => ({ matches: /reduced-motion/.test(q) ? reduced : /max-width/.test(q) ? phone : false, addEventListener() {} })
  w.ResizeObserver = class { observe() {} }; w.IntersectionObserver = class { constructor(f) { this.f = f } observe() { w.seen = () => this.f([{ isIntersecting: true }]) } }
  w.TextEncoder = TextEncoder; w.TextDecoder = TextDecoder; w.ImageData = ImageData; w.Uint8Array = Uint8Array
  let gl = null; const flat = new WeakMap()
  // As in a browser, the canvas starts with 300 by 150 pixels, and WebGL draws on as many as the page asks for, no more.
  const big = d.getElementById('c'), dots = { width: 300, height: 150 }; for (const k of ['width', 'height']) Object.defineProperty(big, k, { get: () => dots[k], set: (v) => { dots[k] = v; gl?.getExtension('STACKGL_resize_drawingbuffer').resize(dots.width, dots.height) } })
  w.HTMLCanvasElement.prototype.getContext = function (kind) { if (kind === 'webgl2') return webgl ? (gl ??= createGL(dots.width, dots.height, { antialias: false, alpha: false, preserveDrawingBuffer: true }, { contextType: 'webgl2' })) : null; if (!flat.has(this)) flat.set(this, createCanvas(this.width, this.height).getContext('2d')); return flat.get(this) }
  const t = Date.now(); w.eval(`(function(){${readFileSync(at('../dist/main.js'), 'utf8').replace(/export\{([^}]*)\};?/, (_, x) => 'window.page={' + x.split(',').map((p) => { const [a, b] = p.split(' as '); return `${b ?? a}:${a}` }).join(',') + '};')}})()`)
  const wait = (ms) => new Promise((r) => setTimeout(r, ms)), go = async (id, ms = 300, into = .5) => { const s = d.getElementById(id); y = top(s) + into * (tall.get(s) - height); w.dispatchEvent(new w.Event('scroll')); await wait(ms) }
  const click = async (sel, ms = 150) => { d.querySelector(sel).click(); await wait(ms) }
  const shot = (file) => { const { width: W, height: H } = dots, px = new Uint8Array(W * H * 4); gl.readPixels(0, 0, W, H, gl.RGBA, gl.UNSIGNED_BYTE, px); const c = createCanvas(W, H), g = c.getContext('2d'), im = g.createImageData(W, H); for (let r = 0; r < H; r++) im.data.set(px.subarray((H - 1 - r) * W * 4, (H - r) * W * 4), r * W * 4); g.putImageData(im, 0, 0); if (file) writeFileSync(file, c.toBuffer('image/png')); return { W, H, data: im.data } }
  return { w, d, go, click, wait, errors, shot, startup: Date.now() - t, text: (s) => d.querySelector(s).textContent, gl: () => gl, scroll: (v) => { y = v; w.dispatchEvent(new w.Event('scroll')) } }
}
// The marked chapter follows the reader, and what lies on the light sheet turns dark.
async function marks(p) {
  for (const [id, name, dark] of [['call', 'A call', false], ['facts', 'The facts', true], ['home', 'Your turn', false], ['storm', 'Broken messages', false]]) {
    await p.go(id); assert.equal(p.text('.rail [aria-current]'), name); assert.equal(p.d.querySelectorAll('.rail [aria-current]').length, 1)
    for (const c of ['ink-top', 'ink-side']) assert.equal(p.d.documentElement.classList.contains(c), dark, id + ' ' + c)
  }
}
const parts = {
  async controls() {
  const p = await open({ width: 240, height: 160, phone: true }), { d, text } = p; await p.wait(1500)
  assert.ok(d.documentElement.classList.contains('live'), 'the scenes run'); assert.equal(p.gl().getError(), 0)
  assert.equal(text('[data-hex=alice]'), text('[data-hex=bob]')); assert.match(text('[data-hex=alice]'), /^[0-9a-f]{64}$/); assert.equal(text('[data-v=wire]').length, 5)
  await p.go('mix'); await p.click('#breakX'); assert.match(text('#mixSays'), /stays shut/); assert.notEqual(text('#guess').slice(0, 64), text('[data-hex=root]'))
  await p.click('#breakX'); await p.click('#breakK'); assert.match(text('#mixSays'), /stays shut/); await p.click('#breakX'); assert.match(text('#mixSays'), /opens: “Did you check the certificate\?”/); assert.equal(text('#guess'), text('[data-hex=root]'))
  await p.go('ratchet'); await p.click('#stealChain'); assert.match(text('#turnSays'), /opens message 4 and nothing else/); await p.click('#stealAll'); assert.match(text('#turnSays'), /message 4 and the answer, 5/)
  const s = d.querySelector('#turn'); s.value = 7; s.dispatchEvent(new p.w.Event('input')); assert.match(text('#turnLine'), /Bob: 9f2c/); await p.click('#stealAll'); assert.match(text('#turnSays'), /only message 7/)
  await p.go('storm'); for (let i = 0; i < 20; i++) { await p.click('#flip', 5); assert.match(text('#stormSays'), /Refused/) }
  await p.click('#flood', 6000); for (let i = 0; i < 40 && !/None opened/.test(text('#stormSays')); i++) await p.wait(500); assert.match(text('#stormSays'), /1,000 broken copies .* None opened/); console.log(' ', text('#stormSays'))
  await p.go('server'); const say = d.querySelector('#say'); say.value = '<img src=x onerror=1> “ok”'; say.dispatchEvent(new p.w.Event('input')); const e = JSON.parse(text('#event')); assert.equal(e.content.algorithm, 'm.megolm.v1.aes-sha2'); assert.ok(!text('#event').includes('onerror')); assert.equal(d.querySelectorAll('#event img').length, 0)
  await p.go('group'); await p.click('#leave'); assert.match(text('#groupSays'), /59 devices/); await p.click('#leave'); assert.match(text('#groupSays'), /58 devices/); await p.click('#back'); assert.match(text('#groupSays'), /^60/)
  await p.go('call'); p.w.seen(); await p.wait(300); await p.go('home'); assert.equal(p.gl().getError(), 0); await marks(p); assert.match(text('.hint'), /Point at any plate/); assert.deepEqual(p.errors, [])
  console.log('page: every control does what its words say, with WebGL2; first script run', p.startup, 'ms')
  },
  // The moving scene has to show what its picture shows, at every shape and pixel density. This compares the two, coarsely.
  async framing() {
  for (const [width, height, ratio, phone] of [[480, 190, 1.75, false], [480, 300, 1, false], [195, 400, 2, true]]) {
    const p = await open({ width, height, ratio, phone, reduced: true }); await p.wait(900); const a = p.shot(process.env.SHOW && `${process.env.SHOW}-${width}.png`)
    assert.deepEqual([a.W, a.H], [Math.round(width * ratio), Math.round(height * ratio)], 'the canvas has a pixel for each pixel that is drawn')
    const s = studio(width, height, phone ? 'low' : 'high', phone ? 7 : 12), b = s.shoot(null, { u: 0, v: .7, calm: 1 }), N = 8, block = (m) => { const o = new Float64Array(N * N * 3); for (let y = 0; y < m.H; y++) for (let x = 0; x < m.W; x++) for (let c = 0; c < 3; c++) o[(Math.floor(y * N / m.H) * N + Math.floor(x * N / m.W)) * 3 + c] += m.data[(y * m.W + x) * 4 + c] * N * N / m.W / m.H; return o }
    const x = block(a), y = block(b), off = x.reduce((n, v, i) => n + Math.abs(v - y[i]), 0) / x.length; console.log(`  framing at ${width} by ${height}, ratio ${ratio}: differs from its picture by ${off.toFixed(1)} of 255`); assert.ok(off < 9, 'the moving scene is framed like its picture'); assert.deepEqual(p.errors, []); p.w.close()
  }
  },
  async pictures() {
  const all = await open({ live: false, width: 240, height: 160 }); await all.wait(200); assert.ok(all.d.documentElement.classList.contains('still'), '?still shows the pictures')
  // Even scenes hang in the lower frame, odd ones in the upper, which alone fades. jsdom loads no pictures, so say when one arrives.
  const [low, high] = all.d.querySelectorAll('#stage picture'), arrive = () => { for (const p of [low, high]) p.querySelector('img').dispatchEvent(new all.w.Event('load')) }, seen = () => +high.querySelector('img').style.opacity
  await all.go('ratchet'); for (const [k, f] of [['source', '-tall'], ['source + source', '-wide']]) assert.ok(low.querySelector(k).srcset.includes(`ratchet${f}.webp`)); arrive(); assert.equal(seen(), 0, 'the ratchet is in the lower frame')
  await all.go('mix'); assert.match(high.querySelector('img').src, /mix\.webp/); assert.equal(seen(), 0, 'waits for a picture that is on its way'); arrive(); assert.equal(seen(), 1, 'then shows it'); assert.match(high.querySelector('img').style.transform, /scale\(1\.\d+\)/); all.w.close()
  const calm = await open({ live: false, reduced: true, width: 240, height: 160 }); await calm.go('mix'); for (const i of calm.d.querySelectorAll('#stage img')) { i.dispatchEvent(new calm.w.Event('load')); assert.equal(i.style.transform, '', 'reduced motion: a fade and nothing else') } calm.w.close()
  const q = await open({ webgl: false }); await q.wait(200); assert.ok(q.d.documentElement.classList.contains('still')); await q.go('mix'); await q.click('#breakX'); assert.match(q.text('#mixSays'), /stays shut/); assert.match(q.d.querySelectorAll('#stage img')[1].src, /mix\.webp/); await marks(q); assert.match(q.text('.hint'), /still pictures/); assert.doesNotMatch(q.text('#turnSays') + q.text('#stormSays'), /Gold|plate/); assert.deepEqual(q.errors, []); console.log('page: works without WebGL, with pictures'); q.w.close()
  },
  async reduced() {
  const r = await open({ reduced: true, width: 240, height: 160, phone: true }); await r.wait(500); await r.go('ratchet', 800); await r.click('#stealAll'); assert.deepEqual(r.errors, []); console.log('page: works with reduced motion'); r.w.close()
  },
  async access() {
  const { default: axe } = await import('axe-core'); const a = await open({ webgl: false }); a.w.eval(axe.source); const res = await a.w.eval(`axe.run(document,{rules:{'color-contrast':{enabled:false}}})`); for (const v of res.violations) console.log('  axe:', v.id, v.impact, v.nodes.map((n) => n.target.join(' ')).slice(0, 4).join(' | ')); assert.equal(res.violations.length, 0, 'accessibility'); console.log('page: axe finds nothing (contrast is checked by hand)'); a.w.close()
  },
}
// Each part runs in a process of its own and says when all its checks have passed. Then it's stopped from outside, because
// the WebGL library can hang when a process ends. A part that ends without that word, or takes over a minute, has failed.
if (import.meta.url === `file://${process.argv[1]}`) {
  if (process.send) { await parts[process.argv[2]](); process.send('passed') } else {
    const run = (n) => new Promise((done) => {
      const c = fork(process.argv[1], [n]); let ok = false; const late = setTimeout(() => { console.log(n, 'took too long'); c.kill('SIGKILL') }, +process.env.LIMIT || 180000)
      c.on('message', (m) => { if (m === 'passed') { ok = true; c.kill('SIGKILL') } }); c.on('exit', () => { clearTimeout(late); done(ok) })
    })
    let failed = 0; for (const n of process.argv.slice(2).length ? process.argv.slice(2) : Object.keys(parts)) if (!await run(n)) { failed++; console.log('FAILED', n) }
    process.exit(failed ? 1 : 0)
  }
}
