/** The media side of a call. The engine makes and exchanges the keys; LiveKit carries what they encrypt. */
import {
  BaseKeyProvider,
  ConnectionQuality,
  DisconnectReason,
  isE2EESupported,
  type Participant,
  Room,
  RoomEvent,
  Track,
  VideoPresets,
} from 'livekit-client'
import E2EEWorker from 'livekit-client/e2ee-worker?worker'
import { listen, run } from './engine'
import { attempt, say, Store } from './store'
import { shortName } from './format'
import type { RoomInfo, RoomSummary } from './types'

export type Seat = {
  identity: string
  user: string
  me: boolean
  speaking: boolean
  muted: boolean
  camera: Track | null
  screen: Track | null
  weak: boolean
  /** The keys fit and what arrives can be opened. */
  open: boolean
}
export type Call = {
  room: string
  name: string
  avatar: string | null
  direct: boolean
  contact: string | null
  /** Names of the people in the chat. */
  names: Record<string, string>
  call: string
  status: 'connecting' | 'waiting' | 'on' | 'reconnecting'
  since: number | null
  mic: boolean
  camera: boolean
  screen: boolean
  seats: Seat[]
  small: boolean
}

export const call = new Store<Call | null>(null)
export const inCall = () => call.get() !== null

/** Each device has a key of its own for what it sends. */
class Keys extends BaseKeyProvider {
  constructor() {
    // 256 bits, because a quantum computer could halve the strength of a key.
    // No ratcheting by the media layer: new keys only come from the engine.
    super({ sharedKey: false, keySize: 256, keyringSize: 16, ratchetWindowSize: 0, failureTolerance: -1 })
  }
  async set(identity: string, index: number, key: string) {
    const bytes = Uint8Array.from(atob(key), (letter) => letter.charCodeAt(0))
    const material = await crypto.subtle.importKey('raw', bytes, 'HKDF', false, ['deriveBits', 'deriveKey'])
    bytes.fill(0)
    this.onSetEncryptionKey(material, identity, index)
  }
}

type Key = { call: string; identity: string; index: number; key: string }
let live: { room: Room; keys: Keys; worker: Worker; undecodable: Set<string> } | null = null
/** Keys can arrive before the connection stands. */
let early: Key[] = []

listen('calls.key', (key: Key) => {
  if (live && call.get()?.call === key.call) void live.keys.set(key.identity, key.index, key.key)
  else early = [...early.slice(-63), key]
})
listen('calls.members', ({ room, call: running }: { room: string; call: string | null }) => {
  const now = call.get()
  // Two people started at the same moment. Everyone goes to the older call.
  if (now && now.room === room && running && running !== now.call && now.status !== 'connecting') {
    void joinCall({ ...now, id: now.room }, now.camera)
  }
})
listen('calls.declined', ({ room }: { room: string }) => {
  const now = call.get()
  if (now?.room === room && now.direct && now.seats.length < 2) {
    say(`${now.name} declined.`)
    void leaveCall()
  }
})
listen('app.state', ({ phase }: { phase: string }) => {
  if (phase === 'locked' || phase === 'signed_out') void hangUp()
})

const userOf = (identity: string) => identity.split('|')[0]

function seat(participant: Participant): Seat {
  const track = (source: Track.Source) => {
    const publication = participant.getTrackPublication(source)
    return publication?.track && !publication.isMuted ? publication.track : null
  }
  return {
    identity: participant.identity,
    user: userOf(participant.identity),
    me: participant.isLocal,
    speaking: participant.isSpeaking,
    muted: !participant.isMicrophoneEnabled,
    camera: track(Track.Source.Camera),
    screen: track(Track.Source.ScreenShare),
    weak: participant.connectionQuality === ConnectionQuality.Poor || participant.connectionQuality === ConnectionQuality.Lost,
    open: participant.isLocal || (participant.isEncrypted && !live?.undecodable.has(participant.identity)),
  }
}

function look() {
  const room = live?.room
  if (!room) return
  call.set((now) => {
    if (!now) return now
    const seats = [room.localParticipant, ...room.remoteParticipants.values()].map(seat)
    const status = room.state === 'reconnecting' || room.state === 'signalReconnecting' ? 'reconnecting' : room.state !== 'connected' ? now.status : seats.length > 1 ? 'on' : 'waiting'
    return {
      ...now,
      seats,
      status,
      since: now.since ?? (seats.length > 1 ? Date.now() : null),
      mic: room.localParticipant.isMicrophoneEnabled,
      camera: room.localParticipant.isCameraEnabled,
      screen: room.localParticipant.isScreenShareEnabled,
    }
  })
}

type Chat = Pick<RoomSummary, 'id' | 'name' | 'avatar' | 'direct' | 'contact'>

