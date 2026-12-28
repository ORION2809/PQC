// The page's copy of the protocol against the app's own vectors (core/vodozemac/src/olm/testdata).
import { readFileSync } from 'node:fs'
import assert from 'node:assert/strict'
import * as O from '../src/olm3.js'
const v = JSON.parse(readFileSync(new URL('../../core/vodozemac/src/olm/testdata/olm_v3_vectors.json', import.meta.url)))
const b64 = (s) => new Uint8Array(Buffer.from(s, 'base64')), raw = (n) => b64(v.messages[n].body), str = (b) => O.text(b)
const acc = v.bob_account, first = O.parseFirst(raw('first'))
const IB = O.curve(Uint8Array.from(acc.diffie_hellman_key)), EB = O.curve(Uint8Array.from(acc.one_time_keys.private_keys['0'])), KB = O.kem1024(b64(acc.one_time_keys.kem_keys['0']))
assert.deepEqual(EB.public, first.EB)
const s = O.respond(IB, EB, KB, first)
assert.equal(str(O.open(s.chain, O.parse(first.inner))), 'first message')
assert.equal(str(O.open(s.chain, O.parse(O.parseFirst(raw('second')).inner))), 'second message')
const a = v.alice_session_after_second.sending_ratchet
assert.deepEqual([...s.root], a.active_ratchet.root_key)
const reply = O.parse(raw('reply')), r1 = O.turnReceive(s.root, O.curve(Uint8Array.from(a.active_ratchet.ratchet_key)), O.kem768(b64(a.kem_key.secret_key)), reply)
assert.equal(str(O.open(r1.chain, reply)), 'the reply')
const b = v.bob_session_after_reply.sending_ratchet, answer = O.parse(raw('answer'))
assert.deepEqual([...r1.root], b.active_ratchet.root_key)
const r2 = O.turnReceive(r1.root, O.curve(Uint8Array.from(b.active_ratchet.ratchet_key)), O.kem768(b64(b.kem_key.secret_key)), answer)
assert.equal(str(O.open(r2.chain, answer)), 'the answer')
// Its own output has the sizes the design gives: an empty first message is 2,951 bytes, a later one 2,365.
const c = O.conversation(['', '', 'x'])
assert.equal(c.first.length, 2951); assert.equal(c.chains[1].wire.length, 2365)
// Re-encoding the app's own first message gives the same bytes back.
assert.deepEqual(O.encodeFirst(first), raw('first'))
// Any changed byte is refused.
for (let i = 0; i < 400; i++) {
  const w = c.chains[1].wire.slice(); w[Math.floor(Math.random() * w.length)] ^= 1 << Math.floor(Math.random() * 8)
  assert.throws(() => { const m = O.parse(w); O.open(O.turnReceive(c.chains[0].root, c.chains[0].T, c.chains[0].K, m).chain, m) })
}
console.log('protocol: every vector of the app matches, sizes 2,951 and 2,365 bytes, 400 changed messages refused,', c.ms.toFixed(1), 'ms for three messages')
