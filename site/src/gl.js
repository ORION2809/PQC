// The few lines of WebGL2 and matrix work that this page needs, instead of a 3D library.
export const clamp = (x, a = 0, b = 1) => Math.min(b, Math.max(a, x))
export const mix = (a, b, k) => a + (b - a) * k
export const smooth = (x) => { x = clamp(x); return x * x * (3 - 2 * x) }
export const smoother = (x) => { x = clamp(x); return x * x * x * (x * (x * 6 - 15) + 10) }

export const V = {
  sub: (a, b) => [a[0] - b[0], a[1] - b[1], a[2] - b[2]],
  add: (a, b) => [a[0] + b[0], a[1] + b[1], a[2] + b[2]],
  mul: (a, k) => [a[0] * k, a[1] * k, a[2] * k],
  dot: (a, b) => a[0] * b[0] + a[1] * b[1] + a[2] * b[2],
  cross: (a, b) => [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]],
  norm: (a) => { const l = Math.hypot(a[0], a[1], a[2]) || 1; return [a[0] / l, a[1] / l, a[2] / l] },
  mix: (a, b, k) => a.map((x, i) => mix(x, b[i], k)),
}
export const M = {
  mul(a, b) { const o = new Float32Array(16); for (let c = 0; c < 4; c++) for (let r = 0; r < 4; r++) { let s = 0; for (let k = 0; k < 4; k++) s += a[k * 4 + r] * b[c * 4 + k]; o[c * 4 + r] = s } return o },
  perspective(fov, aspect, near, far) { const f = 1 / Math.tan(fov / 2), n = 1 / (near - far); return new Float32Array([f / aspect, 0, 0, 0, 0, f, 0, 0, 0, 0, (far + near) * n, -1, 0, 0, 2 * far * near * n, 0]) },
  ortho(s, near, far) { return new Float32Array([1 / s, 0, 0, 0, 0, 1 / s, 0, 0, 0, 0, -2 / (far - near), 0, 0, 0, -(far + near) / (far - near), 1]) },
  look(eye, at, up = [0, 1, 0]) {
    const z = V.norm(V.sub(eye, at)), x = V.norm(V.cross(up, z)), y = V.cross(z, x)
    return new Float32Array([x[0], y[0], z[0], 0, x[1], y[1], z[1], 0, x[2], y[2], z[2], 0, -V.dot(x, eye), -V.dot(y, eye), -V.dot(z, eye), 1])
  },
  apply(m, p, w = 1) { const o = [0, 0, 0, 0]; for (let r = 0; r < 4; r++) o[r] = m[r] * p[0] + m[4 + r] * p[1] + m[8 + r] * p[2] + m[12 + r] * w; return o },
}
// The rotation that turns +z to the normal n, after a spin around it.
export function facing(n, spin = 0) {
  n = V.norm(n)
  const s = Math.sin(spin / 2), c = Math.cos(spin / 2)
  let q = n[2] < -0.9999 ? [1, 0, 0, 0] : [-n[1], n[0], 0, 1 + n[2]]
  const l = Math.hypot(...q); q = q.map((x) => x / l)
  return [q[0] * c + q[1] * s, q[1] * c - q[0] * s, q[2] * c + q[3] * s, q[3] * c - q[2] * s]
}

