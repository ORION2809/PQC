import * as O from './olm3.js'
import { plates } from './plates.js'
import { createWorld } from './world.js'
import { LINES } from './lines.js'
import { clamp, mix, smooth } from './gl.js'
import { gcm } from '@noble/ciphers/aes.js'

const $ = (s, at = document) => at.querySelector(s), $$ = (s, at = document) => [...at.querySelectorAll(s)]
const root = document.documentElement, stage = $('#stage'), canvas = $('#c')
const number = (x) => x.toLocaleString('en-US')
const hex = (b, n = 32) => [...b.subarray(0, n)].map((x) => x.toString(16).padStart(2, '0')).join('')
const quiet = matchMedia('(prefers-reduced-motion: reduce)'), narrow = matchMedia('(max-width: 760px), (max-aspect-ratio: 1/1)')
const scenes = $$('.scene'), index = Object.fromEntries(scenes.map((s, i) => [s.id, i]))
/** How tall the window is. A search engine's is as tall as the page, so there the page counts as an ordinary screen (style.css has the same line). */
const high = () => innerHeight >= 3000 ? 900 : innerHeight
const words = (el, s) => { if (el.textContent !== s) el.textContent = s }

// ---- 1. The conversation. A phone gets a shorter one, so it has fewer plates to draw. Each is still one byte.
const small = narrow.matches || (navigator.hardwareConcurrency ?? 8) < 5
const talk = O.conversation(LINES.slice(0, (small ? 7 : 12) + 1)), P = plates(talk), N = P.turns
const values = { messages: talk.chains.length, plates: number(P.n), ms: Math.max(1, Math.round(talk.ms)), first: number(talk.first.length), wire: number(talk.chains[1].wire.length) }
$$('[data-v]').forEach((el) => words(el, String(values[el.dataset.v])))
const theirs = O.respond(talk.IB, talk.EB, talk.KB, O.parseFirst(talk.first))
const keys = { alice: talk.setup.root, bob: theirs.root, root: O.join(talk.setup.root, talk.setup.chain) }
$$('[data-hex]').forEach((el) => words(el, hex(keys[el.dataset.hex], 32)))

// ---- 2. The world. Without WebGL2, or with ?still in the address, each scene is a picture.
const STILL = new URLSearchParams(location.search).has('still')
let world = null, level = 0
const still = () => {
  root.classList.add('still'); root.classList.remove('live'); world = null
  words($('.hint'), 'You’re looking at still pictures of the 3D scenes. Everything you can press runs the real encryption.')
  words($('#turnSays'), 'Steal something and see how far it gets you.'); words($('#stormSays'), 'Break something and see whether it opens.')
}
try {
  if (STILL) throw new Error('asked for')
  const gl = canvas.getContext('webgl2', { antialias: false, alpha: false, powerPreference: 'high-performance', failIfMajorPerformanceCaveat: true }) // no 3D where the processor would have to draw it
  if (!gl) throw new Error('no WebGL2')
  world = createWorld(gl, P, small ? 'low' : 'high')
  canvas.addEventListener('webglcontextlost', (e) => { e.preventDefault(); still(); picture() })
} catch (e) { console.info('Showing still pictures:', e.message); still() }

