// Olm version 3 as docs/DESIGN.md (sections 4 and 5) and core/vodozemac describe it, in JavaScript.
// It exists so that this page can show real values. It is NOT the app's code, it isn't hardened,
// and nothing should be protected with it. test/protocol.mjs holds it against the app's own test vectors.
import { x25519, ed25519 } from '@noble/curves/ed25519.js'
import { ml_kem768, ml_kem1024 } from '@noble/post-quantum/ml-kem.js'
import { hkdf } from '@noble/hashes/hkdf.js'
import { hmac } from '@noble/hashes/hmac.js'
import { sha256 } from '@noble/hashes/sha2.js'
import { cbc } from '@noble/ciphers/aes.js'

export const PROTOCOL = 'OLM_V3_CURVE25519_SHA-256_ML-KEM-1024_ML-KEM-768'
export const utf8 = (s) => new TextEncoder().encode(s)
export const text = (b) => new TextDecoder().decode(b)
export const join = (...parts) => {
  const list = parts.map((p) => (typeof p === 'string' ? utf8(p) : p))
  const out = new Uint8Array(list.reduce((n, p) => n + p.length, 0))
  let at = 0
  for (const p of list) { out.set(p, at); at += p.length }
  return out
}
export const random = (n) => crypto.getRandomValues(new Uint8Array(n))
export const hash = (...parts) => sha256(join(...parts))
export const same = (a, b) => a.length === b.length && a.every((x, i) => x === b[i])
const derive = (ikm, salt, info, n) => hkdf(sha256, ikm, salt, info, n)

export const curve = (secret = random(32)) => ({ secret, public: x25519.getPublicKey(secret) })
export const kem1024 = (seed = random(64)) => { const k = ml_kem1024.keygen(seed); return { secret: k.secretKey, public: k.publicKey } }
export const kem768 = (seed = random(64)) => { const k = ml_kem768.keygen(seed); return { secret: k.secretKey, public: k.publicKey } }
export const dh = (mine, theirs) => x25519.getSharedSecret(mine.secret, theirs)

// ---- wire format: a version byte, the protobuf subset that Olm uses, and 32 bytes of HMAC
const varint = (n) => { const o = []; while (n > 127) { o.push((n & 127) | 128); n >>>= 7 } o.push(n); return Uint8Array.from(o) }
const field = (tag, bytes) => join(Uint8Array.of(tag), varint(bytes.length), bytes)
export function fields(data) {
  const out = {}
  let at = 0
  const read = () => {
    let v = 0, s = 0
    for (;;) {
      if (at >= data.length || s > 28) throw new Error('decode')
      const b = data[at++]
      v += (b & 127) * 2 ** s
      s += 7
      if (b < 128) return v
    }
  }
  while (at < data.length) {
    const tag = read()
    if ((tag & 7) === 2) {
      const n = read()
      if (at + n > data.length) throw new Error('decode')
      out[tag >> 3] = data.subarray(at, at + n)
      at += n
    } else if ((tag & 7) === 0) out[tag >> 3] = read()
    else throw new Error('decode')
  }
  return out
}
const need = (b, n) => { if (!b || b.length !== n) throw new Error('decode'); return b }
export function parse(data) {
  if (data[0] !== 5 || data.length < 34) throw new Error('decode')
  const f = fields(data.subarray(1, -32))
  return { T: need(f[1], 32), index: f[2] ?? 0, body: f[4], K: need(f[5], 1184), ct: f[6] && need(f[6], 1088), signed: data.subarray(0, -32), mac: data.subarray(-32) }
}
export function parseFirst(data) {
  if (data[0] !== 5) throw new Error('decode')
  const f = fields(data.subarray(1))
  return { EB: need(f[1], 32), EA: need(f[2], 32), IA: need(f[3], 32), inner: f[4], ct: need(f[5], 1568) }
}
export const encodeFirst = (m) => join(Uint8Array.of(5), field(0x0a, m.EB), field(0x12, m.EA), field(0x1a, m.IA), field(0x22, m.inner), field(0x2a, m.ct))

// ---- one chain: message keys, then AES-256-CBC with HMAC-SHA-256
export const step = (chain) => hmac(sha256, chain, Uint8Array.of(2))
export const messageKey = (chain) => hmac(sha256, chain, Uint8Array.of(1))
const cipherKeys = (key) => { const k = derive(key, new Uint8Array(32), utf8('OLM_KEYS'), 80); return { aes: k.subarray(0, 32), mac: k.subarray(32, 64), iv: k.subarray(64) } }
export function seal(chain, index, header, plain) {
  const k = cipherKeys(messageKey(chain))
  const body = cbc(k.aes, k.iv).encrypt(plain)
  const signed = join(Uint8Array.of(5), field(0x0a, header.T), Uint8Array.of(0x10), varint(index), field(0x22, body), field(0x2a, header.K), header.ct ? field(0x32, header.ct) : new Uint8Array())
  return join(signed, hmac(sha256, k.mac, signed))
}
export function open(chain, message) {
  if (message.index > 2000) throw new Error('decode')
  for (let i = 0; i < message.index; i++) chain = step(chain)
  const k = cipherKeys(messageKey(chain))
  if (!same(hmac(sha256, k.mac, message.signed), message.mac)) throw new Error('mac')
  return cbc(k.aes, k.iv).decrypt(message.body)
}

