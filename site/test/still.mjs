// Draws one moment of a scene into a picture, without a browser: node test/still.mjs out.png u v width height [tier] [time]
import { writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { createCanvas } from '@napi-rs/canvas'
import { conversation } from '../src/olm3.js'
import { plates } from '../src/plates.js'
import { createWorld } from '../src/world.js'
import { LINES } from '../src/lines.js'
const createGL = createRequire(import.meta.url)('gl')
export function studio(w, h, tier = 'high', turns = 12) {
  const gl = createGL(w, h, { antialias: false, alpha: false, preserveDrawingBuffer: true }, { contextType: 'webgl2' })
  const talk = conversation(LINES.slice(0, turns + 1)), P = plates(talk), world = createWorld(gl, P, tier)
  world.resize(w, h, 1)
  const shoot = (file, o) => {
    world.frame({ time: 3, ...o }); const err = gl.getError(); if (err) console.log('GL error', err)
    const px = new Uint8Array(w * h * 4); gl.readPixels(0, 0, w, h, gl.RGBA, gl.UNSIGNED_BYTE, px)
    const c = createCanvas(w, h), g = c.getContext('2d'), im = g.createImageData(w, h)
    for (let y = 0; y < h; y++) im.data.set(px.subarray((h - 1 - y) * w * 4, (h - y) * w * 4), y * w * 4)
    for (let i = 3; i < im.data.length; i += 4) im.data[i] = 255
    g.putImageData(im, 0, 0); if (!file) return { W: w, H: h, data: im.data }; writeFileSync(file, file.endsWith('.webp') ? c.toBuffer('image/webp', o.quality ?? 82) : c.toBuffer('image/png'))
  }
  return { gl, world, P, talk, shoot }
}
if (import.meta.url === `file://${process.argv[1]}`) {
  const [, , out, u = 0, v = .5, w = 1280, h = 800, tier = 'high', time = 3] = process.argv
  const t = Date.now(), s = studio(+w, +h, tier, +w < +h ? 7 : 12); console.log(s.P.n, 'plates, set up in', Date.now() - t, 'ms')
  for (const x of String(u).split(',')) { const q = Date.now(); s.shoot(out.replace('%', x), { u: +x, v: +v, time: +time }); console.log(x, Date.now() - q, 'ms') }
}
