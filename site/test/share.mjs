// npm run share: the pictures that show when someone sends a link, 1200 by 630, each from a scene and its page's name.
import { createCanvas, loadImage, GlobalFonts } from '@napi-rs/canvas'
import { mkdirSync, writeFileSync, readFileSync } from 'node:fs'
import { load } from '../pages.mjs'
const at = (p) => new URL(p, import.meta.url).pathname
if (!GlobalFonts.registerFromPath(at('../src/grotesk.woff2'), 'Grotesk')) throw new Error('font')
mkdirSync(at('../share'), { recursive: true })
const wrap = (g, text, width) => { const out = []; let line = ''; for (const w of text.split(' ')) { const t = line ? line + ' ' + w : w; if (g.measureText(t).width > width && line) { out.push(line); line = w } else line = t } out.push(line); return out }
for (const p of [{ slug: 'home', hero: 'open', h1: 'An encrypted chat, taken apart byte by byte', small: 'Post-quantum chat and calls on a server of your own. Open source.' }, ...load().map((p) => ({ ...p, small: 'From the design and code of an open-source chat app' }))]) {
  const c = createCanvas(1200, 630), g = c.getContext('2d'), im = await loadImage(readFileSync(at(`../stills/${p.hero}.webp`))), h = 1200 * im.height / im.width
  g.drawImage(im, 0, (630 - h) * .55, 1200, h)
  const s = g.createLinearGradient(0, 630, 0, 60); s.addColorStop(0, 'rgba(5,16,21,.92)'); s.addColorStop(.55, 'rgba(5,16,21,.55)'); s.addColorStop(1, 'rgba(5,16,21,0)'); g.fillStyle = s; g.fillRect(0, 0, 1200, 630)
  g.fillStyle = '#fff'; g.textBaseline = 'alphabetic'
  let size = 84, lines; do { size -= 4; g.font = `750 ${size}px Grotesk`; g.letterSpacing = `${-size * .022}px`; lines = wrap(g, p.h1, 1060) } while (lines.length > 2)
  lines.forEach((l, i) => g.fillText(l, 64, 630 - 112 - (lines.length - 1 - i) * size * 1.04))
  g.letterSpacing = '0px'; g.font = '450 30px Grotesk'; g.fillStyle = '#d3dfdc'; g.fillText(p.small, 64, 630 - 56)
  g.save(); g.translate(64, 50); g.scale(1.15, 1.15); g.strokeStyle = '#fff'; g.lineWidth = 5.5; g.lineCap = 'round'; const { Path2D } = await import('@napi-rs/canvas'); g.translate(-15, -10); g.stroke(new Path2D('M32 13c11.6 0 20 8.3 20 18.6C52 42 43.6 50 33 50c-8.7 0-15.5-6.2-15.5-14.2 0-6.9 5.5-12.3 12.5-12.3 5.9 0 10.3 4.2 10.3 9.6 0 4.6-3.5 8.1-7.9 8.1-3.6 0-6.300-2.4-6.300-5.6')); g.restore()
  g.fillStyle = '#fff'; g.font = '700 34px Grotesk'; g.fillText('Nacre', 122, 86)
  writeFileSync(at(`../share/${p.slug}.jpg`), c.toBuffer('image/jpeg', 84))
}