export async function joinCall(chat: Chat, video: boolean) {
  if (!isE2EESupported()) {
    throw { code: 'no_media_encryption', message: 'This system can’t encrypt calls, so Nacre doesn’t start one. Update it and try again.' }
  }
  if (call.get()) await leaveCall()
  early = []
  call.set({ room: chat.id, name: chat.name, avatar: chat.avatar, direct: chat.direct, contact: chat.contact, names: {}, call: '', status: 'connecting', since: null, mic: false, camera: false, screen: false, seats: [], small: false })
  try {
    const ticket = await run<{ call: string; url: string; token: string; identity: string; index: number; key: string }>('calls.join', { room: chat.id, video })
    const keys = new Keys()
    const worker = new E2EEWorker()
    const room = new Room({
      encryption: { keyProvider: keys, worker },
      adaptiveStream: true,
      dynacast: true,
      videoCaptureDefaults: { resolution: VideoPresets.h720.resolution },
      audioCaptureDefaults: { echoCancellation: true, noiseSuppression: true, autoGainControl: true },
      publishDefaults: { simulcast: true, red: true, dtx: true },
      disconnectOnPageLeave: true,
    })
    live = { room, keys, worker, undecodable: new Set() }
    call.set((now) => now && { ...now, call: ticket.call })
    void run<RoomInfo>('rooms.info', { room: chat.id }).then(({ people }) => {
      const names = Object.fromEntries(people.map((person) => [person.user_id, person.name ?? shortName(person.user_id)]))
      call.set((now) => now && { ...now, names })
    }, () => {})
    await keys.set(ticket.identity, ticket.index, ticket.key)
    for (const key of early.filter((one) => one.call === ticket.call)) await keys.set(key.identity, key.index, key.key)
    early = []

    const changes = [
      RoomEvent.Connected, RoomEvent.Reconnected, RoomEvent.Reconnecting, RoomEvent.SignalReconnecting,
      RoomEvent.ParticipantConnected, RoomEvent.ParticipantDisconnected, RoomEvent.TrackSubscribed, RoomEvent.TrackUnsubscribed,
      RoomEvent.TrackMuted, RoomEvent.TrackUnmuted, RoomEvent.LocalTrackPublished, RoomEvent.LocalTrackUnpublished,
      RoomEvent.ActiveSpeakersChanged, RoomEvent.ConnectionQualityChanged, RoomEvent.ParticipantEncryptionStatusChanged,
    ] as const
    changes.forEach((event) => room.on(event, look))
    // A call between two people is over when one of them leaves.
    room.on(RoomEvent.ParticipantDisconnected, () => {
      if (chat.direct && room.remoteParticipants.size === 0) {
        say('The call ended.')
        void leaveCall()
      }
    })
    room.on(RoomEvent.TrackSubscribed, (track) => {
      if (track.kind === Track.Kind.Audio) document.body.append(Object.assign(track.attach(), { hidden: true }))
    })
    room.on(RoomEvent.TrackUnsubscribed, (track) => track.detach().forEach((element) => element.remove()))
    room.on(RoomEvent.EncryptionError, (error, participant) => {
      console.warn('A frame couldn’t be opened', participant?.identity, error.message)
      if (participant && !participant.isLocal) {
        live?.undecodable.add(participant.identity)
        // A new key may still be on its way. Look again a little later.
        setTimeout(() => { live?.undecodable.delete(participant.identity); look() }, 3000)
        look()
      }
    })
    room.on(RoomEvent.Disconnected, (reason) => {
      if (live?.room !== room) return
      if (reason !== DisconnectReason.CLIENT_INITIATED) say('The call was cut off.', 'error')
      void leaveCall()
    })

    // Nothing is sent before encryption is on.
    await room.setE2EEEnabled(true)
    await room.connect(ticket.url, ticket.token)
    look()
    await attempt(room.localParticipant.setMicrophoneEnabled(true).catch(() => {
      throw { message: 'Allow the microphone, so that the others can hear you.' }
    }))
    if (video) await setCamera(true)
    look()
  } catch (error) {
    await hangUp()
    await run('calls.leave').catch(() => {})
    throw error
  }
}

async function hangUp() {
  const old = live
  live = null
  call.set(null)
  if (old) {
    await old.room.disconnect().catch(() => {})
    old.worker.terminate()
  }
}

export async function leaveCall() {
  await hangUp()
  await run('calls.leave').catch(() => {})
}

export async function setMic(on: boolean) {
  await attempt(live!.room.localParticipant.setMicrophoneEnabled(on).catch(() => {
    throw { message: 'Allow the microphone for Nacre in your system’s settings.' }
  }))
  look()
}

export async function setCamera(on: boolean) {
  await attempt(live!.room.localParticipant.setCameraEnabled(on).catch(() => {
    throw { message: 'Allow the camera for Nacre in your system’s settings.' }
  }))
  look()
}

export async function setScreen(on: boolean) {
  // Closing the system's picker isn't a mistake.
  await live!.room.localParticipant.setScreenShareEnabled(on, { audio: true }).catch(() => {})
  look()
}

export const canShareScreen = Boolean(navigator.mediaDevices?.getDisplayMedia) && !/Android|iPhone|iPad/.test(navigator.userAgent)

export async function flipCamera() {
  const camera = live?.room.localParticipant.getTrackPublication(Track.Source.Camera)?.videoTrack
  if (!camera) return
  const back = camera.mediaStreamTrack.getSettings().facingMode === 'user'
  await attempt(camera.restartTrack({ facingMode: back ? 'environment' : 'user' }))
}

export const devices = (kind: MediaDeviceKind) => Room.getLocalDevices(kind, false).catch(() => [] as MediaDeviceInfo[])
export const chosen = (kind: MediaDeviceKind) => live?.room.getActiveDevice(kind)
export const choose = (kind: MediaDeviceKind, id: string) => attempt(live!.room.switchActiveDevice(kind, id))