// The pictures take turns in two frames, one above the other: even scenes below, odd ones on top. So only the upper one ever
// has to fade. Each picture grows a little as you scroll, like a camera moving in. With reduced motion there is only the fade.
const frames = []
function hang(k) {
  const f = frames[k % 2]; if (f.k === k) return; f.k = k; f.ready = false
  const to = `stills/${scenes[k].dataset.still}`, [tall, wide] = $$('source', f.el)
  tall.srcset = `${to}-tall.webp`; wide.srcset = `${to}-wide.webp`; f.img.srcset = `${to}.webp 1600w, ${to}-large.webp 2880w`; f.img.src = `${to}.webp`
}
function picture() { // for .still
  if (!frames.length) {
    const el = $('#stage picture'); el.after(el.cloneNode(true))
    $$('#stage picture').forEach((el, n) => { const f = { el, img: $('img', el), k: n ? -1 : 0, ready: !n }; f.img.addEventListener('load', () => { f.ready = true; picture() }); frames.push(f) })
  }
  const w = where(), a = quiet.matches ? w.i : Math.floor(w.u), f = quiet.matches ? 0 : w.u - a, next = a + 1 < scenes.length ? a + 1 : a - 1
  hang(a); hang(next)
  const here = frames[a % 2], there = frames[next % 2]
  const mix = !here.ready ? 1 : !there.ready ? 0 : f // Never fade to a picture that hasn't arrived.
  frames[1].img.style.opacity = a % 2 ? 1 - mix : mix
  const size = (x) => quiet.matches ? '' : `scale(${x.toFixed(4)})`
  here.img.style.transform = size(1.04 + .08 * w.v + .2 * f); there.img.style.transform = size(next > a ? 1 + .04 * f : 1.12)
}

// ---- 3. Where the reader is. A scene settles while its words stand still, and changes while they move on.
let tops = []
function measure() {
  const vh = high()
  scenes.forEach((s) => {
    s.classList.remove('flow'); if (s.matches('.first, .last')) return
    if (narrow.matches || $('.panel', s).scrollHeight > vh - 110) s.classList.add('flow')
    const t = $('.tool', s); if (t) s.style.setProperty('--tool', t.offsetHeight + 'px')
  })
  tops = scenes.map((s) => { const r = s.getBoundingClientRect(); return { top: r.top + scrollY, height: r.height } })
}
function where() {
  const vh = high(), y = scrollY; let i = 0
  while (i < tops.length - 1 && y + vh > tops[i + 1].top) i++
  const t = tops[i], came = i ? clamp((y + vh - t.top) / vh) : 1, v = clamp((y - t.top + (i ? 0 : 0)) / Math.max(1, t.height - vh))
  return came < 1 ? { u: i - 1 + smooth(came), v: 1, i: came > .5 ? i : i - 1 } : { u: i, v, i }
}
const paper = $('#facts')

// ---- 4. Colors that change when something happens: gold is what an attacker has, dark is what's gone.
const inks = new Map()
function paint(name, f, time = 700) {
  if (!world) return
  const l = world.need(index[name]); let k = inks.get(name)
  if (!k) { k = { l, base: l.mood.slice(), from: l.mood.slice(), to: l.mood.slice() }; inks.set(name, k) }
  k.from.set(k.l.mood); k.to.set(k.base); f?.((ids, o) => { for (let i = ids.start; i < ids.end; i++) one(k, i, o) }, (i, o) => one(k, i, o)); k.at = performance.now(); k.time = quiet.matches ? 1 : time; wake()
}
const one = (k, i, o) => { ['glow', 'gold', 'dark'].forEach((n, c) => { if (o[n] != null) k.to[i * 4 + c] = o[n] * 255 }) }
function runInks(now) { let busy = false; for (const k of inks.values()) { if (k.at == null) continue; const x = clamp((now - k.at) / k.time), e = smooth(x); for (let i = 0; i < k.to.length; i++) k.l.mood[i] = k.from[i] + (k.to[i] - k.from[i]) * e; world.sendMood(k.l); if (x >= 1) k.at = null; busy = true } return busy }

