// Someone who got into the call's media room, as the server's owner could, but
// has no key: what do they see?
import { createHmac } from 'node:crypto'
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { person } from './person.mjs'

const need = createRequire(join(dirname(fileURLToPath(import.meta.url)), '../../app/ui/package.json'))
/** Where the media server listens, and where the test may look after rooms. */
const LIVEKIT = process.env.NACRE_TEST_LIVEKIT ?? 'ws://127.0.0.1:7880'
const ROOMS = process.env.NACRE_TEST_LIVEKIT_ROOMS ?? 'http://127.0.0.1:7880'

export function ticket(grant, who = 'the-server') {
  const [key, secret] = (process.env.NACRE_TEST_LIVEKIT_KEYS ?? '').split(':').map((part) => part.trim())
  if (!secret) throw new Error('NACRE_TEST_LIVEKIT_KEYS isn’t set')
  const now = Math.floor(Date.now() / 1000)
  const part = (value) => Buffer.from(JSON.stringify(value)).toString('base64url')
  const body = `${part({ alg: 'HS256', typ: 'JWT' })}.${part({ iss: key, sub: who, nbf: now - 5, exp: now + 300, video: grant })}`
  return `${body}.${createHmac('sha256', secret).update(body).digest('base64url')}`
}

export async function newestRoom() {
  const answer = await fetch(`${ROOMS}/twirp/livekit.RoomService/ListRooms`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', authorization: `Bearer ${ticket({ roomList: true })}` },
    body: '{}',
  })
  const { rooms } = await answer.json()
  return rooms.toSorted((a, b) => Number(b.creation_time) - Number(a.creation_time))[0].name
}

const about = async (who, method, body) => (await fetch(`${ROOMS}/twirp/livekit.RoomService/${method}`, {
  method: 'POST',
  headers: { 'content-type': 'application/json', authorization: `Bearer ${ticket({ roomAdmin: true, room: body.room })}` },
  body: JSON.stringify({ identity: who, ...body }),
})).json()
/** What a media server could do: take away what someone sends. Gives what breaks their line, after which they may send again. */
export async function takeAway(who) {
  const room = await newestRoom()
  await about(who, 'UpdateParticipant', { room, permission: { can_subscribe: true, can_publish: false } })
  return async () => {
    await about(who, 'UpdateParticipant', { room, permission: { can_subscribe: true, can_publish: true, can_publish_data: true } })
    await about(who, 'RemoveParticipant', { room })
  }
}

/** What a media server could do: tell the app of someone who muted themselves to send again. */
export async function switchOn(who) {
  const room = await newestRoom()
  const ask = (method, body) => about(who, method, { room, ...body })
  const { tracks } = await ask('GetParticipant')
  // On a slow phone the news that something is off can arrive at that very moment, so it tries a few times.
  return Promise.all(tracks.map(async ({ sid }) => {
    for (let time = 0; time < 5; time++, await new Promise((done) => setTimeout(done, 400))) {
      if ((await ask('MutePublishedTrack', { track_sid: sid, muted: false })).track?.muted === false) return true
    }
    return false
  }))
}

async function visitor(profile) {
  const spy = await person(profile, '640x480')
  await spy.page.goto('about:blank')
  await spy.page.addScriptTag({ path: need.resolve('livekit-client').replace(/[^/]+$/, 'livekit-client.umd.js') })
  return spy
}

/**
 * What a media server could do: send a red picture and a tone, without encryption, under any name.
 * Runs `watch` while they are being sent.
 */
