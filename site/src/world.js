import { M, V, clamp, facing, mix, program, smooth, smoother, target, texture } from './gl.js'
import * as S from './shaders.js'
import { layers } from './layers.js'

const hex = (s) => [1, 3, 5].map((i) => { const x = parseInt(s.slice(i, i + 2), 16) / 255; return x <= .04045 ? x / 12.92 : ((x + .055) / 1.055) ** 2.4 })
const light = (a, k = 1) => (typeof a === 'string' ? hex(a) : a).map((x) => x * k)

export const TIERS = {
  high: { samples: 4, scale: 1, shadow: 2048, mirror: .5, lens: true, bloom: 5 },
  mid: { samples: 4, scale: 1, shadow: 1024, mirror: .4, lens: true, bloom: 5 },
  low: { samples: 2, scale: .85, shadow: 1024, mirror: .33, lens: false, bloom: 4 },
}

export function createWorld(gl, P, tier) {
  if (!gl.getExtension('EXT_color_buffer_half_float') && !gl.getExtension('EXT_color_buffer_float')) throw new Error('no half float')
  gl.getExtension('EXT_color_buffer_float')
  const Q = { ...TIERS[tier] }
  const prog = {
    plate: program(gl, S.PLATE_VS, S.PLATE_FS, 'plate'), shade: program(gl, S.PLATE_VS, S.SHADE_FS, 'shade'), sky: program(gl, S.SKY_VS, S.SKY_FS, 'sky'), water: program(gl, S.WATER_VS, S.WATER_FS, 'water'),
    down: program(gl, S.FULL, S.DOWN_FS, 'down'), up: program(gl, S.FULL, S.UP_FS, 'up'), lens: program(gl, S.FULL, S.LENS_FS, 'lens'), final: program(gl, S.FULL, S.FINAL_FS, 'final'),
  }
  // ---- one hexagonal plate
  const at = [], normal = [], idx = [], ring = (r, z) => Array.from({ length: 6 }, (_, i) => { const a = Math.PI / 3 * i; return [Math.cos(a) * r, Math.sin(a) * r, z] })
  const face = (pts) => { const n = V.norm(V.cross(V.sub(pts[1], pts[0]), V.sub(pts[2], pts[0]))), s = at.length / 3; pts.forEach((p) => { at.push(...p); normal.push(...n) }); for (let i = 1; i < pts.length - 1; i++) idx.push(s, s + i, s + i + 1) }
  const top = ring(.86, .5), rim = ring(1, .05); face(top); for (let i = 0; i < 6; i++) face([rim[i], rim[(i + 1) % 6], top[(i + 1) % 6], top[i]]); face([...rim].reverse())
  const vao = gl.createVertexArray(); gl.bindVertexArray(vao)
  const buffer = (data, where, size, type, norm, per, usage = gl.STATIC_DRAW) => { const b = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, b); gl.bufferData(gl.ARRAY_BUFFER, data, usage); gl.enableVertexAttribArray(where); gl.vertexAttribPointer(where, size, type, norm, 0, 0); if (per) gl.vertexAttribDivisor(where, 1); return b }
  buffer(new Float32Array(at), 0, 3, gl.FLOAT); buffer(new Float32Array(normal), 1, 3, gl.FLOAT)
  const bytes = new Float32Array(P.n * 4)
  for (let i = 0; i < P.n; i++) { bytes[i * 4] = P.data[i * 4] / 255; bytes[i * 4 + 1] = P.data[i * 4 + 1]; bytes[i * 4 + 2] = P.data[i * 4 + 2] / 255; bytes[i * 4 + 3] = P.data[i * 4 + 3] / 255 }
  const byteBuffer = buffer(bytes, 2, 4, gl.FLOAT, false, true, gl.DYNAMIC_DRAW)
  const ib = gl.createBuffer(); gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, ib); gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, new Uint16Array(idx), gl.STATIC_DRAW)
  gl.bindVertexArray(null); const empty = gl.createVertexArray()

  // ---- where every plate is, in every scene
  const all = layers(P), F = all.length, W = 256, H = Math.ceil(P.n / W), cells = W * H
  const stack = (format, f) => { const t = gl.createTexture(); gl.bindTexture(gl.TEXTURE_2D_ARRAY, t); gl.texStorage3D(gl.TEXTURE_2D_ARRAY, 1, format, W, H, F); gl.texParameteri(gl.TEXTURE_2D_ARRAY, gl.TEXTURE_MIN_FILTER, gl.NEAREST); gl.texParameteri(gl.TEXTURE_2D_ARRAY, gl.TEXTURE_MAG_FILTER, gl.NEAREST); return t }
  const tPos = stack(gl.RGBA32F), tTurn = stack(gl.RGBA16F), tMood = stack(gl.RGBA8)
  const place = (l) => {
    const pos = new Float32Array(cells * 4), turn = new Float32Array(cells * 4), mood = new Uint8Array(cells * 4)
    const put = (i, p, n, size, o = {}) => {
      pos.set([p[0], p[1], p[2], size], i * 4); turn.set(facing(n, o.spin ?? 0), i * 4)
      mood[i * 4] = clamp(o.glow ?? 0) * 255; mood[i * 4 + 1] = clamp(o.gold ?? 0) * 255; mood[i * 4 + 2] = clamp(o.dark ?? 0) * 255; mood[i * 4 + 3] = clamp(o.late ?? .5) * 255
    }
    l.place(put); l.pos = pos; l.mood = mood; l.turnData = turn; l.ready = true
    gl.activeTexture(gl.TEXTURE0)
    for (const [t, data, type] of [[tPos, pos, gl.FLOAT], [tTurn, turn, gl.FLOAT], [tMood, mood, gl.UNSIGNED_BYTE]]) { gl.bindTexture(gl.TEXTURE_2D_ARRAY, t); gl.texSubImage3D(gl.TEXTURE_2D_ARRAY, 0, 0, 0, l.index, W, H, 1, gl.RGBA, type, data) }
  }
  all.forEach((l, i) => { l.index = i; l.sun = V.norm(l.look.sun) })
  const need = (i) => { const l = all[clamp(i, 0, F - 1)]; if (!l.ready) place(l); return l }
  const sendMood = (l) => { gl.activeTexture(gl.TEXTURE0); gl.bindTexture(gl.TEXTURE_2D_ARRAY, tMood); gl.texSubImage3D(gl.TEXTURE_2D_ARRAY, 0, 0, 0, l.index, W, H, 1, gl.RGBA, gl.UNSIGNED_BYTE, l.mood) }

  const shadeMap = () => { const s = Q.shadow, t = texture(gl, s, s, gl.DEPTH_COMPONENT24, null, gl.LINEAR); gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_COMPARE_MODE, gl.COMPARE_REF_TO_TEXTURE); gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_COMPARE_FUNC, gl.LEQUAL); const f = gl.createFramebuffer(); gl.bindFramebuffer(gl.FRAMEBUFFER, f); gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.DEPTH_ATTACHMENT, gl.TEXTURE_2D, t, 0); gl.drawBuffers([gl.NONE]); gl.readBuffer(gl.NONE); return { t, f, s } }
  const shade = shadeMap()
  let main, mirror, half, chain = [], size = [0, 0]
  const free = () => [main, mirror, half, ...chain].forEach((t) => t?.free())
  function resize(w, h, dpr) {
    free(); size = [Math.round(w * dpr), Math.round(h * dpr)]
    const k = Q.scale, [W2, H2] = [size[0] * k, size[1] * k]
    main = target(gl, W2, H2, gl.RGBA16F, Q.samples, true); mirror = target(gl, W2 * Q.mirror, H2 * Q.mirror, gl.RGBA16F, 0, true); half = Q.lens ? target(gl, W2 / 2, H2 / 2, gl.RGBA16F) : null
    chain = []; for (let i = 0; i < Q.bloom; i++) chain.push(target(gl, W2 / 2 ** (i + 1), H2 / 2 ** (i + 1), gl.RGBA16F)); for (let i = 0; i < Q.bloom - 1; i++) chain.push(target(gl, chain[i].w, chain[i].h, gl.RGBA16F))
  }
  const bind = (unit, t, kind = gl.TEXTURE_2D) => { gl.activeTexture(gl.TEXTURE0 + unit); gl.bindTexture(kind, t) }

  // Between two scenes, the camera and the light are between them too.
  const camAt = (l, v, tall) => { const c = { ...l.cam, ...(tall > 0 && l.tall ? {} : {}) }, a = { ...c, ...l.cam.a }, b = { ...c, ...l.cam.b }
    const one = (x, y) => ({ eye: V.mix(x.eye, y.eye, v), at: V.mix(x.at, y.at, v), fov: mix(x.fov, y.fov, v), roll: mix(x.roll ?? 0, y.roll ?? 0, v), focus: mix(x.focus ?? 0, y.focus ?? 0, v) })
    const wide = one(a, b); if (!l.tall || tall <= 0) return wide
    const t = { ...c, ...l.tall }, up = one({ ...t, ...l.tall.a }, { ...t, ...l.tall.b }); return one2(wide, up, tall) }
  const one2 = (x, y, v) => ({ eye: V.mix(x.eye, y.eye, v), at: V.mix(x.at, y.at, v), fov: mix(x.fov, y.fov, v), roll: mix(x.roll, y.roll, v), focus: mix(x.focus, y.focus, v) })
  const LOOK = { zenith: '#ffffff', horizon: '#ffffff', nadir: '#888888', sunColor: '#ffffff', sunUp: 1, glow: '#ffffff', glowUp: 1, sunSize: .004, haze: .5, fog: '#ffffff', far: 60, iris: 1, dim: 0, exposure: 1, bloom: .5, lens: 0, ambient: 1, wave: .1, thick: .35, water: null, waterUp: 0, ripple: .5, stars: 0, arc: 2, swirl: 3, edge: .5, shadow: 14, right: .3 }
  const look = (l) => l.lit ??= (() => { const o = { ...LOOK, ...l.look }; return { ...o, zenith: light(o.zenith, o.up ?? 1), horizon: light(o.horizon, o.up ?? 1), nadir: light(o.nadir), sunColor: light(o.sunColor, o.sunUp), glow: light(o.glow, o.glowUp), fog: light(o.fog, o.up ?? 1), water: light(o.water ?? '#000000') } })()

  let view, proj, cam, inv, L, last, shift = 0
  // u counts scenes: 2.3 is three tenths of the way from scene 2 to scene 3. v is how far one has read within a scene.
  function frame({ time, u, v = .5, pointer = null, calm = 0, pick = -1, touch = 0, nudge = [0, 0], fade = 0, fadeTo = [1, 1, 1], to = null, wide = true }) {
    const i = clamp(Math.floor(u), 0, F - 1), j = Math.min(i + 1, F - 1), k = clamp(u - i), A = need(i), B = need(j), e = smoother(k), aspect = size[0] / size[1], tall = clamp((1.15 - aspect) / .5)
    const ca = camAt(A, k > 0 ? 1 : v, tall), cb = camAt(B, k > 0 ? 0 : v, tall); cam = k > 0 ? one2(ca, cb, e) : ca
    const la = look(A), lb = look(B); L = {}; for (const n in la) L[n] = Array.isArray(la[n]) ? V.mix(la[n], lb[n], e) : typeof la[n] === 'number' ? mix(la[n], lb[n], e) : la[n]
    const sun = V.norm(V.mix(A.sun, B.sun, e)), dir = V.norm(V.sub(cam.at, cam.eye)), side = V.norm(V.cross(dir, [0, 1, 0])), over = V.cross(side, dir), reach = Math.hypot(...V.sub(cam.at, cam.eye)) * .045
    const eye = V.add(cam.eye, V.add(V.mul(side, nudge[0] * reach), V.mul(over, nudge[1] * reach))), up = V.add(V.mul(over, Math.cos(cam.roll)), V.mul(side, Math.sin(cam.roll)))
    // A tall screen sees as much sideways as a wide one would need.
    const fov = cam.fov * Math.PI / 180; view = M.look(eye, cam.at, up); proj = M.perspective(fov, aspect, .08, 400); shift = L.right * (1 - tall) * (wide ? 1 : 0); proj[8] = -shift
    inv = new Float32Array([view[0], view[4], view[8], 0, view[1], view[5], view[9], 0, view[2], view[6], view[10], 0, 0, 0, 0, 1])
    const tan = [Math.tan(fov / 2) * aspect, Math.tan(fov / 2)], focus = cam.focus || Math.hypot(...V.sub(cam.at, eye)), water = L.waterUp > .01
    const s = L.shadow, mid = V.add(cam.eye, V.mul(V.sub(cam.at, cam.eye), Math.min(1, s * .8 / Math.hypot(...V.sub(cam.at, cam.eye))))), shadeM = M.mul(M.ortho(s, .1, s * 4), M.look(V.add(mid, V.mul(sun, s * 2)), mid, Math.abs(sun[1]) > .95 ? [1, 0, 0] : [0, 1, 0]))
    let ray0 = [0, 0, 0, 0], ray1 = [0, 0, -1]
    if (pointer) { const q = [(pointer[0] - shift) * tan[0], pointer[1] * tan[1], -1], w = M.apply(inv, q, 0); ray0 = [...eye, 1]; ray1 = V.norm(w) }
    const air = { uZenith: L.zenith, uHorizon: L.horizon, uNadir: L.nadir, uSun: sun, uSunColor: L.sunColor, uGlow: L.glow, uSunSize: L.sunSize, uHaze: L.haze, uEye: eye, uFog: L.fog, uFogFar: L.far, uTime: time, uFocus: focus, uLens: L.lens }
    const where = { uPos: 0, uTurn: 1, uMood: 2, uFrom: i, uTo: j, uBlend: k, uTime: time, uArc: mix(la.arc, lb.arc, e), uSwirl: mix(la.swirl, lb.swirl, e), uCalm: calm, uWave: L.wave, uThick: L.thick, uRay0: ray0, uRay1: ray1, uTouch: touch, uView: view, uProj: proj, uShade: shadeM, uFlip: 0 }
    const draw = () => gl.drawElementsInstanced(gl.TRIANGLES, idx.length, gl.UNSIGNED_SHORT, 0, P.n)
    bind(0, tPos, gl.TEXTURE_2D_ARRAY); bind(1, tTurn, gl.TEXTURE_2D_ARRAY); bind(2, tMood, gl.TEXTURE_2D_ARRAY)
    gl.enable(gl.DEPTH_TEST); gl.disable(gl.CULL_FACE); gl.disable(gl.BLEND); gl.depthFunc(gl.LEQUAL)
    gl.bindVertexArray(vao)
    gl.bindFramebuffer(gl.FRAMEBUFFER, shade.f); gl.viewport(0, 0, shade.s, shade.s); gl.clear(gl.DEPTH_BUFFER_BIT)
    prog.shade.use().set({ ...where, uView: M.mul(M.ortho(1, 0, 1), new Float32Array([1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1])), uProj: shadeM, ...{ uView: ID } }); draw()
    const mine = { ...air, ...where, uTimeF: time, uIris: L.iris, uDim: L.dim, uAmbient: L.ambient, uShadow: 1, uFlipF: 0, uSolid: 0, uPick: pick, uShadeMap: 3, uShadeSize: shade.s }
    if (water) {
      mirror.begin(); gl.clearColor(0, 0, 0, 0); gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT); bind(3, null)
      prog.plate.use().set({ ...mine, uFlip: 1, uFlipF: 1, uShadow: 0, uLens: 0, uSolid: 1 }); bind(3, shade.t); draw(); mirror.end()
    }
    main.begin(); gl.clearColor(...L.fog, 1); gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT); bind(3, shade.t)
    prog.plate.use().set(mine); draw()
    gl.bindVertexArray(empty)
    if (water) { bind(4, mirror.tex); prog.water.use().set({ ...air, uView: view, uProj: proj, uMirror: 4, uSize: [main.w, main.h], uWater: L.water, uRipple: L.ripple * (1 - calm * .5), uHas: 1 }); gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4) }
    prog.sky.use().set({ ...air, uInvView: inv, uTan: tan, uShift: shift, uStars: L.stars }); gl.drawArrays(gl.TRIANGLES, 0, 3)
    main.end(); gl.disable(gl.DEPTH_TEST)
    // ---- blur, glow, film
    const pass = (p, t, values) => { t.begin(); p.use().set(values); gl.drawArrays(gl.TRIANGLES, 0, 3) }, n = Q.bloom
    let src = main; for (let a = 0; a < n; a++) { bind(0, src.tex); pass(prog.down, chain[a], { uTex: 0, uPx: [1 / src.w, 1 / src.h], uFirst: a ? 0 : 1 }); src = chain[a] }
    for (let a = n - 2; a >= 0; a--) { bind(0, src.tex); bind(1, chain[a].tex); const t = chain[n + a]; pass(prog.up, t, { uTex: 0, uAdd: 1, uPx: [.5 / src.w, .5 / src.h], uMixIn: 1.05 }); src = t }
    const blur = Q.lens && L.lens > .02; if (blur) { bind(0, main.tex); pass(prog.lens, half, { uTex: 0, uPx: [1 / half.w, 1 / half.h], uMost: half.h * .016 }) }
    bind(0, main.tex); bind(1, blur ? half.tex : main.tex); bind(2, src.tex)
    gl.bindFramebuffer(gl.FRAMEBUFFER, to); gl.viewport(0, 0, size[0], size[1])
    prog.final.use().set({ uTex: 0, uBlur: 1, uBloom: 2, uHasBlur: blur ? 1 : 0, uExposure: L.exposure, uBloomUp: L.bloom, uGrain: .016, uTime: calm ? 0 : time, uEdge: L.edge, uFade: fade, uFadeTo: fadeTo, uSize: size }); gl.drawArrays(gl.TRIANGLES, 0, 3)
    last = { i, j, k, eye }
  }
  const ID = new Float32Array([1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1])
  const project = (p) => { const v4 = M.apply(view, p), c = M.apply(proj, [v4[0], v4[1], v4[2]]); return { x: (c[0] / c[3] * .5 + .5), y: (.5 - c[1] / c[3] * .5), front: c[3] > 0, far: c[3] } }
  // The plate under a finger: the nearest one to the ray, without drawing anything.
  function under(pointer) {
    if (!view || last.k > .02 && last.k < .98) return -1
    const l = all[last.k >= .98 ? last.j : last.i], tan = 1 / proj[5], asp = proj[5] / proj[0], d = V.norm(M.apply(inv, [(pointer[0] - shift) * tan * asp, pointer[1] * tan, -1], 0)), e = last.eye, a = l.pos
    let best = -1, near = 1e9
    for (let i = 0; i < P.n; i++) { const o = i * 4, s = a[o + 3]; if (s < .001) continue; const x = a[o] - e[0], y = a[o + 1] - e[1], z = a[o + 2] - e[2], t = x * d[0] + y * d[1] + z * d[2]; if (t < .1 || t > near) continue; const r = (x - d[0] * t) ** 2 + (y - d[1] * t) ** 2 + (z - d[2] * t) ** 2, q = s + t * .0018; if (r < q * q) { near = t; best = i } }
    return best
  }
  const sendPos = (l) => { gl.activeTexture(gl.TEXTURE0); gl.bindTexture(gl.TEXTURE_2D_ARRAY, tPos); gl.texSubImage3D(gl.TEXTURE_2D_ARRAY, 0, 0, 0, l.index, W, H, 1, gl.RGBA, gl.FLOAT, l.pos) }
  const setBytes = (start, data) => { for (let i = 0; i < data.length; i++) { bytes[(start + i) * 4] = data[i] / 255; P.data[(start + i) * 4] = data[i] } gl.bindBuffer(gl.ARRAY_BUFFER, byteBuffer); gl.bufferSubData(gl.ARRAY_BUFFER, start * 16, bytes, start * 4, data.length * 4) }
  return { frame, resize, project, under, need, place, sendMood, sendPos, setBytes, layers: all, count: F, quality: Q, tier, get size() { return size } }
}