// ---- 5. Labels on the large things
const group = (l, ids) => { let x = 0, y = -1e9, z = 0, n = 0, side = 1e9; for (const p of ids) for (let i = p.start; i < p.end; i++) { x += l.pos[i * 4]; z += l.pos[i * 4 + 2]; y = Math.max(y, l.pos[i * 4 + 1]); n++ } return [x / n, y + .1, z / n] }
const TAGS = {
  scale: [['EB', 'X25519', '32 bytes'], ['KB', 'ML-KEM-1024', '1,568 bytes']],
  publish: [['KB', 'Bob’s ML-KEM key', '1,568 bytes'], ['IB', 'Bob’s X25519 keys', '32 bytes each']],
  agree: [['KB', 'Bob’s ML-KEM key', '1,568 bytes'], ['ct', 'ciphertext', '1,568 bytes'], ['dh2', 'DH1, DH2, DH3', '']],
  send: [['T0', 'the first message', ''], ['KB', 'Bob’s key', ''], ['R0', 'the same key', '64 bytes']],
}
const tags = []
if (world) for (const s in TAGS) for (const [id, name, sub] of TAGS[s]) { const el = document.createElement('span'), b = document.createElement('b'); b.textContent = name; el.append(b, sub); $('#tags').append(el); tags.push({ s: index[s], id, el, name: s }) }
function placeTags(u) {
  for (const t of tags) {
    const off = Math.abs(u - t.s); if (off > .1) { if (t.on !== 0) { t.el.style.opacity = 0; t.on = 0 } continue }
    t.at ??= group(world.layers[t.s], [P.by[t.id]]); const p = world.project(t.at), ok = p.front && p.x > .02 && p.x < .97 && p.y > .1
    t.el.style.transform = `translate(${Math.min(p.x * innerWidth, innerWidth - t.el.offsetWidth - 8)}px, ${p.y * stage.clientHeight}px) translateY(-100%)`; const o = ok ? 1 : 0; if (t.on !== o) { t.el.style.opacity = o; t.on = o }
  }
}

// ---- 6. The frame
let pointer = null, touch = 0, wanted = 0, pick = -1, nudge = [0, 0], aim = [0, 0], running = false, slow = [], lastU = -1, time = 0, before = 0, calmU = -1
function resize() { measure(); if (world) { const cap = [small ? 2 : 1.75, 1.35, 1, .75][level] ?? .75; world.resize(stage.clientWidth, stage.clientHeight, Math.min(devicePixelRatio || 1, cap)); [canvas.width, canvas.height] = world.size } calmU = -1; place(); wake() }
function tick(now) {
  running = false
  if (!world || document.hidden) return
  const w = where(), covered = paper.getBoundingClientRect(), hide = covered.top <= 0 && covered.bottom >= innerHeight
  const dt = Math.min(50, now - before); before = now
  if (!hide) {
    const inked = runInks(now)
    if (quiet.matches) { // No travel: the picture changes once, when the next scene is reached.
      if (w.i !== calmU || inked || pick !== tick.pick) { const go = () => { world.frame({ time: 3, u: w.i, v: .7, calm: 1, pick }); placeTags(w.i) }; if (w.i !== calmU && calmU >= 0) { root.classList.add('dip'); setTimeout(() => { go(); root.classList.remove('dip') }, 230) } else go(); calmU = w.i; tick.pick = pick }
      if (inked) wake()
    } else {
      time += dt / 1000; touch += (wanted - touch) * .08; aim.forEach((a, i) => { nudge[i] += (a - nudge[i]) * .05 })
      world.frame({ time, u: w.u, v: w.v, pointer, touch, pick, nudge }); placeTags(w.u); govern(dt); wake()
    }
    world.need(Math.min(scenes.length - 1, w.i + 1))
  } else if (!quiet.matches) setTimeout(wake, 200)
  if (!root.classList.contains('live')) requestAnimationFrame(() => root.classList.add('live'))
}
function wake() { if (!running && world) { running = true; requestAnimationFrame(tick) } }
// Slow for a while? Then draw fewer pixels, before anyone notices anything else.
function govern(dt) { if (dt > 49) return; slow.push(dt); if (slow.length < 50) return; const mid = slow.sort((a, b) => a - b)[25]; slow = []; if (mid > 24 && level < 3) { level++; if (level > 1) { world.quality.lens = false; world.quality.mirror = .3 } resize() } }