export function program(gl, vs, fs, name) {
  const p = gl.createProgram(), list = [[gl.VERTEX_SHADER, vs], [gl.FRAGMENT_SHADER, fs]].map(([type, src]) => { const s = gl.createShader(type); gl.shaderSource(s, '#version 300 es\nprecision highp float;precision highp int;precision highp sampler2D;precision highp sampler2DArray;precision highp sampler2DShadow;\n' + src); gl.compileShader(s); gl.attachShader(p, s); return s })
  gl.linkProgram(p)
  const u = {}
  return {
    // Asking for the result makes the browser wait, so it's asked when the program is first used.
    use() {
      if (!p.ready) {
        if (!gl.getProgramParameter(p, gl.LINK_STATUS)) throw new Error(`${name}: ${gl.getProgramInfoLog(p)} ${list.map((s) => gl.getShaderInfoLog(s)).join(' ')}`)
        const n = gl.getProgramParameter(p, gl.ACTIVE_UNIFORMS)
        for (let i = 0; i < n; i++) { const a = gl.getActiveUniform(p, i), key = a.name.replace('[0]', ''); u[key] = { at: gl.getUniformLocation(p, a.name), type: a.type } }
        p.ready = true
      }
      gl.useProgram(p); return this
    },
    set(values) {
      for (const k in values) {
        const x = u[k], v = values[k]; if (!x) continue
        if (x.type === gl.FLOAT) typeof v === 'number' ? gl.uniform1f(x.at, v) : gl.uniform1fv(x.at, v)
        else if (x.type === gl.FLOAT_VEC2) gl.uniform2fv(x.at, v)
        else if (x.type === gl.FLOAT_VEC3) gl.uniform3fv(x.at, v)
        else if (x.type === gl.FLOAT_VEC4) gl.uniform4fv(x.at, v)
        else if (x.type === gl.FLOAT_MAT4) gl.uniformMatrix4fv(x.at, false, v)
        else gl.uniform1i(x.at, v)
      }
      return this
    },
  }
}
export function texture(gl, w, h, format, type, filter = gl.LINEAR) {
  const t = gl.createTexture(); gl.bindTexture(gl.TEXTURE_2D, t); gl.texStorage2D(gl.TEXTURE_2D, 1, format, w, h)
  for (const [k, v] of [[gl.TEXTURE_MIN_FILTER, filter], [gl.TEXTURE_MAG_FILTER, filter], [gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE], [gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE]]) gl.texParameteri(gl.TEXTURE_2D, k, v)
  return t
}
export function target(gl, w, h, format, samples = 0, depth = false) {
  w = Math.max(1, Math.round(w)); h = Math.max(1, Math.round(h))
  const tex = texture(gl, w, h, format), fbo = gl.createFramebuffer(), o = { w, h, tex, fbo }
  gl.bindFramebuffer(gl.FRAMEBUFFER, fbo); gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, tex, 0)
  const extra = []
  if (samples) {
    o.draw = gl.createFramebuffer(); gl.bindFramebuffer(gl.FRAMEBUFFER, o.draw)
    const c = gl.createRenderbuffer(); gl.bindRenderbuffer(gl.RENDERBUFFER, c); gl.renderbufferStorageMultisample(gl.RENDERBUFFER, samples, format, w, h); gl.framebufferRenderbuffer(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.RENDERBUFFER, c); extra.push(c)
  } else o.draw = fbo
  if (depth) { const d = gl.createRenderbuffer(); gl.bindRenderbuffer(gl.RENDERBUFFER, d); gl.renderbufferStorageMultisample(gl.RENDERBUFFER, samples, gl.DEPTH_COMPONENT24, w, h); gl.framebufferRenderbuffer(gl.FRAMEBUFFER, gl.DEPTH_ATTACHMENT, gl.RENDERBUFFER, d); extra.push(d) }
  o.begin = () => { gl.bindFramebuffer(gl.FRAMEBUFFER, o.draw); gl.viewport(0, 0, w, h) }
  o.end = () => { if (samples) { gl.bindFramebuffer(gl.READ_FRAMEBUFFER, o.draw); gl.bindFramebuffer(gl.DRAW_FRAMEBUFFER, fbo); gl.blitFramebuffer(0, 0, w, h, 0, 0, w, h, gl.COLOR_BUFFER_BIT, gl.NEAREST); gl.bindFramebuffer(gl.READ_FRAMEBUFFER, o.draw); gl.invalidateFramebuffer(gl.READ_FRAMEBUFFER, [gl.COLOR_ATTACHMENT0, ...(depth ? [gl.DEPTH_ATTACHMENT] : [])]) } }
  o.free = () => { gl.deleteTexture(tex); gl.deleteFramebuffer(fbo); if (samples) gl.deleteFramebuffer(o.draw); extra.forEach((r) => gl.deleteRenderbuffer(r)) }
  return o
}
