import assert from 'node:assert/strict'
import { registerHooks } from 'node:module'
import { test } from 'node:test'

// As the bundler does it.
registerHooks({ resolve: (name, context, next) => next(name === './frames' ? './frames.ts' : name, context) })
const wait = (ms) => new Promise((done) => setTimeout(done, ms))
const said = []
globalThis.self = globalThis
globalThis.onmessage = null
globalThis.postMessage = (message) => said.push(structuredClone(message))
globalThis.RTCEncodedAudioFrame = class {}
await import('../src/media-worker.ts')

const post = async (kind, data) => {
  globalThis.onmessage({ data: { kind, data } })
  await wait(10)
}
const key = (fill) => crypto.subtle.importKey('raw', new Uint8Array(32).fill(fill), 'HKDF', false, ['deriveBits', 'deriveKey'])
let time = 1000
const frame = (text, stream) => ({ data: new TextEncoder().encode(`T${text}`).buffer, timestamp: (time += 960), getMetadata: () => ({ synchronizationSource: stream }) })
const copy = (one) => ({ ...one, data: one.data.slice(0) })

/** One line of the media server: what goes in, and what is heard. */
async function line(person, track, kind = 'decode') {
  const [there, back] = [new TransformStream(), new TransformStream()]
  const heard = []
  const read = async (reader) => {
    for (let next; !(next = await reader.read()).done;) heard.push(next.value)
  }
  void read(back.readable.getReader())
  await post(kind, { participantIdentity: person, trackId: track, readableStream: there.readable, writableStream: back.writable, encrypted: true })
  const writer = there.writable.getWriter()
  return {
    async play(one) {
      heard.length = 0
      await writer.write(copy(one))
      await wait(30)
      return kind === 'encode' ? heard[0] : heard.map((one) => new TextDecoder().decode(new Uint8Array(one.data).slice(1))).join()
    },
  }
}

await post('init', { loglevel: 5, keyProviderOptions: { sharedKey: false, keySize: 256, keyringSize: 16, ratchetWindowSize: 0, failureTolerance: -1, ratchetSalt: 'LKFrameEncryptionKey' } })
await post('enable', { enabled: true, local: true, participantIdentity: 'x' })
for (const [at, person] of ['ben', 'carol', 'dora'].entries()) await post('setKey', { participantIdentity: person, key: await key(at + 1), keyIndex: 1, updateCurrentKeyIndex: true })
const sends = Object.fromEntries(await Promise.all(['ben', 'carol', 'dora'].map(async (person) => [person, await line(person, `${person} sends`, 'encode')])))
let stream = 0
const says = (person, text) => sends[person].play(frame(text, 70 + stream++))

test('What one person says never plays on the line of another, whatever the server calls them', async () => {
  const [ben, carol] = [await line('ben', 'same'), await line('carol', 'same')]
  assert.equal(await carol.play(await says('carol', 'one')), 'one')
  assert.equal(await ben.play(await says('carol', 'two')), '')
  for (const person of ['ben', 'carol']) {
    await post('setEncrypted', { participantIdentity: person, trackId: 'same', encrypted: true })
    assert.equal(await ben.play(await says('carol', 'three')), '')
  }
  assert.equal(await ben.play(await says('ben', 'four')), 'four')
  // Nobody can say which of the two lines is Dora's now.
  await post('updateCodec', { participantIdentity: 'dora', trackId: 'next', previousTrackId: 'same', encrypted: true })
  assert.equal(await ben.play(await says('dora', 'five')), '')
  assert.equal(await carol.play(await says('dora', 'six')), '')
})

test('A line that is used again carries the next person', async () => {
  const first = await line('ben', 'used')
  assert.equal(await first.play(await says('ben', 'one')), 'one')
  await post('removeTransform', { participantIdentity: 'ben', trackId: 'used' })
  await post('updateCodec', { participantIdentity: 'dora', trackId: 'again', previousTrackId: 'used', encrypted: true })
  await post('setEncrypted', { participantIdentity: 'dora', trackId: 'again', encrypted: true })
  assert.equal(await first.play(await says('dora', 'two')), 'two')
  assert.equal(await first.play(await says('ben', 'three')), '')
})

test('Two lines of one person don’t carry the next person under the first one’s name', async () => {
  const [first, second] = [await line('ben', 'twice'), await line('ben', 'twice')]
  assert.equal(await second.play(await says('ben', 'one')), 'one')
  await post('updateCodec', { participantIdentity: 'carol', trackId: 'new', previousTrackId: 'twice', encrypted: true })
  await post('setEncrypted', { participantIdentity: 'carol', trackId: 'new', encrypted: true })
  assert.equal(await second.play(await says('carol', 'two')), '')
  await post('setEncrypted', { participantIdentity: 'ben', trackId: 'twice', encrypted: true })
  assert.equal(await second.play(await says('carol', 'three')), '')
  assert.equal(await first.play(await says('carol', 'four')), '')
  assert.equal(await second.play(await says('ben', 'five')), 'five')
})

test('A line that stays silent gives its new name to no other one', async () => {
  const [first] = [await line('ben', 'a'), await line('carol', 'a')]
  // The page thinks that it's “b” from now on.
  await post('updateCodec', { participantIdentity: 'dora', trackId: 'b', previousTrackId: 'a', encrypted: true })
  const other = await line('ben', 'b')
  await post('updateCodec', { participantIdentity: 'dora', trackId: 'c', previousTrackId: 'b', encrypted: true })
  assert.equal(await other.play(await says('dora', 'one')), '')
  assert.equal(await first.play(await says('dora', 'two')), '')
  assert.equal(await other.play(await says('ben', 'three')), 'three')
})

test('The server gets nothing closed with the key of this device that it chose itself', async () => {
  const before = said.length
  for (const kind of ['encryptDataRequest', 'decryptDataRequest']) await post(kind, { uuid: 'a', payload: new Uint8Array(8), participantIdentity: 'ben', iv: new Uint8Array(12), keyIndex: 1 })
  assert.deepEqual(said.slice(before), [])
})

test('What was heard doesn’t play again after a new connection', async () => {
  const [before, one, two] = [await line('ben', 'before'), await says('ben', 'one'), await says('ben', 'two')]
  assert.equal(await before.play(one), 'one')
  await post('heard')
  const { data } = said.findLast(({ kind }) => kind === 'heard')
  await post('heard before', new Map())
  assert.equal(await before.play(one), 'one', 'a worker that knows nothing')
  await post('heard before', data)
  const after = await line('ben', 'after')
  assert.equal(await after.play(one), '')
  assert.equal(await after.play(two), 'two')
})

test('a frame without its time stays here, or all of them had one number', async () => {
  const whole = frame('hi', 7)
  assert.ok(await sends.ben.play(whole))
  for (const without of [{ timestamp: undefined }, { timestamp: NaN }]) {
    assert.equal(await sends.ben.play({ ...frame('hi', 7), ...without }), undefined)
  }
  assert.ok(await sends.ben.play(frame('hi', 7)))
})