// ---- 7. A finger or a mouse on the plates
const byteBox = $('#byte')
const at = (e) => [e.clientX / stage.clientWidth * 2 - 1, 1 - e.clientY / stage.clientHeight * 2]
const onWords = (e) => e.target.closest?.('.panel a, .tool, .paper, header, nav, footer')
let looking = 0
function look(e) {
  if (!world) return; const w = where(); if (onWords(e) || Math.abs(w.u - w.i) > .02) { pick = -1; byteBox.style.opacity = 0; return }
  pick = world.under(at(e)); if (pick < 0) { byteBox.style.opacity = 0; wake(); return }
  const p = P.which(pick), k = pick - p.start; byteBox.replaceChildren(Object.assign(document.createElement('b'), { textContent: '0x' + P.data[pick * 4].toString(16).padStart(2, '0') }), `byte ${number(k + 1)} of ${number(p.end - p.start)}`, document.createElement('br'), p.name)
  const x = e.clientX, y = e.clientY, wide = byteBox.offsetWidth, tall = byteBox.offsetHeight; byteBox.style.transform = `translate(${x + 18 + wide > innerWidth ? Math.max(8, x - wide - 14) : x + 18}px, ${Math.max(70, y - tall - 14)}px)`; byteBox.style.opacity = 1; wake()
}
addEventListener('pointermove', (e) => { pointer = at(e); aim = [pointer[0], pointer[1] * .6]; wanted = onWords(e) ? 0 : 1; if (e.pointerType === 'mouse' && e.timeStamp - looking > 60) { looking = e.timeStamp; look(e) } }, { passive: true })
addEventListener('pointerdown', (e) => { pointer = at(e); wanted = onWords(e) ? 0 : 1; touch = Math.max(touch, wanted * .5) }, { passive: true })
addEventListener('click', (e) => { if (e.isTrusted && !onWords(e)) { look(e); if (pick >= 0 && where().i === index.storm) hit(pick) } })
addEventListener('pointerup', (e) => { if (e.pointerType !== 'mouse') wanted = 0 }, { passive: true })
document.addEventListener('pointerleave', () => { wanted = 0; pick = -1; byteBox.style.opacity = 0 })
addEventListener('scroll', () => { if (pick >= 0) { pick = -1; byteBox.style.opacity = 0 } if (!world) picture(); place(); wake() }, { passive: true })

// ---- 8. Break one half
const broken = { X: false, K: false }
function attack() {
  const s = talk.setup, zero = new Uint8Array(32), any = broken.X || broken.K
  $('[data-part=dh]').classList.toggle('hit', broken.X); $('[data-part=ss]').classList.toggle('hit', broken.K)
  // Whoever broke X25519 knows DH1 to DH3. Whoever broke ML-KEM knows ss. The rest they can only fill with zeros.
  const got = O.mix(broken.X ? s.dh1 : zero, broken.X ? s.dh2 : zero, broken.X ? s.dh3 : zero, broken.K ? s.ss : zero, s.T), key = O.join(got.root, got.chain), won = O.same(key, keys.root)
  let read = false; try { read = O.text(O.open(got.chain, O.parse(O.parseFirst(talk.first).inner))) } catch {}
  const box = $('#guess'); words(box, any ? hex(key) : 'nothing yet'); box.className = any ? (won ? 'good' : 'bad') : ''
  words($('#mixSays'), !any ? 'Break one of the two and see what they get.' : won ? `Both broken: the key is right, and the first message opens: “${read}” That’s the deal. They need both.`
    : broken.X ? 'They know DH1, DH2 and DH3, and still get a different key, because ss is missing. The message stays shut.' : 'They know ss, and still get a different key, because the three X25519 secrets are missing. The message stays shut.')
  if (!world) return
  const l = world.need(index.mix), g = P.by.guess; world.setBytes(g.start, key); for (let i = g.start; i < g.end; i++) l.pos[i * 4 + 3] = any ? .13 : .0001; world.sendPos(l)
  paint('mix', (all) => { if (broken.X) ['dh1', 'dh2', 'dh3'].forEach((x) => all(P.by[x], { gold: 1 })); if (broken.K) all(P.by.ss, { gold: 1 }); if (any) all(g, { glow: won ? 1 : .8 }); if (won) ['R0', 'C0'].forEach((x) => all(P.by[x], { gold: .7 })) })
  ping(won ? 0 : any ? 2 : 4)
}
for (const [id, k] of [['#breakX', 'X'], ['#breakK', 'K']]) $(id).addEventListener('click', (e) => { broken[k] = !broken[k]; e.currentTarget.setAttribute('aria-checked', broken[k]); attack() })