export async function speakAs(profile, who, watch) {
  const room = await newestRoom()
  const spy = await visitor(profile)
  try {
    const sent = await spy.page.evaluate(async ([url, token]) => {
      const { Room } = window.LivekitClient
      const room = (window.room = new Room())
      await room.connect(url, token)
      const canvas = Object.assign(document.createElement('canvas'), { width: 640, height: 360 })
      const context = canvas.getContext('2d')
      setInterval(() => { context.fillStyle = Date.now() % 400 < 200 ? '#f00' : '#e00000'; context.fillRect(0, 0, 640, 360) }, 40)
      const audio = new AudioContext()
      const [tone, out] = [audio.createOscillator(), audio.createMediaStreamDestination()]
      tone.connect(out)
      tone.start()
      // On a busy machine the connection is sometimes rebuilt while a track goes out, and livekit-client
      // cancels the publication. The server's double would then prove nothing, so it tries again.
      const publish = async (track, options) => {
        for (let tries = 1; ; tries++) {
          try {
            if (room.state === 'disconnected') await room.connect(url, token)
            return await room.localParticipant.publishTrack(track, options)
          } catch (error) {
            if (tries >= 4) throw error
            await new Promise((done) => setTimeout(done, 1000 * tries))
          }
        }
      }
      await publish(canvas.captureStream(25).getVideoTracks()[0], { source: 'camera', simulcast: false })
      await publish(out.stream.getAudioTracks()[0], { source: 'microphone' })
      return room.localParticipant.trackPublications.size
    }, [LIVEKIT, ticket({ room, roomJoin: true, canSubscribe: true, canPublish: true }, who)])
    return { sent, seen: await watch() }
  } finally {
    await spy.app.close()
  }
}

/** Returns what an outsider could decode, next to how much they received. */
export async function listenIn(profile, picture) {
  const room = await newestRoom()
  const spy = await visitor(profile)
  try {
    const token = ticket({ room, roomJoin: true, canSubscribe: true, canPublish: false })
    const got = await spy.page.evaluate(async ([url, token]) => {
      const { Room } = window.LivekitClient
      const room = new Room()
      await room.connect(url, token)
      await new Promise((done) => setTimeout(done, 2500))
      const all = () => [...room.remoteParticipants.values()].flatMap((one) => [...one.trackPublications.values()]).map((one) => one.track).filter(Boolean)
      // A slow phone takes a while to send its picture.
      for (const end = Date.now() + 60_000; Date.now() < end && all().filter((one) => one.kind === 'video').length < 2;) await new Promise((done) => setTimeout(done, 500))
      const tracks = all()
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
      const received = async (track) => [...(await track.receiver.getStats()).values()].find((one) => one.type === 'inbound-rtp')?.bytesReceived ?? 0
      // The most that any moment looked like it, not only the last one.
      const most = new Map()
      const glance = () => { for (const [track, one] of shown) if (track.kind === 'video' && one.videoWidth) most.set(track, Math.max(most.get(track) ?? 0, green(one))) }
      const glances = setInterval(glance, 40)
      // How large the packets of the sound are.
      const sizes = new Map(tracks.filter((one) => one.kind === 'audio').map((track) => [track, new Set()]))
      const last = new Map()
      for (const end = Date.now() + 5000; Date.now() < end; await new Promise((done) => setTimeout(done, 60))) {
        for (const [track, all] of sizes) {
          const now = [...(await track.receiver.getStats()).values()].find((one) => one.type === 'inbound-rtp')
          const before = last.get(track)
          if (now) last.set(track, now)
          if (before && now?.packetsReceived > before.packetsReceived) all.add(Math.round((now.bytesReceived - before.bytesReceived) / (now.packetsReceived - before.packetsReceived)))
        }
      }
      for (const end = Date.now() + 40_000; Date.now() < end && (await Promise.all(tracks.filter((one) => one.kind === 'video').map(received))).some((bytes) => bytes <= 20_000);) await new Promise((done) => setTimeout(done, 500))
      const found = []
      for (const track of tracks) {
        const stats = await track.receiver.getStats()
        for (const one of stats.values()) if (one.type === 'inbound-rtp') found.push({ kind: one.kind, bytes: one.bytesReceived, framesDecoded: one.framesDecoded ?? null, likeThePicture: one.kind === 'video' ? (most.get(track) ?? 0) : null, ...(sizes.has(track) && { packetSizes: [...sizes.get(track)] }) })
      }
      clearInterval(glances)
      window.room = room
      return found
    }, [LIVEKIT, token])
    await spy.page.screenshot({ path: picture, fullPage: true })
    return got
  } finally {
    await spy.app.close()
  }
}