// ---- section 4: session setup
export const setupTranscript = (p) => hash(PROTOCOL, '_SETUP', p.IA, p.IB, p.EA, p.EB, p.KB, p.ct)
export const setupInput = (dh1, dh2, dh3, ss) => join(new Uint8Array(32).fill(255), dh1, dh2, dh3, ss)
export function mix(dh1, dh2, dh3, ss, T) {
  const out = derive(setupInput(dh1, dh2, dh3, ss), new Uint8Array(32), join(PROTOCOL, '_ROOT', T), 64)
  return { root: out.slice(0, 32), chain: out.slice(32) }
}
export function initiate(IA, EA, bundle, coins = random(32)) {
  const { cipherText: ct, sharedSecret: ss } = ml_kem1024.encapsulate(bundle.KB, coins)
  const dh1 = dh(IA, bundle.EB), dh2 = dh(EA, bundle.IB), dh3 = dh(EA, bundle.EB)
  const T = setupTranscript({ IA: IA.public, IB: bundle.IB, EA: EA.public, EB: bundle.EB, KB: bundle.KB, ct })
  return { ct, ss, dh1, dh2, dh3, T, ...mix(dh1, dh2, dh3, ss, T) }
}
export function respond(IB, EB, KB, first) {
  const ss = ml_kem1024.decapsulate(first.ct, KB.secret)
  const dh1 = dh(EB, first.IA), dh2 = dh(IB, first.EA), dh3 = dh(EB, first.EA)
  const T = setupTranscript({ IA: first.IA, IB: IB.public, EA: first.EA, EB: EB.public, KB: KB.public, ct: first.ct })
  return { ss, dh1, dh2, dh3, T, ...mix(dh1, dh2, dh3, ss, T) }
}

// ---- section 5: one change of direction
const turn = (root, secretDh, ss, H) => { const o = derive(join(secretDh, ss), root, join(PROTOCOL, '_RATCHET', H), 64); return { root: o.slice(0, 32), chain: o.slice(32) } }
const stepHash = (Tp, T, Kp, ct, K) => hash(PROTOCOL, '_STEP', Tp, T, Kp, ct, K)
export function turnSend(root, theirT, theirK, T = curve(), K = kem768(), coins = random(32)) {
  const { cipherText: ct, sharedSecret: ss } = ml_kem768.encapsulate(theirK, coins)
  const x = dh(T, theirT), H = stepHash(theirT, T.public, theirK, ct, K.public)
  return { T, K, ct, ss, x, H, ...turn(root, x, ss, H) }
}
export function turnReceive(root, T, K, message) {
  const ss = ml_kem768.decapsulate(message.ct, K.secret)
  const x = dh(T, message.T), H = stepHash(T.public, message.T, K.public, message.ct, message.K)
  return { ss, x, H, ...turn(root, x, ss, H) }
}

// Two devices, a first message and `turns` changes of direction. Everything on the page is drawn from this.
export function conversation(lines) {
  const at = performance.now()
  const IA = curve(), EA = curve(), IB = curve(), EB = curve(), KB = kem1024()
  const bundle = { IB: IB.public, EB: EB.public, KB: KB.public }
  const setup = initiate(IA, EA, bundle)
  let T = curve(), K = kem768()
  const inner = seal(setup.chain, 0, { T: T.public, K: K.public }, utf8(lines[0]))
  const wire = encodeFirst({ EB: EB.public, EA: EA.public, IA: IA.public, inner, ct: setup.ct })
  const got = parseFirst(wire), theirs = respond(IB, EB, KB, got)
  if (!same(theirs.root, setup.root)) throw new Error('the two sides disagree')
  const plain = text(open(theirs.chain, parse(got.inner)))
  const chains = [{ i: 0, T, K, root: setup.root, chain: setup.chain, wire, line: plain }]
  let root = setup.root
  for (let i = 1; i < lines.length; i++) {
    const s = turnSend(root, T.public, K.public)
    const w = seal(s.chain, 0, { T: s.T.public, K: s.K.public, ct: s.ct }, utf8(lines[i]))
    const m = parse(w), r = turnReceive(root, T, K, m)
    if (!same(r.root, s.root)) throw new Error('the two sides disagree')
    chains.push({ i, T: s.T, K: s.K, ct: s.ct, ss: s.ss, x: s.x, H: s.H, root: s.root, chain: s.chain, wire: w, line: text(open(r.chain, m)) })
    root = s.root; T = s.T; K = s.K
  }
  return { IA, EA, IB, EB, KB, setup, first: wire, chains, ms: performance.now() - at }
}

// Megolm, which encrypts what people write: one 128-byte ratchet for each sender. As Matrix specifies it, unchanged.
export function group() {
  const sign = ed25519.utils.randomSecretKey(), parts = random(128); let index = 0
  return {
    id: ed25519.getPublicKey(sign), parts,
    encrypt(plain) {
      const k = derive(parts, new Uint8Array(32), utf8('MEGOLM_KEYS'), 80), body = cbc(k.subarray(0, 32), k.subarray(64)).encrypt(plain)
      const m = join(Uint8Array.of(3, 8), varint(index), field(0x12, body)), sealed = join(m, hmac(sha256, k.subarray(32, 64), m).subarray(0, 8))
      return join(sealed, ed25519.sign(sealed, sign))
    },
  }
}