// ---- 9. The ratchet
const slider = $('#turn'); slider.max = N; slider.value = Math.round(N / 2); let loot = null
const wireOf = (i) => O.parse(i ? talk.chains[i].wire : O.parseFirst(talk.first).inner)
// What a thief can open who took something at turn i and then only listens. Tried with the real messages.
function thief(i, whole) {
  const open = [], c = talk.chains, read = (chain, j) => { try { O.open(chain, wireOf(j)); open.push(j); return true } catch { return false } }
  read(c[i].chain, i); if (!whole) { for (let j = 0; j <= N; j++) if (j !== i) read(c[i].chain, j); return open }
  let state = { root: c[i].root, T: c[i].T, K: c[i].K }
  for (let j = i + 1; j <= N; j++) { const m = wireOf(j); let next; try { next = O.turnReceive(state.root, state.T, state.K, m) } catch { break } if (!read(next.chain, j)) break; state = { root: next.root, T: state.T, K: state.K } }
  return open
}
function chamber() {
  const i = +slider.value, c = talk.chains[i]; words($('#turnNo'), String(i)); words($('#turnLine'), `${i % 2 ? 'Bob' : 'Alice'}: ${c.line}`); words($('#turnRoot'), hex(c.root)); slider.setAttribute('aria-valuetext', `Chamber ${i} of ${N}. ${i % 2 ? 'Bob' : 'Alice'}: ${c.line}`)
  paint('ratchet', (all) => { for (let j = 0; j <= N; j++) { const gold = loot?.open.includes(j); for (const x of ['K', 'ct', 'T', 'm', 'mac']) if (P.by[x + j]) all(P.by[x + j], { gold: gold ? .85 : 0, glow: !loot && j === i ? .5 : 0 }) } }, 350)
}
function steal(whole) {
  const i = +slider.value, open = thief(i, whole); loot = { open }; chamber()
  words($('#turnSays'), !whole ? `You have chain key ${i}. It opens message ${i} and nothing else: none of the other ${N} messages, before or after.`
    : open.length > 1 ? `With all the keys of that moment you read message ${i} and the answer, ${i + 1}. Then a fresh pair of keys comes in that you never had, and you’re out again. Everything before stays shut too.` : `This is the last message, so you get only message ${i}.`)
  ping(open.length > 1 ? 1 : 3)
}
slider.addEventListener('input', () => { loot = null; words($('#turnSays'), 'Steal something and see how far it gets you.' + (world ? ' Gold chambers are the ones that open.' : '')); chamber(); ping(+slider.value % 5) })
$('#stealChain').addEventListener('click', () => steal(false)); $('#stealAll').addEventListener('click', () => steal(true))

