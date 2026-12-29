import assert from 'node:assert/strict'
import { test } from 'node:test'
import { evenly, sendEvenly, Voices } from '../src/quiet.ts'

const sdp = (...lines) => ['v=0', ...lines, ''].join('\r\n')

test('The other end is said to want packets of one size, no pauses and no loudness', () => {
  const said = sdp(
    'm=audio 9 UDP/TLS/RTP/SAVPF 111 0 109',
    'a=extmap:1 urn:ietf:params:rtp-hdrext:ssrc-audio-level',
    'a=extmap:2/recvonly urn:ietf:params:rtp-hdrext:csrc-audio-level vad=on',
    'a=extmap:4 urn:ietf:params:rtp-hdrext:sdes:mid',
    'a=rtpmap:111 opus/48000/2',
    'a=fmtp:111 minptime=10; useinbandfec=1;usedtx=1;cbr=0',
    'a=rtpmap:0 PCMU/8000',
    'a=rtpmap:109 OPUS/48000/2',
    'm=video 9 UDP/TLS/RTP/SAVPF 96',
    'a=rtpmap:96 VP8/90000',
    'a=fmtp:96 max-fs=12288;usedtx=1',
  )
  const even = sdp(
    'm=audio 9 UDP/TLS/RTP/SAVPF 111 0 109',
    'a=extmap:4 urn:ietf:params:rtp-hdrext:sdes:mid',
    'a=rtpmap:111 opus/48000/2',
    'a=fmtp:111 minptime=10;useinbandfec=1;cbr=1',
    'a=rtpmap:0 PCMU/8000',
    'a=rtpmap:109 OPUS/48000/2',
    'a=fmtp:109 cbr=1',
    'm=video 9 UDP/TLS/RTP/SAVPF 96',
    'a=rtpmap:96 VP8/90000',
    'a=fmtp:96 max-fs=12288;usedtx=1',
  )
  assert.equal(evenly(said), even)
  assert.equal(evenly(even), even)
})

test('Every connection hears it that way', async () => {
  const heard = []
  class Connection { async setRemoteDescription(said) { heard.push(said) } }
  sendEvenly(Connection)
  const connection = new Connection()
  await connection.setRemoteDescription({ type: 'answer', sdp: sdp('a=rtpmap:111 opus/48000/2') })
  await connection.setRemoteDescription({ type: 'rollback' })
  assert.deepEqual(heard, [{ type: 'answer', sdp: sdp('a=rtpmap:111 opus/48000/2', 'a=fmtp:111 cbr=1') }, { type: 'rollback' }])
  sendEvenly(undefined)
})

test('Who speaks is what this device hears', async () => {
  const sound = (audioLevel, type = 'inbound-rtp', kind = 'audio') => ({ getStats: async () => new Map([['a', { type, kind, audioLevel }]]) })
  const voices = new Voices()
  assert.equal(await voices.listen([['ann', sound(0.3)], ['bob', sound(0.001)], ['cat', undefined], ['me', sound(0.2, 'media-source')]], 1000), true)
  assert.deepEqual(['ann', 'bob', 'cat', 'me'].filter((one) => voices.speaks(one, 1000)), ['ann', 'me'])
  // A moment of quiet between two words changes nothing.
  assert.equal(await voices.listen([['ann', sound(0)], ['me', sound(0.2, 'media-source')]], 1300), false)
  assert.equal(await voices.listen([['ann', sound(0)], ['me', { getStats: () => Promise.reject(new Error()) }]], 1700), true)
  assert.equal(voices.speaks('ann', 1700), false)
  assert.equal(voices.speaks('me', 1700), true)
  assert.equal(await voices.listen([], 2000), true)
  assert.equal(voices.speaks('me', 2000), false)
})
