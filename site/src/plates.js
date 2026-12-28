// Every plate in the scenes is one byte of one real conversation. This file says which plate is which byte.
import { fields } from './olm3.js'
export const PEARL = 0, STEEL = 1, SECRET = 2, CIPHER = 3
const rnd = (i) => { let x = Math.imul(i + 1, 0x9e3779b1); x ^= x >>> 15; x = Math.imul(x, 0x85ebca6b); x ^= x >>> 13; x = Math.imul(x, 0xc2b2ae35); x ^= x >>> 16; return (x >>> 0) / 4294967296 }
export { rnd }

export function plates(c) {
  const parts = [], by = {}
  let n = 0
  const add = (id, bytes, kind, chain, name) => { const p = { id, bytes, kind, chain, name, start: n, end: n + bytes.length }; parts.push(p); by[id] = p; n += bytes.length }
  add('IB', c.IB.public, STEEL, -1, 'Bob’s identity key, X25519')
  add('EB', c.EB.public, STEEL, -1, 'Bob’s one-time key, X25519')
  add('KB', c.KB.public, PEARL, -1, 'Bob’s one-time key, ML-KEM-1024')
  add('IA', c.IA.public, STEEL, -1, 'Alice’s identity key, X25519')
  add('EA', c.EA.public, STEEL, -1, 'Alice’s ephemeral key, X25519')
  add('ct', c.setup.ct, PEARL, -1, 'ML-KEM-1024 ciphertext')
  for (const k of c.chains) {
    const m = k.i ? k.wire : fields(k.wire.subarray(1))[4], f = fields(m.subarray(1, -32))
    add('T' + k.i, k.T.public, STEEL, k.i, `ratchet key ${k.i}, X25519`)
    if (k.ct) add('ct' + k.i, k.ct, PEARL, k.i, `ML-KEM-768 ciphertext ${k.i}`)
    add('K' + k.i, k.K.public, PEARL, k.i, `ratchet key ${k.i}, ML-KEM-768`)
    add('m' + k.i, f[4], CIPHER, k.i, `message ${k.i}, AES-256-CBC`)
    add('mac' + k.i, m.subarray(-32), CIPHER, k.i, `message ${k.i}, HMAC-SHA-256`)
  }
  add('pad', new Uint8Array(32).fill(255), SECRET, -1, 'padding, 32 times 0xFF')
  add('dh1', c.setup.dh1, SECRET, -1, 'DH1, X25519 secret')
  add('dh2', c.setup.dh2, SECRET, -1, 'DH2, X25519 secret')
  add('dh3', c.setup.dh3, SECRET, -1, 'DH3, X25519 secret')
  add('ss', c.setup.ss, SECRET, -1, 'ML-KEM-1024 shared secret')
  for (const k of c.chains) {
    if (k.i) { add('x' + k.i, k.x, SECRET, k.i, `X25519 secret ${k.i}`); add('ss' + k.i, k.ss, SECRET, k.i, `ML-KEM-768 shared secret ${k.i}`) }
    add('R' + k.i, k.root, SECRET, k.i, `root key ${k.i}`)
    add('C' + k.i, k.chain, SECRET, k.i, `chain key ${k.i}`)
  }
  add('guess', new Uint8Array(64), SECRET, -1, 'what the attacker computes')
  const data = new Uint8Array(n * 4)
  for (const p of parts) for (let i = p.start; i < p.end; i++) { data[i * 4] = p.bytes[i - p.start]; data[i * 4 + 1] = p.kind; data[i * 4 + 2] = rnd(i) * 255; data[i * 4 + 3] = rnd(i + 5e5) * 255 }
  const which = (i) => { let a = 0, b = parts.length - 1; while (a < b) { const m = (a + b + 1) >> 1; parts[m].start <= i ? a = m : b = m - 1 } return parts[a] }
  return { n, parts, by, data, which, turns: c.chains.length - 1 }
}