// ---- 10. Broken copies
const parts = ['T1', 'ct1', 'K1', 'm1', 'mac1'], sound0 = talk.chains[1].wire, spots = parts.map((id) => { const b = P.by[id].bytes, n = b.length; for (let o = 0; o + n <= sound0.length; o++) if (sound0[o] === b[0] && sound0[o + 9] === b[9] && O.same(sound0.subarray(o, o + n), b)) return { id, o, n } }), toWire = (i) => { const p = P.which(i), s = spots.find((x) => x?.id === p.id); return s ? s.o + i - p.start : -1 }, toPlate = (o) => { const s = spots.find((x) => x && o >= x.o && o < x.o + x.n); return s ? P.by[s.id].start + o - s.o : -1 }
function tryBroken(offset, bit) { const w = sound0.slice(); w[offset] ^= 1 << bit; const c = talk.chains[0]; try { const m = O.parse(w); O.open(O.turnReceive(c.root, c.T, c.K, m).chain, m); return true } catch { return false } }
let sparks = new Map()
const spark = () => paint('storm', (all, dot) => { for (const [i, g] of sparks) dot(i, { gold: g }) }, 120)
function hit(i) { const o = toWire(i); if (o < 0) return; const bit = Math.floor(Math.random() * 8), p = P.which(i), fine = tryBroken(o, bit); sparks = new Map([[i, 1]]); spark(); words($('#stormSays'), fine ? 'It opened. That should never happen.' : `Bit ${bit} of byte ${number(o + 1)} changed, in the ${p.name.replace(/ \d+/, '')}. Refused: the check at the end doesn’t match, and nothing is shown.`); ping(3) }
$('#flip').addEventListener('click', () => { const s = spots[Math.random() < .5 ? 1 : 2]; hit(P.by[s.id].start + Math.floor(Math.random() * s.n)) })
let flooding = false
$('#flood').addEventListener('click', () => {
  if (flooding) return; flooding = true; let n = 0, opened = 0; sparks = new Map(); const t = performance.now(), says = $('#stormSays'); says.setAttribute('aria-live', 'off')
  const some = () => { const until = performance.now() + 9; while (n < 1000 && performance.now() < until) { const o = Math.floor(Math.random() * sound0.length); if (tryBroken(o, Math.floor(Math.random() * 8))) opened++; const p = toPlate(o); if (p >= 0) sparks.set(p, 1); n++ }
    spark(); if (n < 1000) { words(says, `${number(n)} sent, ${opened} opened.`); requestAnimationFrame(some) } else { flooding = false; says.setAttribute('aria-live', 'polite'); words(says, `1,000 broken copies in ${((performance.now() - t) / 1000).toFixed(1)} seconds. ${opened === 0 ? 'None opened.' : opened + ' opened. That should never happen.'}`); ping(1); setTimeout(() => { sparks = new Map(); paint('storm', null, 1800) }, 2600) } }
  some()
})

// ---- 11. What the server has
const mine = O.group(), b64 = (b) => btoa(String.fromCharCode(...b)).replace(/=+$/, ''), room = '!' + b64(O.random(12)).replace(/[+/]/g, 'x') + ':chat.example.com', event = $('#event')
function store() {
  const say = $('#say').value, sealed = mine.encrypt(O.utf8(JSON.stringify({ type: 'm.room.message', content: { msgtype: 'm.text', body: say }, room_id: room })))
  const mark = Object.assign(document.createElement('mark'), { textContent: b64(sealed) })
  event.replaceChildren('{\n  "type": "m.room.encrypted",\n  "content": {\n    "algorithm": "m.megolm.v1.aes-sha2",\n    "ciphertext": "', mark, `",\n    "session_id": "${b64(mine.id)}"\n  },\n  "sender": "@alice:chat.example.com",\n  "room_id": "${room}",\n  "origin_server_ts": ${Date.now()}\n}`)
}
$('#say').addEventListener('input', store); store()

// ---- 12. The group
let gone = []
function members() {
  const l = world?.need(index.group), n = 60 - gone.length; $('#back').hidden = !gone.length
  words($('#groupSays'), gone.length ? `A new key went to ${n} devices, before the next message. The ${gone.length === 1 ? 'one that left keeps' : gone.length + ' that left keep'} what they already had, and can’t open anything new.` : '60 devices have the key.')
  if (l) paint('group', (all, dot) => gone.forEach((k) => l.members[k].forEach((i) => dot(i, { dark: .92, glow: 0 }))), 900)
  ping(gone.length ? 2 : 0)
}
$('#leave').addEventListener('click', () => { const left = [...Array(60).keys()].filter((k) => !gone.includes(k) && k > 2); if (left.length > 40) gone.push(left[Math.floor(Math.random() * Math.min(left.length, 26))]); members() })
$('#back').addEventListener('click', () => { gone = []; members(); $('#leave').focus() })

