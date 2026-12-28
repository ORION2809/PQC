// Where the plates go in each scene, and in what light. A scene in daylight shows what anyone can see;
// a dark one shows what only the two devices know.
import { V, clamp, mix, smooth } from './gl.js'
import { rnd } from './plates.js'
const { PI, sin, cos, sqrt, floor, exp, log, hypot, atan2, ceil } = Math, TAU = PI * 2
const h2 = (x, y) => { const s = sin(x * 127.1 + y * 311.7) * 43758.5453; return s - floor(s) }
const noise = (x, y) => { const i = floor(x), j = floor(y), f = x - i, g = y - j, a = f * f * (3 - 2 * f), b = g * g * (3 - 2 * g); return mix(mix(h2(i, j), h2(i + 1, j), a), mix(h2(i, j + 1), h2(i + 1, j + 1), a), b) }

export function layers(P) {
  const { by, n } = P, all = []
  const range = (p) => Array.from({ length: p.end - p.start }, (_, i) => p.start + i)
  const layer = (id, o) => all.push({ id, ...o })

  // ---- The opening: standing inside a shell as large as a wave, looking out into the light.
  layer('open', {
    cam: { fov: 62, a: { eye: [-.6, .1, 9], at: [.5, .3, -8], roll: -.08, focus: 9 }, b: { eye: [-.2, .2, 3], at: [.6, .4, -14], roll: .05, focus: 9 } },
    tall: { fov: 84, a: { eye: [-.4, .1, 9], at: [.2, .5, -8], roll: -.1, focus: 9 }, b: { eye: [0, .2, 4], at: [.2, .4, -14], roll: .04, focus: 9 } },
    look: { zenith: '#5a96a3', horizon: '#ffe0c6', nadir: '#39606f', up: 1.1, sun: [.05, .06, -1], sunColor: '#fff0d8', sunUp: 3, sunSize: .02, glow: '#ffc79a', glowUp: 1.3, fog: '#ffe2c6', far: 52, iris: 1, exposure: 1, bloom: .35, lens: .9, wave: .22, thick: .5, haze: .8, shadow: 13, arc: 5, swirl: 5, edge: .6, right: .42 },
    place(put) {
      const turns = 1.42, b = .155, R = 3.1, z0 = 10, z1 = -46, total = (R / b) * (exp(b * TAU * turns) - 1), area = total * (z0 - z1), s = sqrt(area / n / 2.05) * 1.34
      const du = s * 1.5 / 1.34, dv = s * 1.732 / 1.34, cols = ceil(total / du), order = []
      for (let c = 0; c < cols; c++) for (let k = 0; k < (z0 - z1) / dv; k++) order.push([c * du, z0 - (k + (c & 1) * .5) * dv])
      for (let i = 0; i < n; i++) {
        const o = order[floor((i * 0.6180339887 % 1) * order.length)] ?? order[0]; let [a, z] = order[(i * 7919) % order.length] ?? o
        const th = log(1 + a * b / R) / b, ph = th - 2.35 + z * .012, ter = floor(noise(a * .16 + 9, z * .12) * 5 + noise(a * .5, z * .4) * 1.2) * .17, r = R * exp(b * th) - ter
        const q = [cos(ph) * r, sin(ph) * r, z], inn = [-cos(ph), -sin(ph), 0], lean = .34 + .1 * noise(a * .7, z * .7)
        put(i, q, V.add(V.add(inn, [0, 0, lean]), [(rnd(i) - .5) * .16, (rnd(i + 7) - .5) * .16, 0]), s * (.92 + .16 * rnd(i + 3)), { spin: rnd(i + 1) * .3, late: clamp((z0 - z) / 40) })
      }
    },
  })

  // ---- pieces that several scenes share
  const disc = (put, ids, at, face, s, o = {}) => { // a key is a disc, and its area is its size in bytes
    const z = V.norm(face), x = V.norm(V.cross(abs(z[1]) > .95 ? [1, 0, 0] : [0, 1, 0], z)), y = V.cross(z, x), c = s * .9
    ids.forEach((i, k) => {
      const r = c * sqrt(k + .5), a = k * 2.39996323, bow = (o.bow ?? .04) * r * r / (c * c * ids.length) * c * sqrt(ids.length)
      const p = V.add(at, V.add(V.add(V.mul(x, cos(a) * r), V.mul(y, sin(a) * r)), V.mul(z, bow + (rnd(i) - .5) * s * .18)))
      put(i, p, V.add(z, V.add(V.mul(x, -cos(a) * .16 + (rnd(i + 3) - .5) * .12), V.mul(y, -sin(a) * .16 + (rnd(i + 9) - .5) * .12))), s, { spin: a, late: (o.late ?? .2) + .5 * r / (c * sqrt(ids.length)) * (o.spread ?? .6), ...o.mood })
    }); return c * sqrt(ids.length)
  }
  const abs = Math.abs, used = () => { const u = new Uint8Array(n); return { take: (...ps) => ps.flatMap((p) => { const r = range(p); r.forEach((i) => { u[i] = 1 }); return r }), rest: () => Array.from({ length: n }, (_, i) => i).filter((i) => !u[i]) } }
  // Low islands of plates along a far shore, so that no scene hangs in nothing.
  const coast = (put, ids, z0, z1, wide, high, s, o = {}) => ids.forEach((i, k) => {
    const t = (k * .6180339887) % 1, q = (k * .7548776662) % 1, x = (t - .5) * wide * (1 + .5 * q), z = mix(z0, z1, q), m = noise(x * .07 + 40, z * .09) * .7 + noise(x * .19, z * .2 + 7) * .3, gap = o.gap ? smooth((abs(x - (o.mid ?? 0)) - o.gap) / 9) : 1
    const y = max(0, (m - .38) * high * 1.7 * gap), e = .6, gx = (noise((x + e) * .07 + 40, z * .09) - noise((x - e) * .07 + 40, z * .09)) * high * gap / e, gz = (noise(x * .07 + 40, (z + e) * .09) - noise(x * .07 + 40, (z - e) * .09)) * high * gap / e
    const ter = floor(y * 2.2) / 2.2; put(i, [x, y > .02 ? mix(y, ter, .75) : -.5 - rnd(i), z], [-gx + (rnd(i) - .5) * .2, 1, -gz + (rnd(i + 2) - .5) * .2], s * (.8 + .5 * rnd(i + 5)), { late: .3 + .5 * q, spin: rnd(i) * 6 })
  })
  const max = Math.max, min = Math.min

  // ---- Two moons: 32 bytes and 1,568 bytes, to scale.
  const SMALL = [5.4, 1.4, 8.5]
  layer('scale', {
    cam: { fov: 40, a: { eye: [4.2, 1.1, 15.4], at: [5.2, 1.5, 8.5], focus: 7 }, b: { eye: [-3, 2.1, 27], at: [.6, 5.1, 0], focus: 30 } },
    tall: { fov: 58, a: { eye: [4.7, 1.2, 15.8], at: [5.3, .1, 8.5], focus: 7.4 }, b: { eye: [-2.2, 2.6, 30], at: [1.7, .6, 0], focus: 33 } },
    look: { zenith: '#275a78', horizon: '#ff9f78', nadir: '#1c3444', up: .9, sun: [-.78, .3, .45], sunColor: '#ffd9ae', sunUp: 3.4, sunSize: .0005, glow: '#ffb27c', glowUp: .7, fog: '#d58a72', far: 105, bloom: .32, lens: .5, wave: .035, thick: .45, water: '#0e2d3b', waterUp: 1, ripple: .5, haze: 1, shadow: 15, arc: 3, swirl: 4, exposure: 1.05, ambient: .62, right: .3 },
    place(put) {
      const u = used(), big = u.take(by.KB), small = u.take(by.EB)
      disc(put, big, [2.2, 6.9, -4], [-.12, .02, 1], .245, { bow: -.12, late: .1 })
      disc(put, small, SMALL, [-.1, .02, 1], .245, { bow: -.1, late: .3 })
      coast(put, u.rest(), -70, -26, 150, 7, .55, { gap: 6, mid: 4 })
    },
  })

  // ---- The handshake: two shores, a server between them, and what crosses over.
  const shore = (put, ids, side) => ids.forEach((i, k) => { const r = sqrt((k + .5) / ids.length) * 9.4, a = k * 2.39996323, x = side * 13.2 + cos(a) * r, z = sin(a) * r * .8 - 1, m = max(0, 1 - r / 9.4), y = max(0, floor((m * 2.1 + noise(x * .4, z * .4) * .9 - .35) * 4) / 4); put(i, [x, y > 0 ? y : -.35, z], [(rnd(i) - .5) * .25 + cos(a) * .15, 1, (rnd(i + 4) - .5) * .25], .31, { late: rnd(i) * .5, spin: a }) })
  const gate = (put, ids) => ids.forEach((i, k) => { // the server: a plain ring that everything passes through
    const m = 26, a = floor(k / m) / floor(ids.length / m) * TAU, w = (k % m + (floor(k / m) & 1) * .5) / m * TAU, R = 5.6, sq = (x) => Math.sign(x) * abs(x) ** .6, u = sq(cos(w)) * .42, v = sq(sin(w)) * .95, c = .74, s2 = .673
    const px = cos(a) * (R + u), py = sin(a) * (R + u), pz = v, nx = cos(a) * cos(w), ny = sin(a) * cos(w), nz = sin(w)
    put(i, [px * c + pz * s2, 4.9 + py, -1 - px * s2 + pz * c], [nx * c + nz * s2, ny, -nx * s2 + nz * c], .17, { late: k / ids.length * .6, spin: 0, dark: .5 })
  })
  const hand = {
    cam: { fov: 42, a: { eye: [-3, 4.2, 28], at: [0, 4.4, -1], focus: 27 }, b: { eye: [3, 4.6, 27], at: [0, 4.4, -1], focus: 27 } },
    tall: { fov: 58, a: { eye: [-1, 4.6, 27], at: [.8, 1.4, -1], focus: 28 }, b: { eye: [2.6, 5, 25], at: [.9, 1.5, -1], focus: 26 } },
    look: { zenith: '#1d5f86', horizon: '#ffc48f', nadir: '#173545', up: .95, sun: [.72, .34, .42], sunColor: '#ffe9c4', sunUp: 3.8, sunSize: .0005, glow: '#ffcf9c', glowUp: .5, fog: '#ecc7a6', far: 120, bloom: .28, lens: .35, wave: .04, thick: .45, water: '#123f4e', waterUp: 1, ripple: .42, haze: 1, shadow: 21, arc: 1.4, swirl: 2.2, ambient: .4, right: .4 },
  }
  const hands = (id, over, where) => layer(id, { ...hand, ...over, place(put) {
    const u = used(), t = (x) => u.take(by[x]), spots = where(t); gate(put, u.take(...P.parts.filter((p) => p.chain > 0 && p.chain < (P.turns > 9 ? 3 : 2) && p.kind !== 2)))
    for (const [ids, at, s, o] of spots) disc(put, ids, at, o?.face ?? [-at[0] * .02, .02, 1], s ?? .125, { bow: -.12, ...o })
    const rest = u.rest(), h = rest.length >> 1; shore(put, rest.slice(0, h), -1); shore(put, rest.slice(h), 1)
  } })
  const lit = { mood: { glow: .75 } }
  hands('publish', {}, (t) => [[t('KB'), [2.6, 5.2, -.6]], [t('EB'), [-1.2, 3, 1.4]], [t('IB'), [-1.6, 5.6, 1]], [t('IA'), [-10.2, 4, 2]], [t('EA'), [-11.6, 5.2, 2], .0001], [t('ct'), [-11, 6, 0], .0001]])
  hands('agree', { cam: { ...hand.cam, a: { eye: [-12, 4.4, 36], at: [-7.4, 5.2, -1], focus: 36 }, b: { eye: [-9.5, 5, 33], at: [-7.4, 5.3, -1], focus: 33 } }, tall: { ...hand.tall, a: { eye: [-10, 5, 32], at: [-8.6, 1.4, -1], focus: 33 }, b: { eye: [-8.6, 5.4, 30], at: [-8.6, 1.5, -1], focus: 31 } } },
    (t) => [[t('KB'), [-14.4, 6.6, -1.4], .125, { late: 0 }], [t('EB'), [-10.4, 9.3, .4]], [t('IB'), [-8.7, 9.3, .4]], [t('IA'), [-10.4, 7.9, .4]], [t('EA'), [-8.7, 7.9, .4]], [t('ct'), [-3.4, 6.2, -1.4], .125, { late: .5 }],
      [t('dh1'), [-10.6, 5.9, 1.2], .125, lit], [t('dh2'), [-9.5, 5.4, 1.2], .125, lit], [t('dh3'), [-8.4, 5.9, 1.2], .125, lit], [t('ss'), [-6.1, 9.4, .6], .125, lit]])
  hands('send', { cam: { ...hand.cam, a: { eye: [5, 4.2, 37], at: [6.6, 5, -1], focus: 37 }, b: { eye: [10, 5, 34], at: [8, 5.1, -1], focus: 34 } }, tall: { ...hand.tall, a: { eye: [6, 5, 36], at: [8.2, 1, -1], focus: 37 }, b: { eye: [9, 5.4, 34], at: [8.4, 1.1, -1], focus: 35 } } },
    (t) => [[t('KB'), [15.4, 6.8, -2.2], .125, { late: 0 }], [t('ct'), [5.6, 5.6, -.6], .125, { late: .4 }], [t('EB'), [12, 9.8, .4]], [t('IB'), [13.4, 9.8, .4]], [t('IA'), [2.2, 8.9, .8]], [t('EA'), [3.6, 9.4, .8]], [[...t('T0'), ...t('K0'), ...t('m0'), ...t('mac0')], [.8, 4.4, .6], .105, { late: .5 }],
      [t('dh1'), [9.8, 7.8, 1], .125, lit], [t('dh2'), [10.9, 7.3, 1], .125, lit], [t('dh3'), [9.8, 6.6, 1], .125, lit], [t('ss'), [10.9, 6.1, 1], .125, lit], [[...t('R0'), ...t('C0')], [10.4, 3.9, 1.6], .16, { mood: { glow: 1 } }]])

  // ---- The mix: 160 secret bytes go down, 64 come out.
  const arm = (k, t) => { const a = k / 5 * TAU + 2.2 + (1 - t) * 1.9, r = mix(9.6, 3.4, t); return [cos(a) * r, .9 + 2.2 * (1 - t) - .4, sin(a) * r, a] }
  layer('mix', {
    cam: { fov: 46, a: { eye: [0, 13, 15], at: [0, .2, 0], roll: 0, focus: 18 }, b: { eye: [5, 10.4, 13.6], at: [0, .9, 0], roll: .06, focus: 15 } },
    tall: { fov: 74, a: { eye: [0, 17, 15], at: [0, 0, 2.6], focus: 21 }, b: { eye: [3, 15, 15], at: [0, .4, 2.6], focus: 19 } },
    look: { zenith: '#16444e', horizon: '#0d2a33', nadir: '#03080b', up: 1, sun: [-.35, .8, -.45], sunColor: '#cfeaf2', sunUp: 1.1, sunSize: .001, glow: '#7ab8c4', glowUp: .7, fog: '#05161b', far: 30, bloom: .75, lens: .8, wave: .16, thick: .5, haze: .3, shadow: 14, arc: 3, swirl: 6, exposure: 1.15, ambient: .8, edge: .9 },
    place(put) {
      const u = used(), ids = ['pad', 'dh1', 'dh2', 'dh3', 'ss'].map((x) => u.take(by[x])), out = u.take(by.R0, by.C0), guess = u.take(by.guess)
      ids.forEach((l, k) => l.forEach((i, j) => { const [x, y, z, a] = arm(k, j / 31); put(i, [x, y, z], [-cos(a) * .5, 1, -sin(a) * .5 + .3], .3, { glow: k ? .8 : .25, late: .2 + .5 * j / 31, spin: a }) }))
      const ring = (l, r, y, s, glow) => l.forEach((i, j) => { const a = -PI / 2 + j / 64 * TAU; put(i, [cos(a) * r, y, sin(a) * r], [cos(a) * -.25, 1, sin(a) * -.25 + .2], s, { glow, late: .8, spin: a }) })
      ring(out, 2.75, 1.5, .165, 1); ring(guess, 2.1, 1.35, .0001, 0)
      const rest = u.rest(); rest.forEach((i, k) => { const t = (k + .5) / rest.length, r = 1.5 + sqrt(t) * 19, a = k * 2.39996323 + 9 / r, y = -9.5 / (r + .55) + noise(cos(a) * r * .35 + 9, sin(a) * r * .35) * .9 + floor(noise(a * 1.2, r * .5) * 3) * .16, d = 9.5 / ((r + .55) ** 2)
        put(i, [cos(a) * r, y, sin(a) * r], [-cos(a) * d + .25 * sin(a), 1, -sin(a) * d - .25 * cos(a)], .13 + .0125 * r, { late: .1 + .5 * (1 - t), dark: .1, spin: a }) })
    },
  })

  // ---- The ratchet is a shell that grows by a chamber with every answer.
  const N = P.turns, B = .178, OUT = 7.4, SPAN = TAU * 1.42, DT = SPAN / N, end = .55
  const rad = (th) => OUT * exp(B * (th - end)), spot = (th, d, f) => { const R = rad(th), I = rad(th - TAU), c = (R + I) / 2, w = (R - I) / 2; const r = c + w * d * cos(f); return [cos(-th) * r, sin(-th) * r, -w * .95 * d * sin(f)] }
  const chamber = (i) => end - (N - i) * DT // where chamber i ends, counted from the innermost
  layer('ratchet', {
    chamber: (i) => spot(chamber(i) - DT * .5, .1, PI / 2), mark: (i) => spot(chamber(i) - DT * .5, 1.05, 0),
    cam: { fov: 40, a: { eye: [-9, 2.5, 15], at: [1.2, -.3, -1], roll: .06, focus: 17 }, b: { eye: [4.6, 1.6, 17.6], at: [1.5, -.5, -1], roll: -.02, focus: 18 } },
    tall: { fov: 62, a: { eye: [-6, 1, 17], at: [.3, -3.2, -1], roll: .06, focus: 18 }, b: { eye: [2, 0, 19], at: [.3, -3.4, -1], roll: 0, focus: 19 } },
    look: { zenith: '#2d5a78', horizon: '#3a2f52', nadir: '#160c1c', up: 1, sun: [.45, .5, .72], sunColor: '#ffe9d2', sunUp: 2.6, sunSize: .001, glow: '#ff9f7a', glowUp: .55, fog: '#150f22', far: 60, bloom: .5, lens: .55, wave: .02, thick: .5, haze: .3, shadow: 12, arc: 2.4, swirl: 5, ambient: 1.25, exposure: 1.1, edge: .9 },
    place(put) {
      const u = used()
      for (let i = 0; i <= N; i++) {
        const e = chamber(i), b = e - DT, wall = u.take(by['K' + i]), w = (rad(e) - rad(e - TAU)) / 2, cen = (f, th) => [cos(-th) * (rad(th) + rad(th - TAU)) / 2, sin(-th) * (rad(th) + rad(th - TAU)) / 2, 0]
        const late = i / N, area = DT * rad(e) * .667 * PI * w, s = sqrt(area / wall.length / 2.6) * 1.32
        wall.forEach((id, k) => { const f = ((k * .7548776662 + .5) % 1) * PI * 1.02 - .02, th = mix(b, e, (k * .5698402910 + .5) % 1), p = spot(th, 1, f), c = cen(f, th); put(id, p, V.add(V.norm(V.sub(c, p)), [(rnd(id) - .5) * .16, (rnd(id + 1) - .5) * .16, .1]), s, { late, spin: rnd(id) }) })
        if (i) { const sep = u.take(by['ct' + i]), ss = sqrt(PI * w * w / 2 / sep.length / 2.6) * 1.36; sep.forEach((id, k) => { const d = sqrt((k + .5) / sep.length), f = (k * .6180339887 % 1) * PI, th = b + .30 * DT * (1 - d * d) - .02, p = spot(th, d * .985, f), tan = [sin(-th), -cos(-th), 0]; put(id, p, V.add(tan, V.mul(V.norm(V.sub(cen(0, th), p)), d * .55)), ss, { late, spin: k }) }) }
        const mid = (id, k, th, s, o) => { const q = spot(th, .12, PI / 2); put(id, V.add(q, o.off ?? [0, 0, 0]), [0, .1, 1], s, { late, ...o }) }
        const root = u.take(by['R' + i]), chain = u.take(by['C' + i]); root.forEach((id, k) => mid(id, k, b + DT * (k + .5) / 32, w * .042, { glow: 1 }))
        chain.forEach((id, k) => { const a = k / 32 * TAU, q = w * .20; mid(id, k, b + DT * .62, w * .036, { glow: .55, off: [cos(a) * q, sin(a) * q, 0] }) })
        u.take(by['m' + i], by['mac' + i], by['T' + i]).forEach((id, k) => { const a = k * 2.39996, q = w * .043 * sqrt(k + .5); mid(id, k, b + DT * .62, w * .04, { off: [cos(a) * q, sin(a) * q, w * .22] }) })
        if (i) u.take(by['x' + i], by['ss' + i]).forEach((id, k) => { const f = PI * (k + .5) / 64, p = spot(b + .02, 1.03, f); put(id, V.add(p, [0, 0, .02]), [0, 0, 1], w * .034, { glow: .8, late }) })
      }
      const rest = u.rest(); rest.forEach((i, k) => { const a = k * 2.39996, r = 13 + 26 * sqrt(k / rest.length); put(i, [cos(a) * r, sin(a) * r * .7, -16 - 14 * rnd(i)], [rnd(i) - .5, rnd(i + 1) - .5, 1], .06 + .1 * rnd(i + 2), { late: rnd(i), dark: .2 }) })
    },
  })

  // ---- The storm: broken copies of one message.
  layer('storm', {
    wire: ['T1', 'ct1', 'K1', 'm1', 'mac1'],
    cam: { fov: 48, a: { eye: [6, 1.2, 16], at: [.8, .2, 0], roll: .05, focus: 16 }, b: { eye: [-3.4, -.4, 15], at: [.9, .1, 0], roll: -.05, focus: 15 } },
    tall: { fov: 70, a: { eye: [3, 1, 18], at: [0, -2.6, 0], roll: .04, focus: 18 }, b: { eye: [-2, 0, 17], at: [0, -2.6, 0], roll: -.03, focus: 17 } },
    look: { zenith: '#51707e', horizon: '#c9b9ac', nadir: '#4a4a55', up: .95, sun: [-.3, .35, -.88], sunColor: '#ffe2c0', sunUp: 2.6, sunSize: .004, glow: '#ffb98a', glowUp: 1, fog: '#a79f9f', far: 34, bloom: .4, lens: .9, wave: .3, thick: .4, haze: 1, shadow: 12, arc: 8, swirl: 9, edge: .8 },
    place(put) {
      const u = used(), w = u.take(...this.wire.map((x) => by[x])); disc(put, w, [1.2, .2, 0], [.04, .02, 1], .125, { bow: -.18, late: .1 })
      const rest = u.rest(); rest.forEach((i, k) => { const t = (k + .5) / rest.length, z = mix(9, -34, t), a = k * 2.39996 + z * .16, r = 6.6 + 9 * rnd(i) ** 2 + 2.4 * noise(a * 1.4, z * .2) + max(0, z) * .1; put(i, [cos(a) * r * 1.2, sin(a) * r, z], [rnd(i) - .5 - cos(a) * .8, rnd(i + 1) - .5 - sin(a) * .8, rnd(i + 2) - .2], .1 + .2 * rnd(i + 3) ** 2, { late: rnd(i), spin: rnd(i) * 6 }) })
    },
  })

  // ---- What the server has: rows upon rows, and no color in any of them.
  layer('server', {
    cam: { fov: 56, a: { eye: [-1.2, 2.2, 15], at: [.4, 3.6, -8], roll: -.02, focus: 15 }, b: { eye: [.9, 1.9, 5], at: [-.4, 3.4, -16], roll: .02, focus: 15 } },
    tall: { fov: 78, a: { eye: [-.6, 2.4, 15], at: [.2, 2.4, -8], focus: 15 }, b: { eye: [.5, 2.1, 6], at: [-.2, 2, -16], focus: 15 } },
    look: { zenith: '#6d7b80', horizon: '#c9d2d2', nadir: '#3a4447', up: .9, sun: [.1, .55, -.83], sunColor: '#eef4f4', sunUp: 1.6, sunSize: .0003, glow: '#e6f0f2', glowUp: .8, fog: '#aebabb', far: 38, iris: .12, dim: .9, bloom: .5, lens: .7, wave: 0, thick: 1.1, haze: .4, shadow: 16, arc: 1.6, swirl: 1.5, edge: .9, ambient: .7, water: '#1c2426', waterUp: 1, ripple: .10 },
    place(put) {
      const u = used(), msg = u.take(...P.parts.filter((p) => /^m\d/.test(p.id))), rest = u.rest(), rows = 34, dy = .36, dz = .235, per = ceil(rest.length / 2 / rows)
      const wall = (side, row, k) => { const z = 13 - k * dz - (floor(k / 22) * .5), y = .3 + row * dy + floor(row / 6) * .34, out = floor(h2(floor(k / 22), floor(row / 6) + side * 9) * 3) * .22; return [side * (4.3 + out), y, z] }
      rest.forEach((i, q) => { const side = q & 1 ? 1 : -1, r = q >> 1, row = r % rows, k = floor(r / rows); put(i, wall(side, row, k), [-side, .02, .10 * (rnd(i) - .5)], .175, { late: clamp(k / per) * .8, spin: PI / 6 }) })
      const list = P.parts.filter((p) => /^m\d/.test(p.id)); let c = 0
      list.forEach((p, s) => { const side = s & 1 ? 1 : -1, row = 3 + (s * 5) % 13, k0 = 26 + s * (P.turns > 9 ? 13 : 20); for (let j = p.start; j < p.end; j++) { const [x, y, z] = wall(side, row, k0 + (j - p.start)); put(j, [x - side * .3, y, z], [-side, 0, .1], .185, { glow: .9, late: .85, spin: PI / 6 }) } })
    },
  })

  // ---- A group: sixty devices, and one sender's key for each of them.
  const pads = 60, pad = (k) => { const r = 3.6 + 15.5 * sqrt((k + .5) / pads), a = k * 2.39996323 + .6; return [cos(a) * r, .1, sin(a) * r * .82] }
  layer('group', {
    pad, pads, members: [],
    cam: { fov: 46, a: { eye: [0, 15, 26], at: [0, 0, -1], focus: 27 }, b: { eye: [9, 9.5, 23], at: [1, 0, -1], focus: 23 } },
    tall: { fov: 72, a: { eye: [0, 22, 24], at: [0, 0, 5], focus: 30 }, b: { eye: [4, 18, 23], at: [0, 0, 5], focus: 27 } },
    look: { zenith: '#0f2f4c', horizon: '#2b4a63', nadir: '#050b14', up: 1, sun: [-.4, .55, -.72], sunColor: '#cfe4ff', sunUp: 2.6, sunSize: .0007, glow: '#6d93c4', glowUp: .8, fog: '#0b1a2b', far: 60, bloom: .7, lens: .6, wave: .05, thick: .4, water: '#04101a', waterUp: 1, ripple: .45, haze: .4, stars: 1.4, shadow: 21, arc: 4, swirl: 5, ambient: 1.1, exposure: 1.15, edge: .9 },
    place(put) {
      const u = used(), light = u.take(...P.parts.filter((p) => p.kind === 2)), rest = u.rest(), mid = floor(rest.length * .09), each = floor((rest.length - mid) / pads); this.members = Array.from({ length: pads }, () => [])
      disc(put, rest.slice(0, mid), [0, .5, 0], [0, 1, .12], .098, { bow: .1, late: .1 })
      for (let k = 0; k < pads; k++) { const ids = rest.slice(mid + k * each, k === pads - 1 ? undefined : mid + (k + 1) * each); disc(put, ids, pad(k), [0, 1, .1], .082, { bow: .16, late: .2 + .5 * k / pads }); this.members[k].push(...ids) }
      light.forEach((i, j) => { const k = j % pads, t = (floor(j / pads) + .5) / ceil(light.length / pads), p = pad(k), a = V.norm([p[0], 0, p[2]]), s = 2.6, d = hypot(p[0], p[2]) - 1.2, r = mix(s, d, t); put(i, [a[0] * r, .5 + sin(t * PI) * (.9 + d * .11), a[2] * r], [0, 1, 0], .075, { glow: 1, late: .3 + .6 * t }); this.members[k].push(i) })
    },
  })

  // ---- A call: two ribbons of frames through a server that can't open them.
  layer('call', {
    cam: { fov: 48, a: { eye: [-9, 2, 17], at: [1, .6, 0], roll: -.05, focus: 17 }, b: { eye: [-3, .4, 14], at: [2.4, .6, 0], roll: .05, focus: 14 } },
    tall: { fov: 72, a: { eye: [-6, 1, 19], at: [0, -2.4, 0], roll: -.05, focus: 19 }, b: { eye: [-2, 0, 17], at: [.6, -2.6, 0], roll: .05, focus: 17 } },
    look: { zenith: '#59668f', horizon: '#ffb48f', nadir: '#5d4763', up: 1, sun: [.6, .16, -.78], sunColor: '#ffdcb0', sunUp: 3, sunSize: .003, glow: '#ff9c6e', glowUp: 1, fog: '#e0a593', far: 60, bloom: .4, lens: .9, wave: .16, thick: .4, haze: 1, shadow: 14, arc: 3, swirl: 6, edge: .7 },
    place(put) {
      const ids = Array.from({ length: n }, (_, i) => i), wide = 13
      ids.forEach((i, k) => { const s = k & 1 ? 1 : -1, row = floor(k / 2), t = floor(row / wide) / (n / 2 / wide), across = (row % wide + (floor(row / wide) & 1) * .5) / wide - .5, x = mix(-26, 30, t), a = t * TAU * 1.9 + (s > 0 ? PI : 0), open = 2.3 + 1.2 * cos(t * TAU * 1.0), w = 3.4, tw = a * .8 + t * 3
        const cy = sin(a) * open, cz = cos(a) * open - 4 * abs(t - .5), off = [0, cos(tw) * across * w, sin(tw) * across * w]
        put(i, [x, cy + off[1] + .6, cz + off[2]], [.12, -sin(tw), cos(tw)], .185, { late: s > 0 ? t : 1 - t, spin: PI / 6 }) })
    },
  })

  // ---- The end: the shell from outside, closed, on quiet water. The opening was a view from within it.
  layer('home', {
    cam: { fov: 38, a: { eye: [6, 1.6, 30], at: [1, 4.4, 0], focus: 30 }, b: { eye: [-5, 2.4, 20], at: [1.1, 3.9, 0], focus: 21 } },
    tall: { fov: 58, a: { eye: [2, 1.8, 28], at: [1, 1.6, 0], focus: 28 }, b: { eye: [-4, 2.6, 21], at: [1, 1.2, 0], focus: 22 } },
    look: { zenith: '#5b9fb4', horizon: '#ffd9bd', nadir: '#3b5f6c', up: 1, sun: [-.62, .3, .5], sunColor: '#ffe6c4', sunUp: 3.2, sunSize: .0005, glow: '#ffc79c', glowUp: .7, fog: '#f2c9ae', far: 120, bloom: .32, lens: .5, wave: .02, thick: .5, water: '#174452', waterUp: 1, ripple: .36, haze: 1, shadow: 15, arc: 4, swirl: 6, ambient: .7 },
    place(put) {
      const b = .175, R = 5.6, t1 = 0, t0 = -TAU * 2.6, wOf = (th) => R * exp(b * th) * (1 - exp(-b * TAU)) / 2 * 1.06, cOf = (th) => R * exp(b * th) * (1 + exp(-b * TAU)) / 2, area = (th) => exp(2 * b * th), A0 = area(t0), A1 = area(t1)
      const lit = by['R' + P.turns], isLit = (i) => i >= by.pad.start
      const body = by.pad.start; for (let i = 0; i < n; i++) {
        if (isLit(i)) { const k = i - body, m = n - body, a = k * 2.39996, q = wOf(t1) * .93 * sqrt((k + .5) / m), th = t1 - .16 - .2 * (1 - (k / m)), c = cOf(th), ph = -th + .35, e = [cos(ph), sin(ph)], r = c + cos(a) * q; put(i, [e[0] * r + 1.2, e[1] * r + 2.3, sin(a) * q * 1.05], [e[1], -e[0], .1], .2, { glow: .5, late: .95, spin: a }); continue }
        const t = (i + .5) / body, th = log(A0 + (A1 - A0) * t) / (2 * b), f = (i * .6180339887 % 1) * TAU, c = cOf(th), rib = 1 + .035 * sin(th * 14), w = wOf(th) * rib, ph = -th + .35, r = c + cos(f) * w, e = [cos(ph), sin(ph)]
        put(i, [e[0] * r + 1.2, e[1] * r + 2.3, sin(f) * w * 1.05], [e[0] * cos(f) + (rnd(i) - .5) * .1, e[1] * cos(f) + (rnd(i + 2) - .5) * .1, sin(f)], .036 + .118 * exp(b * th) * (P.turns > 9 ? 1 : 1.25), { late: t, spin: f })
      }
    },
  })
  return all
}
