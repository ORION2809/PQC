// Someone who got into the call's media room, as the server's owner could, but
// has no key: what do they see?
import { createHmac } from 'node:crypto'
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { person } from './person.mjs'

const need = createRequire(join(dirname(fileURLToPath(import.meta.url)), '../../app/ui/package.json'))
const LIVEKIT = process.env.NACRE_TEST_LIVEKIT ?? '127.0.0.1:7880'

function ticket(grant) {
  const [key, secret] = (process.env.NACRE_TEST_LIVEKIT_KEYS ?? '').split(':').map((part) => part.trim())
  if (!secret) throw new Error('NACRE_TEST_LIVEKIT_KEYS isn’t set')
  const now = Math.floor(Date.now() / 1000)
  const part = (value) => Buffer.from(JSON.stringify(value)).toString('base64url')
  const body = `${part({ alg: 'HS256', typ: 'JWT' })}.${part({ iss: key, sub: 'the-server', nbf: now - 5, exp: now + 300, video: grant })}`
  return `${body}.${createHmac('sha256', secret).update(body).digest('base64url')}`
}

/** Returns what an outsider could decode, next to how much they received. */
export async function listenIn(profile, picture) {
  const answer = await fetch(`http://${LIVEKIT}/twirp/livekit.RoomService/ListRooms`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', authorization: `Bearer ${ticket({ roomList: true })}` },
    body: '{}',
  })
  const { rooms } = await answer.json()
  const room = rooms.toSorted((a, b) => Number(b.creation_time) - Number(a.creation_time))[0].name
  const spy = await person(profile, '640x480')
  try {
    await spy.page.goto('about:blank')
    await spy.page.addScriptTag({ path: need.resolve('livekit-client').replace(/[^/]+$/, 'livekit-client.umd.js') })
    const token = ticket({ room, roomJoin: true, canSubscribe: true, canPublish: false })
    const got = await spy.page.evaluate(async ([url, token]) => {
      const { Room } = window.LivekitClient
      const room = new Room()
      await room.connect(url, token)
      await new Promise((done) => setTimeout(done, 2500))
      const tracks = [...room.remoteParticipants.values()].flatMap((one) => [...one.trackPublications.values()]).map((one) => one.track).filter(Boolean)
      const shown = new Map(tracks.map((track) => [track, track.attach()]))
      document.body.append(...shown.values())
      // The test camera sends a picture that is nearly all green.
      const green = (video) => {
        const canvas = Object.assign(document.createElement('canvas'), { width: 64, height: 36 })
        const context = canvas.getContext('2d')
        context.drawImage(video, 0, 0, 64, 36)
        const { data } = context.getImageData(0, 0, 64, 36)
        let count = 0
        for (let at = 0; at < data.length; at += 4) if (data[at] < 110 && data[at + 1] > 100 && data[at + 2] < 60 && data[at + 3] > 0) count++
        return +(count / (64 * 36)).toFixed(2)
      }
      await new Promise((done) => setTimeout(done, 5000))
      const found = []
      for (const track of tracks) {
        const stats = await track.receiver.getStats()
        for (const one of stats.values()) if (one.type === 'inbound-rtp') found.push({ kind: one.kind, bytes: one.bytesReceived, framesDecoded: one.framesDecoded ?? null, likeThePicture: one.kind === 'video' ? green(shown.get(track)) : null })
      }
      window.room = room
      return found
    }, [`ws://${LIVEKIT}`, token])
    await spy.page.screenshot({ path: picture, fullPage: true })
    return got
  } finally {
    await spy.app.close()
  }
}