// ---- 13. The call: a small drawing, encrypted for every frame
const [cA, cS, cB] = ['#seatA', '#seatS', '#seatB'].map((s) => $(s).getContext('2d', { willReadFrequently: true })), callKey = O.random(32); let frameNo = 0
function camera(t) {
  const g = cA; g.fillStyle = '#e9b894'; g.fillRect(0, 0, 96, 72); g.fillStyle = '#c98d74'; g.fillRect(0, 50, 96, 22); g.fillStyle = '#fff1dc'; g.beginPath(); g.arc(76, 16, 9, 0, 7); g.fill()
  const x = 44 + Math.sin(t * .9) * 4, y = 34 + Math.sin(t * 1.7) * 1.2, e = (a, b, c, d, f) => { g.fillStyle = f; g.beginPath(); g.ellipse(a, b, c, d, 0, 0, 7); g.fill() }
  e(x, y + 38, 25, 19, '#0d5a5c'); e(x, y - 5, 17, 18, '#2b2230'); e(x, y, 13, 16, '#8d5a44'); const shut = (t % 3.4) < .14 ? .4 : 1.7; e(x - 5, y - 2, 1.5, shut, '#1c1216'); e(x + 5, y - 2, 1.5, shut, '#1c1216'); e(x, y + 7, 4.2, 1 + 1.6 * Math.abs(Math.sin(t * 6) * Math.sin(t * 1.3)), '#4a1f22'); g.fillStyle = '#2b2230'; g.fillRect(x - 14, y - 17, 28, 6)
}
function sendFrame(t) {
  camera(t); const im = cA.getImageData(0, 0, 96, 72), rgb = new Uint8Array(96 * 72 * 3); for (let i = 0; i < 96 * 72; i++) rgb.set(im.data.subarray(i * 4, i * 4 + 3), i * 3)
  const iv = new Uint8Array(12); new DataView(iv.buffer).setUint32(8, frameNo++); const locked = gcm(callKey, iv).encrypt(rgb), show = (g, b) => { const o = g.createImageData(96, 72); for (let i = 0; i < 96 * 72; i++) { o.data[i * 4] = b[i * 3]; o.data[i * 4 + 1] = b[i * 3 + 1]; o.data[i * 4 + 2] = b[i * 3 + 2]; o.data[i * 4 + 3] = 255 } g.putImageData(o, 0, 0) }
  show(cS, locked); show(cB, gcm(callKey, iv).decrypt(locked))
}
let onCall = false; const talkOn = () => { if (!onCall || document.hidden) return; sendFrame(performance.now() / 1000); if (!quiet.matches && scrollY > 0) setTimeout(talkOn, 90) }
new IntersectionObserver(([e]) => { const now = e.isIntersecting; if (now && !onCall) { onCall = true; talkOn() } onCall = now }).observe($('#seats'))
document.addEventListener('visibilitychange', () => { if (!document.hidden) { before = performance.now(); wake(); talkOn() } })

// ---- 14. Chapters
const rail = $('.rail ol'), chapters = $$('[data-name]').map((s) => { const li = document.createElement('li'), a = document.createElement('a'), t = document.createElement('span'); a.href = '#' + s.id; t.textContent = s.dataset.name; a.append(t); li.append(a); rail.append(li); return { a, i: index[s.id] ?? index.call + .5 } })
// Which chapter is on the screen, and what lies on the light sheet and so has to be dark.
let spot = -1
function place() {
  const r = paper.getBoundingClientRect(), on = (y) => r.top < y && r.bottom > y, half = on(high() * .5), i = where().i, now = half ? index.call + .5 : i
  root.classList.toggle('ink-top', on(36)); root.classList.toggle('ink-side', half); if (now !== spot) { spot = now; lastU = i; arrive(now) }
}
function arrive(on) { let now = chapters[0]; for (const c of chapters) if (c.i <= on) now = c; chapters.forEach((c) => c === now ? c.a.setAttribute('aria-current', 'true') : c.a.removeAttribute('aria-current')); chord(Math.floor(on)) }

// ---- 15. Sound, made here and off until someone asks for it
let audio = null
const CHORDS = [[110, 165, 247], [98, 147, 233], [110, 165, 277], [110, 185, 277], [123, 185, 247], [73, 110, 175], [82, 123, 196], [87, 104, 147], [65, 98, 98], [73, 110, 220], [98, 147, 247], [110, 165, 277]]
function startSound() {
  const x = new AudioContext(), out = x.createGain(); out.gain.value = 0; out.connect(x.destination)
  const noise = x.createBuffer(1, x.sampleRate * 4, x.sampleRate), d = noise.getChannelData(0); let b = 0; for (let i = 0; i < d.length; i++) { b = b * .985 + (Math.random() * 2 - 1) * .06; d[i] = b }
  const sea = x.createBufferSource(), low = x.createBiquadFilter(), seaUp = x.createGain(), swell = x.createOscillator(), swellUp = x.createGain(); sea.buffer = noise; sea.loop = true; low.type = 'lowpass'; low.frequency.value = 700; seaUp.gain.value = .5; swell.frequency.value = .09; swellUp.gain.value = .28; swell.connect(swellUp).connect(seaUp.gain); sea.connect(low).connect(seaUp).connect(out); sea.start(); swell.start()
  const voices = [0, 1, 2].map((k) => { const g = x.createGain(), f = x.createBiquadFilter(); f.type = 'lowpass'; f.frequency.value = 620; g.gain.value = .05; const o = [0, .7].map((c) => { const q = x.createOscillator(); q.type = 'triangle'; q.frequency.value = CHORDS[0][k] + c; q.connect(f); q.start(); return q }); f.connect(g).connect(out); return o })
  audio = { x, out, voices }
}
function chord(i) { if (audio) CHORDS[clamp(i, 0, 11)].forEach((f, k) => audio.voices[k].forEach((o, c) => o.frequency.setTargetAtTime(f + c * .7, audio.x.currentTime, 1.1))) }
function ping(k) { if (!audio || audio.out.gain.value < .05) return; const { x, out } = audio, o = x.createOscillator(), g = x.createGain(); o.frequency.value = [523, 587, 659, 784, 880][k % 5]; g.gain.setValueAtTime(.0001, x.currentTime); g.gain.exponentialRampToValueAtTime(.16, x.currentTime + .012); g.gain.exponentialRampToValueAtTime(.0001, x.currentTime + 1.3); o.connect(g).connect(out); o.start(); o.stop(x.currentTime + 1.4) }
$('#sound').addEventListener('click', (e) => { const on = e.currentTarget.getAttribute('aria-pressed') !== 'true'; if (!audio) startSound(); audio.x.resume(); audio.out.gain.setTargetAtTime(on ? .5 : 0, audio.x.currentTime, .4); e.currentTarget.setAttribute('aria-pressed', on); chord(lastU) })

// ---- start
resize(); attack(); chamber(); if (!world) picture()
new ResizeObserver(() => { clearTimeout(resize.later); resize.later = setTimeout(resize, 120) }).observe(document.body)
quiet.addEventListener('change', resize); document.fonts?.ready.then(measure)
if (world) { const later = window.requestIdleCallback ?? ((f) => setTimeout(f, 200)); let k = 1; const next = () => { if (world && k < world.count) { world.need(k++); later(next) } }; later(next) }
