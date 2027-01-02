/** The media side of a call. The engine makes and exchanges the keys; LiveKit carries what they encrypt. */
import {
  BaseKeyProvider,
  ConnectionState,
  ConnectionQuality,
  DisconnectReason,
  isE2EESupported,
  KeyProviderEvent,
  LocalAudioTrack, LocalTrack, LocalTrackPublication,
  type Participant,
  ParticipantEvent,
  type RemoteParticipant,
  RemoteAudioTrack, RemoteTrack, type RemoteTrackPublication,
  RemoteVideoTrack,
  Room,
  RoomEvent,
  Track,
  TrackEvent as Says,
  VideoPresets,
} from 'livekit-client'
import MediaWorker from './media-worker?worker'
import { code, inApp, listen, run, words } from './engine'
import { hush, whyNot } from './media'
import { whoStays } from './stays'
import { app, attempt, identities, kept, ringing, say, Store, rooms } from './store'
import { shortName } from './format'
import { beside, type Key, older, userOf, withKey } from './keys'
import { twins } from './names'
import { askNobodyElse, sendEvenly, Voices } from './quiet'
import { headsetAllowed, headsetWaited, inView, LINUX } from './system'
import type { Ringing, RoomInfo, RoomSummary } from './types'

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
  /** The chat says that this device is in the call, and gets everybody's key. But it isn't connected, or the media
   *  server doesn't say so. */
  away?: boolean
  /** They share their screen. The picture itself can still be on its way. */
  shares?: boolean
  /** Whoever is there isn't the person whom this user knows by that name, as far as anyone can tell. Nothing of theirs plays. */
  other?: boolean
}
export type Call = {
  room: string
  name: string
  avatar: string | null
  direct: boolean
  contact: string | null
  /** Names of the people in the chat. */
  names: Record<string, string>
  /** This device rings the other one. Whoever answers doesn't hear the calling tone. */
  calls: boolean
  /** No device of theirs could be told of it. */
  nowhere?: boolean
  /** On an Android phone: whether its speaker is on. Nothing where there's no choice. */
  loud?: boolean
  /** Sound goes to a headset, and nobody holds the phone at their ear. */
  headset?: boolean
  call: string
  status: 'connecting' | 'waiting' | 'on' | 'reconnecting'
  since: number | null
  mic: boolean
  camera: boolean
  screen: boolean
  seats: Seat[]
  small: boolean
  /** Somebody in the call, or whoever has a device of this person, is connected with one that isn't shown. */
  unseen?: boolean
}

sendEvenly()
askNobodyElse()

export const call = new Store<Call | null>(null)
export const inCall = () => call.get() !== null
// Whoever is called hears the ring, and nobody in the call hears what someone else said before.
// A ring for the call that this device is in is over. Left here, it would count as missed afterwards.
const heard = () => {
  const now = call.get(), rings = ringing.get().filter((ring) => ring.room === now?.room)
  if (!now || !rings.length) return
  ringing.set((all) => all.filter((ring) => ring.room !== now.room))
  // The line of this one broke. For the others the call was over, and they call once more.
  const again = rings.find((ring) => ring.call !== now.call && ring.until > Date.now())
  if (again && now.status === 'reconnecting') void followTo(again, now)
}
/** Whether they were in this call with this device. */
const wasIn = (user: string) => user !== own && known.some((one) => userOf(one.identity) === user)
/** This person's own address. Another device of theirs doesn't fetch them either. */
let own = ''
/** A ring that this person hasn't heard, because they were in a call in that chat. */
let refused: Ringing | null = null
/** Somebody who wasn't in the call, or who calls while the others still are in it, can't fetch this person away from them. */
async function followTo(ring: Ringing, { call: before, direct, contact }: Call) {
  if (direct ? ring.from !== contact : !wasIn(ring.from)) return void (refused = ring)
  while (ring.until > Date.now()) {
    const { others } = direct ? { others: 0 } : await run<{ others: number }>('calls.members', { room: ring.room }).catch(() => ({ others: 1 }))
    const now = call.get()
    if (now?.call !== before || now.status !== 'reconnecting') return
    if (!others) return void attempt(joinCall({ ...now, id: now.room }, wanted.camera, { mic: wanted.mic, rings: false, answers: ring, moves: true }))
    await wait(1000)
  }
}
ringing.subscribe(() => {
  heard()
  if (ringing.get().length) hush()
})
let calling = false
call.subscribe(() => {
  heard()
  if (!calling && inCall()) hush()
  calling = inCall()
})
// A new name of the group, or of somebody in it, shows in a call that goes on.
rooms.subscribe(() => {
  const now = call.get()
  const chat = now && rooms.get()?.find((one) => one.id === now.room)
  if (now && chat && (chat.name !== now.name || chat.avatar !== now.avatar)) call.set({ ...now, name: chat.name, avatar: chat.avatar })
})
let naming = 0
identities.subscribe(() => {
  clearTimeout(naming)
  naming = window.setTimeout(() => { const now = call.get(); if (now) void nameThem(now.room) }, 1000)
})

async function material(bytes: Uint8Array<ArrayBuffer>) {
  const key = await crypto.subtle.importKey('raw', bytes, 'HKDF', false, ['deriveBits', 'deriveKey'])
  bytes.fill(0)
  return key
}

/** Each device has a key of its own for what it sends. */
class Keys extends BaseKeyProvider {
  constructor() {
    // 256 bits, because a quantum computer could halve the strength of a key.
    // No ratcheting by the media layer: new keys only come from the engine.
    super({ sharedKey: false, keySize: 256, keyringSize: 16, ratchetWindowSize: 0, failureTolerance: -1 })
  }
  async set(identity: string, index: number, key: string) {
    this.onSetEncryptionKey(await material(Uint8Array.from(atob(key), (letter) => letter.charCodeAt(0))), identity, index)
  }
  /** The ring of keys can't forget one, so a key that nobody has takes its place. */
  async drop(identity: string, index: number) {
    const key = await material(crypto.getRandomValues(new Uint8Array(32)))
    this.emit(KeyProviderEvent.SetKey, { key, participantIdentity: identity, keyIndex: index }, false)
  }
}

/** Who is in the call, as the chat says. The media server's own word isn't enough. */
let members = new Set<string>()
/** Those of them that aren't connected, for longer than it takes to come in. */
let away = new Set<string>()
/** And those whose security identity isn't the one that this person knows. */
let changed = new Set<string>()
const belongs = (participant: RemoteParticipant) => members.has(participant.identity)

let live: { room: Room; keys: Keys; worker: Worker; voices: Voices; undecodable: Set<string>; rebuilt: boolean; sent: Set<LocalTrack>; broken?: boolean } | null = null
/** The keys of this call. They can arrive before the connection stands, and a new connection needs them again. */
let known: Key[] = []
/** Before that, nobody can say that the call with them is protected: they may be silent, and then nothing fails to open. */
const keyed = (identity: string) => known.some((one) => one.identity === identity && one.call === call.get()?.call)

/** When the key was made that this device sends with. */
let sending = 0
listen('calls.key', (key: Key) => {
  // Word of its own key from before the one that came with the last ticket.
  if (key.made && key.made <= sending) return
  sending = key.made ?? sending
  missing.delete(key.identity)
  // Sent once more, because somebody asked. What goes with the first one goes at its time.
  const again = known.some((one) => one.identity === key.identity && one.call === key.call && one.index === key.index && one.key === key.key)
  if (!again) known = withKey(known, key)
  look()
  if (again) return
  if (live && call.get()?.call === key.call) void live.keys.set(key.identity, key.index, key.key)
  setTimeout(() => retire(key), OVERLAP)
})
async function dropKey(identity: string, index: number) {
  const now = live
  await now?.keys.drop(identity, index)
  now?.worker.postMessage({ kind: 'key is over', data: { participantIdentity: identity, keyIndex: index } })
}
/** The sender uses a new key after a moment, and what was sent before needs a little time to arrive. */
const OVERLAP = 10_000
/** Once someone has a new key, nobody can speak in their name with an older one. */
function retire(newest: Key) {
  // Also when there is one more by now: whoever can bring about one after the other would keep the first alive.
  const all = older(known, newest)
  known = known.filter((one) => !all.includes(one))
  if (live && call.get()?.call === newest.call) for (const { index } of all) void dropKey(newest.identity, index)
}
/** Somebody turned out to be another person than the one whom the user knows. Nothing more is played with their keys. */
function silence(identity: string) {
  const theirs = known.filter((one) => one.identity === identity)
  known = known.filter((one) => one.identity !== identity)
  if (live) for (const { index } of theirs) void dropKey(identity, index)
}
/** Whose key didn't arrive. Messages can get lost, and then we ask for the key again. */
const missing = new Map<string, object>()
async function askFor(identity: string) {
  const now = call.get()?.call
  if (missing.has(identity) || !now) return
  const search = {}
  missing.set(identity, search)
  for (let pause = 1000; ; pause = Math.min(pause * 2, 30_000)) {
    await wait(pause)
    if (missing.get(identity) !== search) return
    if (call.get()?.call !== now || !members.has(identity)) return void missing.delete(identity)
    await run('calls.ask_key', { identity }).catch(() => {})
  }
}

/** Since when the contact isn't in the call any more by the chat. */
let offTheList: number | null = null
type Members = { room: string; call: string | null; members: { identity: string; user: string; fine?: boolean }[] }
listen('calls.members', ({ room, call: running, members: all }: Members) => {
  const now = call.get()
  if (now?.room === room) {
    const had = live && hasCompany(live.room)
    const answered = now.direct && [...members].some((one) => userOf(one) === now.contact)
    members = new Set(all.map((one) => one.identity))
    offTheList = [...members].some((one) => userOf(one) === now.contact) ? null : offTheList ?? performance.now()
    if (answered && !now.since && awaits === turn && ![...members].some((one) => userOf(one) === now.contact)) {
      // They answered, and hung up or gave up while they were still connecting. Nothing rings there any more.
      awaits = null
      if (live) void endWhenAlone(live.room, 3000)
    }
    if (live && had && !now.direct) void leaveWhenLeft(live.room)
    changed = new Set(all.filter((one) => one.fine === false).map((one) => one.identity))
    changed.forEach(silence)
    if (all.some(({ identity }) => !now.names[userOf(identity)])) void nameThem(room)
    look()
  }
  if (now?.room !== room || !running) return
  right = running
  if (!starting) follow(now)
})
/** The call that this device belongs in, as the engine said last. */
let right: string | null = null
/** Two people started at the same moment. Everyone goes to the older call. */
function follow(now: Call) {
  if (!right || right === now.call || now.status === 'connecting') return
  void joinCall({ ...now, id: now.room }, wanted.camera, { mic: wanted.mic, rings: false, into: right, moves: true }).catch((error) => say(words(error), 'error'))
}
type Declined = { room: string; event: string; by: string; me?: boolean }
/** The last word of that kind that came while this device didn't know yet what rings there for its own call. */
let declined: Declined | null = null
listen('calls.declined', hearNo)
function hearNo({ room, event, by, me }: Declined) {
  // The other one called at the same moment, and gave that up to come into this call.
  // Or the one who called says once more that they gave up an earlier ring.
  if (refused?.event === event && (me || by === refused.from)) refused = null
  if (ring && event !== ring) return
  const now = call.get()
  // Somebody else in a chat for two is there only by the server's word.
  if (now?.direct && now.contact && by !== now.contact && !me) return
  // Or it's word of a call that the other one gave up before, while this device calls back.
  if (!ring && now?.status === 'connecting') return void (declined = { room, event, by, me })
  // Their own other device can be in it as well, and nobody has answered yet.
  if (now?.room === room && now.direct && now.seats.every((seat) => seat.me || seat.user !== now.contact)) {
    // The one who called can also have given up, just when we answered.
    // On their second device somebody can press “Decline” just after the first one answered. That one is in the call.
    void run<{ members: { user: string }[] }>('calls.members', { room }).catch(() => ({ members: [] })).then(({ members }) => {
      if (call.get()?.call !== now.call || members.some(({ user }) => user === by)) return
      say(started ? `${now.name} declined.` : 'The call ended.')
      void leaveCall()
    })
  }
}
/** The news can come before the engine has said which ring is this call's. */
let ringsNowhere: string | null = null
const nobodyHearsIt = () => {
  if (ring && ring === ringsNowhere) call.set((now) => (now?.calls && !now.since ? { ...now, calls: false, nowhere: true } : now))
}
listen('calls.rings_nowhere', ({ ring: which }: { ring: string }) => {
  ringsNowhere = which
  nobodyHearsIt()
})
listen('calls.cut_off', ({ call: cut }: { call: string }) => {
  if (call.get()?.call === cut) say('Nacre can’t reach the chat, so nobody can hear you until it can.', 'error')
})
listen('calls.removed', ({ room }: { room: string }) => {
  if (call.get()?.room !== room) return
  say('The call ended: you aren’t in this chat any more.')
  void leaveCall()
})
listen('app.state', ({ phase }: { phase: string }) => {
  if (['locked', 'signed_out', 'needs_password'].includes(phase)) void hangUp()
})
/** The engine ends the call by itself, for example before it signs out. Nobody should be heard until that's done. */
listen('calls.left', ({ call: left }: { call: string }) => {
  if (call.get()?.call === left) void hangUp()
})

function seat(participant: Participant): Seat {
  const track = (source: Track.Source) => {
    const publication = participant.getTrackPublication(source)
    // The others read from LiveKit that the system has taken it, and see nobody there.
    const gone = publication?.isMuted || (publication instanceof LocalTrackPublication && publication.isUpstreamPaused)
    return publication?.track && !gone ? publication.track : null
  }
  return {
    identity: participant.identity,
    user: userOf(participant.identity),
    me: participant.isLocal,
    speaking: live?.voices.speaks(participant.identity) ?? false,
    muted: participant.isLocal && live ? !isHeard(live.room) || Boolean(live.room.localParticipant.getTrackPublication(Track.Source.Microphone)?.isUpstreamPaused) : !participant.isMicrophoneEnabled,
    camera: track(Track.Source.Camera),
    screen: track(Track.Source.ScreenShare),
    shares: Boolean(participant.getTrackPublication(Track.Source.ScreenShare)),
    weak: participant.connectionQuality === ConnectionQuality.Poor || participant.connectionQuality === ConnectionQuality.Lost,
    other: changed.has(participant.identity),
    open: participant.isLocal || (keyed(participant.identity) && [...participant.trackPublications.values()].every((one) => one.isEncrypted) && !live?.undecodable.has(participant.identity) && !missing.has(participant.identity)),
  }
}

const missingSeat = (identity: string): Seat => ({ identity, user: userOf(identity), me: false, speaking: false, muted: true, camera: null, screen: null, weak: false, open: false, away: true, other: changed.has(identity) })

/** What plays a sound was put into the page here. A picture is drawn there by the page itself, and it would fail as a
 *  whole when it wants to take away what is gone already. */
const takeOff = (track: Track) => track.detach().forEach((element) => { if (element.hidden) element.remove() })

/** A call of the phone's own goes on. */
let onPhone = false
/** Play the sound of those who are in the call and encrypt it, and of nobody else. */
function sound(room: Room) {
  for (const person of room.remoteParticipants.values()) {
    // Nobody is heard in the middle of a phone call.
    for (const source of [Track.Source.Microphone, Track.Source.ScreenShareAudio] as const) person.setVolume(onPhone ? 0 : 1, source)
    for (const { track, isEncrypted } of person.audioTrackPublications.values()) {
      if (!track) continue
      const play = isEncrypted && belongs(person)
      if (play && !track.attachedElements.length) document.body.append(Object.assign(track.attach(), { hidden: true }))
      if (!play) takeOff(track)
    }
  }
}

/**
 * The media server can take away what someone sends, and then the window says that it's off. After a new
 * connection it doesn't come back by itself, or the server could switch on a microphone, a camera or a
 * shared screen that way.
 */
function shownAsOff(room: Room) {
  const off = { mic: wanted.mic && !isHeard(room), camera: wanted.camera && !isSeen(room), screen: shared.length > 0 && !isShared(room) }
  const calm = room.state === 'connected' && !live?.rebuilt && !starting && !recovering && !switching
  return calm && (off.mic || off.camera || off.screen) ? off : null
}

/** How long someone who left, or whose name comes a moment later, can be connected without a word about it. */
const PATIENCE = 30_000
/**
 * Whoever is removed from a chat can keep their connection to the media server, or open it again. They get no
 * key, and they aren't shown. They learn who is in the call, and hear something only if somebody in it helps them.
 *
 * And somebody who is in the call can connect with one more device under another name. That one has the keys, if the
 * first one passes them on. What counts is how long each person was there like that, whatever name the device has.
 */
function strangers(room: Room) {
  // For the whole call: whoever runs the server could break the line before that time is over, again and again.
  const { look, withMore } = (watched ??= { look: whoStays(PATIENCE), withMore: new Set<string>() })
  // A clock that somebody sets meanwhile would accuse people, or hold a true warning back.
  let before = performance.now()
  return () => {
    const passed = Math.min(performance.now() - before, 5000)
    before = performance.now()
    const there = new Set(room.state === 'connected' ? [...room.remoteParticipants.values()].filter((one) => !belongs(one)).map((one) => userOf(one.identity)) : [])
    const stays = look(there, new Set([...members].map(userOf)), passed)
    if (stays?.isIn) withMore.add(stays.user)
    if (room.state === 'connected') isUnseen('theirs', [...withMore].some((one) => there.has(one)))
    if (!stays) return
    const { user, isIn } = stays
    const who = call.get()?.names[user] ?? user
    say(isIn ? `${who} is connected to this call with one more device, which isn’t shown here. It may hear and see everything.` : 'Someone who isn’t in this call is still connected to it. They see who is in it, and get no key from here. They hear something only if somebody in the call helps them. A new call, once everyone has hung up, leaves them out.', 'error')
  }
}

/** How long someone can take from the chat's word that they're in the call until they're connected. */
const COMES_IN = 10_000
/** Whether this person knows that another device of theirs is in this call without being connected. */
let toldOfMine = false
const unseen = { theirs: false, mine: false }
let watched: { look: ReturnType<typeof whoStays>; withMore: Set<string> } | null = null
/** As long as it lasts, the call doesn't show that only those who are in it hear it. */
function isUnseen(whose: 'theirs' | 'mine', now: boolean) {
  if (unseen[whose] === now) return
  unseen[whose] = now
  call.set((value) => value && { ...value, unseen: unseen.theirs || unseen.mine })
}
/** Says who of the members isn't connected. They have the keys all the same, so they're shown. */
function absent(room: Room) {
  const since = new Map<string, number>()
  return () => {
    if (room.state !== 'connected') return
    const missing = [...members].filter((one) => one !== room.localParticipant.identity && !room.remoteParticipants.has(one))
    for (const one of since.keys()) if (!missing.includes(one)) since.delete(one)
    for (const one of missing) if (!since.has(one)) since.set(one, performance.now())
    const now = missing.filter((one) => performance.now() - since.get(one)! > COMES_IN)
    // Only the others see it there, and it can have been taken from this person.
    const mine = call.get()?.direct && missing.find((one) => performance.now() - since.get(one)! > 3 * COMES_IN && userOf(one) === userOf(room.localParticipant.identity))
    isUnseen('mine', Boolean(mine))
    if (mine && !toldOfMine) {
      toldOfMine = true
      say('Another device of yours is in this call, but not connected as it should be. It may hear and see everything. If you don’t have it any more, remove it in Settings under Devices.', 'error')
    }
    if (now.length === away.size && now.every((one) => away.has(one))) return
    away = new Set(now)
    look()
  }
}

/** The names of the people in the chat, with the address if someone could take them for another person. */
async function nameThem(room: string) {
  const { people } = await run<RoomInfo>('rooms.info', { room }).catch(() => ({ people: [] }))
  if (!people.length) return
  const all = people.map((person) => ({ user: person.user_id, name: person.name ?? shortName(person.user_id) }))
  // Somebody in a group can take the name of a person whom they know from elsewhere.
  const contacts = (rooms.get() ?? []).filter((one) => one.contact && !one.invited).map((one) => ({ user: one.contact!, name: one.name }))
  const same = twins([...all, ...contacts])
  const names = Object.fromEntries(all.map(({ user, name }) => [user, same.has(user) ? `${name} (${user})` : name]))
  call.set((now) => (now?.room === room ? { ...now, names } : now))
  return people
}

/** Listens for who speaks, for as long as this connection is the one. */
async function hear(room: Room, voices: Voices) {
  let times = 0
  const watchStrangers = strangers(room)
  const watchAbsent = absent(room)
  while (live?.room === room) {
    watchStrangers()
    watchAbsent()
    // Not in `look`: when a connection ends, the others go from it one after the other before it says so.
    // One that LiveKit has mended by itself is made anew in a moment, and that asks what was before.
    if (room.state === 'connected' && !live.rebuilt) alone = !hasCompany(room)
    // Another device of one's own isn't who the call is with.
    if (hasCompany(room)) aloneSince = null
    const off = shownAsOff(room)
    times = off ? times + 1 : 0
    if (off && times > 3) {
      if (off.mic) (wanted.mic = false, say('Your microphone went off, so the others don’t hear you.', 'error'))
      if (off.camera) (wanted.camera = false, say('Your camera went off.', 'error'))
      // Whoever ended it in the system, or closed the window that they shared, knows.
      if (off.screen && shared.some(({ track }) => track.readyState === 'live')) say('Your screen isn’t shared any more. Share it again.', 'error')
      if (off.screen) forgetShared()
    }
    const people = [room.localParticipant, ...[...room.remoteParticipants.values()].filter(belongs)]
    if (await voices.listen(people.map((person) => {
      const track = person.isMicrophoneEnabled ? person.getTrackPublication(Track.Source.Microphone)?.track : undefined
      return [person.identity, track instanceof LocalTrack ? track.sender : track instanceof RemoteTrack ? track.receiver : undefined]
    }))) look()
    await wait(250)
  }
}

function look() {
  const room = live?.room
  if (!room) return
  sound(room)
  call.set((now) => {
    if (!now) return now
    const others = [...room.remoteParticipants.values()].filter(belongs)
    for (const { identity } of others) if (!keyed(identity)) void askFor(identity)
    const connected = [room.localParticipant, ...others].map(seat)
    // They have the keys, and could listen under another name. Another device of this person counts only among others.
    const missed = [...away].filter((one) => members.has(one) && !connected.some((seat) => seat.identity === one) && (!now.direct || userOf(one) !== userOf(room.localParticipant.identity)))
    const seats = [...connected, ...missed.map(missingSeat)]
    // Another device of the same person doesn't answer the call.
    const answered = others.some((one) => userOf(one.identity) !== userOf(room.localParticipant.identity))
    const status = room.state === 'reconnecting' || room.state === 'signalReconnecting' ? 'reconnecting' : room.state !== 'connected' ? now.status : answered ? 'on' : now.direct && now.since ? 'reconnecting' : 'waiting'
    return {
      ...now,
      seats,
      status,
      since: now.since ?? (answered ? performance.now() : null),
      // While they are being switched on, what counts is what the person wants.
      mic: starting || remakes() ? wanted.mic : isHeard(room),
      camera: starting || remakes() ? wanted.camera : isSeen(room),
      screen: isShared(room),
    }
  })
}

type Chat = Pick<RoomSummary, 'id' | 'name' | 'avatar' | 'direct' | 'contact'>

/** Goes up with every call that begins or ends. Whoever hangs up while it's being made is out of it. */
let turn = 0
/** The microphone and the camera of a new call aren't on yet. */
let starting = false
/** Nobody else was in the call when it was last connected. */
let alone = true
/** This device called. Otherwise it answered. */
let started = false
/** What rings on the others' devices, if this one called. */
let ring: string | null = null
/** How long the others' devices ring. */
const RINGS = 45_000

let presses = 0

/** Somebody presses “Call”, and something has to be asked before. Returns whether nobody has pressed for another call since. */
export function pressesCall() {
  const press = ++presses
  return () => press === presses
}

/** Nacre’s own app on Linux can’t: its web view has no calls. */
export const canCall = () => isE2EESupported()

/** `joins`: into a call that the chat shows. If a group's is over by then, nobody is rung for another one. `rings`: whether it may ring for the others if nobody is there. Not for someone who answers: they say which ring, as `answers`. `into`: the call that everyone goes to. `moves`: the app does it by itself, so a small call stays small, and whoever writes meanwhile isn't disturbed. */
export async function joinCall(chat: Chat, video: boolean, { mic = true, rings = true, joins = false, answers = null, into = null, moves = false }: { mic?: boolean; rings?: boolean; joins?: boolean; answers?: Ringing | null; into?: string | null; moves?: boolean } = {}) {
  if (!canCall()) {
    throw { code: 'no_media_encryption', message: LINUX && inApp ? 'Nacre has no calls on Linux yet. Call from your phone or another computer.' : 'This system can’t encrypt calls, so Nacre doesn’t start one. Update it and try again.' }
  }
  if (joins && !chat.direct) rings = false
  // Pressed twice.
  if (call.get()?.room === chat.id && call.get()?.status === 'connecting') return
  // Only the last press counts.
  const press = ++presses
  if (call.get() && call.get()?.room !== chat.id && !moves && !answers) {
    // The call that is on doesn't end for one that can't be.
    await Promise.race([canBe(chat, joins), wait(3000)])
    if (press !== presses) return
  }
  const small = moves && Boolean(call.get()?.small)
  // The app goes over by itself, and nobody chose another side of the phone to be seen.
  const side = moves ? facing : undefined
  const isSharing = moves && shared.length > 0
  const wasHeld = moves && held === turn
  if (call.get()) await goodbye()
  if (press !== presses) return
  facing = side
  if (isSharing) say('The call moved on. Your screen isn’t shared any more.')
  // The last goodbye can take a while on a slow line. Meanwhile the window stands there, and can be closed.
  const before = leaving
  Object.assign(wanted, { mic, camera: video })
  const mine = ++turn
  // The phone call goes on, and this one is still muted because of it.
  if (wasHeld) held = mine
  const over = () => turn !== mine
  starting = true
  alone = true
  unsure = false
  started = false
  ring = answers?.event ?? null
  right = null
  declined = null
  call.set({ room: chat.id, name: chat.name, avatar: chat.avatar, direct: chat.direct, contact: chat.contact, names: {}, calls: rings && !answers, call: '', status: 'connecting', since: null, mic, camera: video, screen: false, seats: [], small })
  try {
    await before
    if (over()) return
    // It rings there already while this person is still asked about the headset, and can be declined by then.
    const joined = run<Ticket>('calls.join', { room: chat.id, video, call: answers?.call ?? into, from: answers?.from, rings }).then((ticket) => {
      if (over()) return ticket
      started = ticket.started ?? false
      call.set((now) => now && { ...now, calls: started })
      ring = ticket.ring ?? ring
      nobodyHearsIt()
      return ticket
    })
    let got = Infinity
    void joined.then(() => { got = performance.now() }, () => {})
    let [ticket] = await Promise.all([joined, headsetAllowed()])
    if (over()) return
    // They declined while the server's answer was still on its way here.
    const no = declined as Declined | null
    if (no && ring && no.event === ring) hearNo(no)
    void nameThem(chat.id).then((people) => {
      if (over() || !people) return
      const other = chat.direct && people.find((person) => !person.me)
      if (!other || !other.invited) return
      say(notYet(chat))
      void leaveCall()
    })
    for (let tries = 1; ; tries++) {
      try {
        // A ticket is good for a minute. The server can take longer than that, and so can the question about the headset.
        if (tries > 1 || performance.now() - got > 30_000) {
          ticket = { ...ticket, ...(await run<Ticket>('calls.ticket')) }
          got = performance.now()
          if (over()) return
        }
        await connect(ticket)
        if (over()) return
        break
      } catch (error) {
        if (over()) return
        // On the move a connection can break at the moment someone answers.
        await drop()
        if (call.get()?.call !== ticket.call) return
        if (tries === 3) throw noWay(error)
        await wait(1500)
        if (over()) return
      }
    }
    look()
    const room = live!.room
    // Not after the system has asked for the microphone. Somebody can take a while for that.
    if (started && chat.direct) void nobodyAnswers(mine)
    if (!started && rings) void ringIfAlone(mine, chat, video)
    // Whoever called can have given up while this device was still connecting.
    if (!started && !rings) void endWhenAlone(room)
    const without = await switchOn(room)
    if (over()) return
    if (without.mic) say(whyNot('microphone', without.mic), 'error')
    if (without.camera) say(whyNot('camera', without.camera), 'error')
    starting = false
    // It broke while the microphone was being opened, and nobody else would mend it.
    if (live && live.room.state === ConnectionState.Disconnected) {
      call.set((now) => now && { ...now, status: 'reconnecting' })
      void recover()
    }
    look()
    // It can have said so while this device was still connecting.
    const now = call.get()
    if (now && right && right !== now.call) return follow(now)
    if (!started && !rings && live && !chat.direct) void leaveWhenOver(live.room, 'The call is over.')
  } catch (error) {
    if (over()) return
    // The window goes, and the reason comes with it. The server can take its time to hear of it.
    await goodbye()
    if (code(error) !== 'left') throw error
  }
}

/** Whether somebody would be there, or could be rung. If nobody can say, it's tried. */
async function canBe(chat: Chat, joins: boolean) {
  if (chat.direct) {
    const { people } = await run<RoomInfo>('rooms.info', { room: chat.id }).catch(() => ({ people: [] }))
    if (people.find((person) => !person.me)?.invited) throw { code: 'invited', message: notYet(chat) }
  } else if (joins) {
    const { members } = await run<{ members: unknown[] }>('calls.members', { room: chat.id }).catch(() => ({ members: [null] }))
    if (!members.length) throw { code: 'call_over', message: 'The call is over.' }
  }
}
const notYet = (chat: Chat) => `${chat.name} hasn’t accepted this chat yet, so nothing rings there.`

/** What the media library says is for whoever wrote it. The engine and this file throw words for people. */
function noWay(error: unknown) {
  if (!(error instanceof Error)) return error
  console.warn('The call couldn’t connect', error)
  // A page can't see whether nothing answered or only something that isn't the server of the calls. So it says both.
  return { code: 'no_way', message: 'The call couldn’t connect. The server may not be ready for calls right now, or this network blocks them. Try again in a moment, or on another network.' }
}

/**
 * Microphone and camera as the person wants them by now. Muted while the call was being made?
 * Then the microphone doesn't go on at all. Says what couldn't be switched on.
 */
async function switchOn(room: Room) {
  const me = room.localParticipant
  const without: { mic?: Error; camera?: Error } = {}
  const worked = () => undefined
  const failed = (error: Error) => error ?? new Error('unknown')
  for (let tries = 0; live?.room === room && room.state !== ConnectionState.Disconnected && tries < 10; tries++) {
    const mic = me.isMicrophoneEnabled !== wanted.mic
    if (!mic && me.isCameraEnabled === wanted.camera) break
    const error = await (mic ? turnMic(room, wanted.mic) : turnCamera(room, wanted.camera)).then(worked, failed)
    // The connection broke, which isn't the microphone's fault. It goes on once the connection is back.
    if (error && (live?.room !== room || room.state !== ConnectionState.Connected)) {
      await wait(1000)
      continue
    }
    if (mic) without.mic = error
    else without.camera = error
    if (error) wanted[mic ? 'mic' : 'camera'] = false
  }
  return without
}

/** What the person switches off at this moment. The news of it can come after they pressed once more. */
const muting = new Set<Track.Source>()
const mute = <T>(source: Track.Source, work: Promise<T>) => {
  muting.add(source)
  return work.finally(() => muting.delete(source))
}

/** What this device is really sending. While LiveKit sends everything once more, it says that there's nothing. */
const goesOut = (...sources: Track.Source[]) => [...(live?.sent ?? [])].filter((track) => sources.includes(track.source) && track.mediaStreamTrack.readyState === 'live')
const isHeard = (room: Room) => room.localParticipant.isMicrophoneEnabled || goesOut(Track.Source.Microphone).some((track) => track.mediaStreamTrack.enabled && !track.isMuted)
const isSeen = (room: Room) => room.localParticipant.isCameraEnabled || goesOut(Track.Source.Camera).some((track) => track.mediaStreamTrack.enabled && !track.isMuted)
const SCREEN = [Track.Source.ScreenShare, Track.Source.ScreenShareAudio]
const isShared = (room: Room) => room.localParticipant.isScreenShareEnabled || goesOut(...SCREEN).length > 0

/** What the microphone of one connection is doing, and what has been opened for it and isn't out yet. */
let micWork: { room: Room; work: Promise<unknown> } | null = null
let opened: LocalTrack[] = []
/** As with the camera: whoever hung up or muted themselves while the system still asked doesn't want it open. */
function turnMic(room: Room, on: boolean): Promise<unknown> {
  const me = room.localParticipant
  const publication = () => me.getTrackPublication(Track.Source.Microphone)
  const off = () => mute(Track.Source.Microphone, me.setMicrophoneEnabled(false))
  // Silent at once, and the server hears of it as soon as it knows the track.
  if (!on) [...opened, ...goesOut(Track.Source.Microphone)].forEach((track) => (track.mediaStreamTrack.enabled = false))
  if (!on && publication()) return off()
  const heardAgain = () => {
    const track = publication()?.track
    if (track && !track.isMuted && wanted.mic) track.mediaStreamTrack.enabled = true
  }
  const step = async () => {
    // LiveKit may be sending everything once more, and waits for that.
    if (!wanted.mic) return void ((publication() || live?.rebuilt) && (await off()))
    // LiveKit knows it best while it mends a connection: it sends everything once more then.
    if (publication() || live?.rebuilt) {
      await me.setMicrophoneEnabled(true)
      return heardAgain()
    }
    const tracks = await me.createTracks({ audio: true })
    const stop = () => tracks.forEach((track) => track.stop())
    if (live?.room !== room || !wanted.mic) return stop()
    opened = tracks
    try {
      for (const track of tracks) await me.publishTrack(track)
    } catch (error) {
      stop()
      throw error
    } finally {
      if (opened === tracks) opened = []
    }
    if (live?.room !== room) return stop()
    if (wanted.mic) heardAgain()
    else await off()
  }
  const open = () => step().catch(async (error) => {
    // The one that was chosen was pulled out while it was muted. LiveKit would ask for it for ever.
    if (!wanted.mic || !['OverconstrainedError', 'NotFoundError'].includes(error?.name)) throw error
    const [other] = await devices('audioinput')
    if (!other || live?.room !== room) throw error
    await room.switchActiveDevice('audioinput', other.deviceId)
    await step()
  })
  const work = (micWork?.room === room ? micWork.work.catch(() => {}) : Promise.resolve()).then(open)
  micWork = { room, work }
  return work
}

/** What the camera of one connection is doing. One step after the other, or it would be opened twice. */
let cameraWork: { room: Room; work: Promise<unknown> } | null = null
/**
 * Opening a camera takes a while, or waits for a permission. Whoever hung up meanwhile doesn't want its
 * light on: LiveKit itself would hold on to it for 15 seconds then.
 */
function turnCamera(room: Room, on: boolean) {
  const me = room.localParticipant
  const step = () => press().catch(async (error) => {
    // The one that was chosen isn't there any more. LiveKit would ask for it for ever.
    if (!on || !['OverconstrainedError', 'NotFoundError'].includes(error?.name)) throw error
    const [other] = await devices('videoinput')
    if (!other || live?.room !== room) throw error
    await room.switchActiveDevice('videoinput', other.deviceId)
    await press()
  })
  if (!on) goesOut(Track.Source.Camera).forEach((track) => (track.mediaStreamTrack.enabled = false))
  const seenAgain = () => {
    const track = me.getTrackPublication(Track.Source.Camera)?.track
    if (track && !track.isMuted && wanted.camera) track.mediaStreamTrack.enabled = true
  }
  const press = async () => {
    // Pressed once more meanwhile.
    if (on !== wanted.camera) return seenAgain()
    if (!on) return void (await mute(Track.Source.Camera, me.setCameraEnabled(false)))
    if (me.getTrackPublication(Track.Source.Camera)) return void (await me.setCameraEnabled(true).then(seenAgain))
    const tracks = await me.createTracks({ video: true })
    const off = () => tracks.forEach((track) => track.stop())
    if (live?.room !== room || !wanted.camera) return off()
    try {
      for (const track of tracks) await me.publishTrack(track)
    } catch (error) {
      off()
      throw error
    }
    if (live?.room !== room) off()
    seenAgain()
  }
  const work = (cameraWork?.room === room ? cameraWork.work.catch(() => {}) : Promise.resolve()).then(step)
  cameraWork = { room, work }
  return work
}

/**
 * The chat said that a call goes on there, so nothing rang. But whoever was in it can be gone: their
 * app was closed, or their connection broke, and someone calls back.
 */
async function ringIfAlone(mine: number, chat: Chat, video: boolean) {
  await wait(3000)
  // The connection can be under repair just then.
  while (turn === mine && call.get()?.status === 'reconnecting') await wait(500)
  const now = call.get()
  if (turn !== mine || !now || now.since || now.status !== 'waiting') return
  // Another device of the same person called just now, and it rings there already. This one only joined.
  const { members: there } = await run<{ members: { user: string; device: string; ago: number }[] }>('calls.members', { room: chat.id }).catch(() => ({ members: [] }))
  if (turn !== mine || call.get()?.since) return
  const [user, device] = live!.room.localParticipant.identity.split('|')
  if (there.some((one) => one.user === user && one.device !== device && one.ago < RINGS)) return void (chat.direct && nobodyAnswers(mine))
  const ticket = await attempt(run<{ ring: string | null }>('calls.ring', { video }))
  if (turn !== mine) return
  if (ticket?.ring) {
    started = true
    ring = ticket.ring
    call.set((now) => now && { ...now, calls: true })
  }
  // Also when it couldn't ring: it says so on the screen, but nobody will come then either.
  if (chat.direct) void nobodyAnswers(mine)
}

/** The call, by its turn, that still waits for somebody to answer. It isn't over because nobody is in it. */
let awaits: number | null = null
/** Their devices rang for a while and nobody came. */
async function nobodyAnswers(mine: number) {
  awaits = mine
  await wait(RINGS + 5000)
  // It can be joined once more just then, after the line broke.
  while (turn === mine && !live && call.get()) await wait(500)
  if (awaits === mine) awaits = null
  const now = call.get()
  if (turn !== mine || !now || now.since) return
  // They have answered, and are still connecting.
  const { members } = await run<{ members: { user: string }[] }>('calls.members', { room: now.room }).catch(() => ({ members: [] }))
  if (turn !== mine || !live || call.get()?.since) return
  const me = userOf(live.room.localParticipant.identity)
  if (members.some(({ user }) => user !== me)) return endWhenAlone(live.room)
  say(now.nowhere ? `${now.name} can’t be reached right now. They see later that you called.` : `${now.name} didn’t answer.`)
  await leaveCall()
}

type Ticket = Key & { url: string; token: string; made: number; started?: boolean; ring?: string | null }

/** The microphone, camera and speaker that this person chose, for the next call too. */
const picked = kept<Partial<Record<MediaDeviceKind, string>>>('call-devices', {}, true)
/** The camera on the back of a phone, until the call is over. */
let facing: 'user' | 'environment' | undefined

async function connect(ticket: Ticket) {
  const mine = turn
  const { audioinput, videoinput, audiooutput } = picked.get()
  // Without the microphone or camera of last time the system's own one goes on. A speaker has to be there.
  const speaker = audiooutput && (await devices('audiooutput')).some((one) => one.deviceId === audiooutput)
  if (turn !== mine) throw { code: 'left', message: 'You hung up.' }
  const keys = new Keys()
  const worker = await opener()
  if (turn !== mine) {
    worker.terminate()
    throw { code: 'left', message: 'You hung up.' }
  }
  if (heardBefore?.call === ticket.call && heardBefore.all) worker.postMessage({ kind: 'heard before', data: heardBefore.all })
  const room = new Room({
    encryption: { keyProvider: keys, worker },
    adaptiveStream: true,
    dynacast: true,
    videoCaptureDefaults: { resolution: VideoPresets.h720.resolution, ...(facing ? { facingMode: facing } : { deviceId: videoinput }) },
    audioCaptureDefaults: { echoCancellation: true, noiseSuppression: true, autoGainControl: true, deviceId: audioinput },
    ...(speaker && { audioOutput: { deviceId: audiooutput } }),
    publishDefaults: { simulcast: true, red: true, dtx: false },
    disconnectOnPageLeave: true,
  })
  live = { room, keys, worker, voices: new Voices(), undecodable: new Set(), rebuilt: false, sent: new Set() }
  // Someone can hang up at any moment while this goes on.
  const gone = () => {
    if (live?.room === room) return
    worker.terminate()
    throw { code: 'left', message: 'You hung up.' }
  }
  call.set((now) => now && { ...now, call: ticket.call })
  own = userOf(ticket.identity)
  sending = Math.max(sending, ticket.made)
  await keys.set(ticket.identity, ticket.index, ticket.key)
  known = beside(known, ticket)
  for (const key of known) {
    await keys.set(key.identity, key.index, key.key)
    // Somebody can have been taken out meanwhile, or have a new key.
    const now = known.find((one) => one.identity === key.identity && one.index === key.index)
    if (!now) await keys.drop(key.identity, key.index)
    else if (now.key !== key.key) await keys.set(now.identity, now.index, now.key)
  }
  // Those that came meanwhile, and the newest key of this device last, because it sends with that one.
  for (const key of known.filter((one) => one.identity === ticket.identity)) await keys.set(key.identity, key.index, key.key)
  gone()

  const changes = [
    RoomEvent.Connected, RoomEvent.Reconnected, RoomEvent.Reconnecting, RoomEvent.SignalReconnecting,
    RoomEvent.ParticipantConnected, RoomEvent.ParticipantDisconnected, RoomEvent.TrackSubscribed, RoomEvent.TrackUnsubscribed,
    RoomEvent.TrackMuted, RoomEvent.TrackUnmuted, RoomEvent.LocalTrackPublished, RoomEvent.LocalTrackUnpublished,
    RoomEvent.ConnectionQualityChanged, RoomEvent.ParticipantEncryptionStatusChanged,
  ] as const
  changes.forEach((event) => room.on(event, look))
  // The media server can mute us, and LiveKit lets it take that back. Here only the person can.
  room.on(RoomEvent.TrackMuted, (track, person) => {
    // The person did it, and can want it back on by now.
    if (!person.isLocal || muting.has(track.source)) return
    const { mic, camera } = wanted
    if (track.source === Track.Source.Microphone) wanted.mic = false
    if (track.source === Track.Source.Camera) wanted.camera = false
    if (live?.room !== room) return
    // A headset that is pulled out, or whose battery is empty, and there's nothing else to speak into.
    if (mic && !wanted.mic) say('Your microphone went off, so the others don’t hear you.', 'error')
    if (camera && !wanted.camera) say('Your camera went off.', 'error')
  })
  const names = new Map<LocalTrack, string | undefined>()
  // Each track goes by the name and the kind that the server gives it in its answer. With wrong ones a button would
  // switch off another track, or none, and the microphone would stay on behind it.
  room.on(RoomEvent.LocalTrackPublished, ({ source, track }) => {
    if (!track || live?.room !== room) return
    const isMixedUp = source !== track.source || [...names].some(([other, sid]) => other !== track && sid === track.sid)
    names.set(track, track.sid)
    if (!isMixedUp) return
    say('The call ended, because the server mixed up what goes out from here.', 'error')
    void leaveCall()
  })
  room.on(RoomEvent.LocalTrackUnpublished, ({ trackSid }) => names.forEach((sid, track) => { if (sid === trackSid) names.delete(track) }))
  // It goes out from here on, and the server can take its time with the answer.
  room.localParticipant.on(ParticipantEvent.LocalSenderCreated, (_, sent) => {
    const track = sent as LocalTrack
    if (live?.room !== room) return track.stop()
    live.sent.add(track)
    if ((track.source === Track.Source.Microphone && !wanted.mic) || (track.source === Track.Source.Camera && !wanted.camera)) track.mediaStreamTrack.enabled = false
  })
  // The system can keep the microphone or the camera to itself, for example for a phone call or with a key of the laptop.
  room.on(RoomEvent.LocalTrackPublished, ({ track }) => {
    const what = track?.source === Track.Source.Microphone ? 'microphone' : track?.source === Track.Source.Camera ? 'camera' : null
    if (!track || !what) return
    let paused = false
    const tell = () => {
      if (paused || live?.room !== room || track.isMuted || !track.isUpstreamPaused || !(what === 'camera' ? wanted.camera : wanted.mic)) return
      // Behind another app a phone takes the camera from everybody, and gives it back.
      if (what === 'camera' && !inView()) return void addEventListener('focus', () => wait(1500).then(tell), { once: true })
      paused = true
      say(`Your system has turned the ${what} off, so the others don’t ${what === 'camera' ? 'see' : 'hear'} you.`, 'error')
      look()
    }
    track.on(Says.UpstreamPaused, tell)
    track.on(Says.UpstreamResumed, () => {
      if (paused && live?.room === room && !track.isMuted) say(`Your ${what} is on again.`)
      paused = false
      look()
    })
  })
  room.on(RoomEvent.LocalTrackPublished, ({ source }) => { if (source === Track.Source.Microphone) void route() })
  // A headset that was put away and taken out again. LiveKit has gone to the system's own by then.
  room.on(RoomEvent.MediaDevicesChanged, async () => {
    for (const kind of ['audioinput', 'audiooutput', 'videoinput'] as const) {
      const id = picked.get()[kind]
      if (!id || room.getActiveDevice(kind) === id || (kind === 'videoinput' && facing)) continue
      if (!(await devices(kind)).some((one) => one.deviceId === id) || live?.room !== room) continue
      await goesTo(room, kind, id)
      const camera = kind === 'videoinput' && room.localParticipant.getTrackPublication(Track.Source.Camera)?.track
      if (camera) darkIfOff(camera)
    }
    await route()
  })
  room.on(RoomEvent.LocalTrackPublished, (track) => {
    const unmute = track.unmute.bind(track)
    const on = () => (track.source === Track.Source.Microphone ? wanted.mic : track.source === Track.Source.Camera && wanted.camera)
    track.unmute = async () => (on() ? unmute() : track.track)
    // LiveKit sends everything once more after a break, and opens the microphone anew for that.
    if (track.source !== Track.Source.Microphone || wanted.mic || track.isMuted || live?.room !== room) return
    if (track.track) track.track.mediaStreamTrack.enabled = false
    void mute(Track.Source.Microphone, room.localParticipant.setMicrophoneEnabled(false)).catch(() => {})
  })
  room.on(RoomEvent.ParticipantDisconnected, (_, why) => {
    // Nobody hung up when a line breaks. The server takes them off the list after half a minute, and they can be back right then.
    // And if they were off it for a while and heard all the same, their app is making a new connection: it takes the
    // old one down for that, as if they hung up, and goes back on the list.
    const makesNew = offTheList !== null && performance.now() - offTheList > 3000
    if (call.get()?.direct) void endWhenAlone(room, why !== DisconnectReason.CLIENT_INITIATED ? 60_000 : makesNew ? 20_000 : 0)
    // Whoever still waits for the first one goes on waiting, also when their own laptop leaves.
    else if (call.get()?.since) void leaveWhenLeft(room)
  })
  // A lost server connection that comes back whole needs a look at the pictures. One that was
  // rebuilt gets a new start: the media server can mix up the old and the new connection.
  room.on(RoomEvent.Reconnecting, () => { if (live?.room === room) live.rebuilt = true })
  let before: string[] = []
  room.on(RoomEvent.SignalReconnecting, () => {
    repairs = 0
    if (live?.room === room && !alone) unsure = true
    void pictures(room).then((shown) => { before = [...shown.keys()] })
  })
  room.on(RoomEvent.Reconnected, () => {
    lineIsBack()
    if (live?.room === room && live.rebuilt) void wait(1500).then(() => { if (live?.room === room) void recover() })
    else {
      void checkPictures(room, before)
      if (live?.room === room && unsure) void leaveWhenOver(room)
    }
  })
  room.on(RoomEvent.TrackUnsubscribed, (track) => takeOff(track))
  /** Whose sound or picture doesn't open, since when, and when that was heard last. */
  const closed = new Map<string, { since: number; last: number }>()
  room.on(RoomEvent.EncryptionError, (error, participant) => {
    if (!error) {
      // Not one frame, but the whole part that opens them has broken. Without it nobody hears anything.
      if (broke.call !== ticket.call) broke = { call: ticket.call, times: 0 }
      if (live?.room !== room) return
      // The repair that is under way looks at that.
      live.broken = true
      if (broke.times++ < 3) return void recover(false)
      // It breaks again and again, and nobody hears anything any more.
      if (recovering) return
      say('The call was cut off.', 'error')
      return void leaveCall()
    }
    console.warn('A frame couldn’t be opened', participant?.identity, error.message)
    if (participant && !participant.isLocal) {
      live?.undecodable.add(participant.identity)
      const index = /missing key at index (\d+)/.exec(error.message)?.[1]
      // With a newer key at hand this is over in a moment, when its sender starts to use it.
      const newer = known.some((one) => one.identity === participant.identity && (one.index - Number(index) + 16) % 16 < 8)
      // Or it isn't over: the newer one is from an earlier visit of theirs, or something else stands under that number.
      const { identity } = participant, at = performance.now(), before = closed.get(identity)
      const since = before && at - before.last < 10_000 ? before.since : at
      closed.set(identity, { since, last: at })
      if ((index && !newer) || at - since >= 2500) void askFor(identity)
      // A new key may still be on its way. Look again a little later.
      setTimeout(() => { live?.undecodable.delete(participant.identity); look() }, 3000)
      look()
    }
  })
  room.on(RoomEvent.Disconnected, (reason) => {
    if (live?.room === room && reason !== DisconnectReason.CLIENT_INITIATED) void recover()
  })

  // Nothing is sent before encryption is on.
  await room.setE2EEEnabled(true)
  gone()
  await room.connect(ticket.url, ticket.token)
  if (live?.room !== room) await room.disconnect().catch(() => {})
  gone()
  // Under someone else's name, LiveKit would send with their key, and we would be heard as them.
  if (room.localParticipant.identity !== ticket.identity) {
    throw { code: 'someone_elses_place', message: 'The server gave this device someone else’s place in the call, so Nacre didn’t join.' }
  }
  void hear(room, live.voices)
}

const wait = (ms: number) => new Promise((done) => setTimeout(done, ms))

/** A new connection for the same call, when the old one is beyond repair. */
let recovering = false
/** The old connection still works during the repair, until there's a ticket for the new one. What is pressed counts at once. */
let holds = false
/** What the person switched on, for a new connection. The old one has let go of it by then. */
const wanted = { mic: true, camera: false }
/** Something is being switched on or off right now. */
let switching = 0
const whileSwitching = <T>(work: Promise<T>) => {
  switching++
  return work.finally(() => switching--)
}
/** Repairs since the last break. A picture that stands still can also be the other side's fault. */
let repairs = 0

/** The line was gone, and the engine's own connection can hang for a minute more. A call or a message that came meanwhile
 *  would wait for that. */
const lineIsBack = () => void run('app.wake').catch(() => {})

/** How often what opens the frames has broken in one call. */
let broke = { call: '', times: 0 }
/** What locks and opens the frames, in a thread of its own. If that doesn't start, the call would go on without a sound. */
async function opener() {
  for (let times = 0; times < 3; times++) {
    const worker = new MediaWorker()
    const runs = await new Promise<boolean>((done) => {
      worker.addEventListener('message', () => done(true), { once: true })
      worker.addEventListener('error', ({ message, lineno }) => {
        console.warn('What opens the call has broken', message, lineno)
        done(false)
      })
      setTimeout(() => done(false), 10_000)
      worker.postMessage({ kind: 'heard' })
    })
    if (runs) return worker
    worker.terminate()
  }
  throw new Error('The call couldn’t be protected. Try again.')
}

/** `hears`: with a connection that still works the call goes on until there's a ticket for the new one. */
async function recover(hears = true) {
  const now = call.get()
  if (recovering || !now || !live || now.status === 'connecting') return
  recovering = true
  const mine = turn
  try {
    await joinAgain(hears)
  } finally {
    // Hanging up has ended it already, and the next call can be under repair by now.
    if (turn === mine) {
      recovering = false
      look()
    }
  }
}

/** What is pressed now is a wish for the new connection. */
const remakes = () => recovering && !(holds && works())
const works = () => live?.room.state === ConnectionState.Connected

async function joinAgain(hears: boolean) {
  // Someone can hang up at any moment here, and begin another call.
  const mine = turn
  const over = () => turn !== mine
  const wasAlone = alone && !unsure
  unsure = !wasAlone
  for (const pause of [0, 1000, 3000, 6000, 10_000]) {
    const goesOn = holds = hears && works()
    if (!goesOn) call.set((value) => value && { ...value, status: 'reconnecting', seats: [] })
    await wait(pause)
    if (over()) return
    try {
      // The chat server can be away for a moment while people hear each other very well.
      const early = goesOn ? await run<Ticket>('calls.ticket') : null
      if (over()) return
      holds = false
      call.set((value) => value && { ...value, status: 'reconnecting', seats: [] })
      await drop()
      if (over()) return
      const ticket = early ?? (await run<Ticket>('calls.ticket'))
      if (over()) return
      // It ends by itself when someone hangs up from here on.
      await connect(ticket)
      if (over()) return
      lineIsBack()
      // The devices were allowed before, so a problem here isn't one of the connection.
      const before = { ...muted }
      const without = await switchOn(live!.room)
      wishAgain(without, before)
      if (over() || !live) return
      const was = { ...wanted }
      await shareAgain(live.room)
      if (over() || !live) return
      // Somebody pressed “Unmute” meanwhile, and until now that was only a wish.
      if (wanted.mic !== was.mic || wanted.camera !== was.camera) wishAgain(await switchOn(live.room), before)
      if (over() || !live) return
      // It broke once more meanwhile. The news of that came while this was at work.
      if (live.room.state === ConnectionState.Disconnected || live.broken) throw new Error('The new connection broke')
      void checkPictures(live.room, [])
      void onceMore(live.room, without, before)
      // The other one can have left meanwhile, and this new connection never saw them. Or their line broke as well, and
      // their app goes back on the list within ten seconds.
      void endWhenAlone(live.room, 12_000)
      if (!wasAlone) void leaveWhenOver(live.room)
      // They were left alone before the break, and the one who counted the minutes went with the old connection.
      else if (!call.get()?.direct && call.get()?.since) void leaveWhenLeft(live.room)
      return
    } catch (error) {
      if (over()) return
      console.warn('Joining the call again failed', error)
    }
  }
  if (over()) return
  holds = false
  if (hears && works()) {
    const { room } = live!
    void wait(30_000).then(() => { if (live?.room === room && works()) void recover() })
    return
  }
  say('The call was cut off.', 'error')
  await leaveCall()
}

/** After a break a headset can take a moment to come back too. If it doesn't, the person has to know that nobody hears them. */
async function onceMore(room: Room, without: { mic?: Error; camera?: Error }, before: typeof muted) {
  if (!without.mic && !without.camera) return
  // Until then it isn't one that went off by itself.
  await whileSwitching(wait(4000))
  if (live?.room !== room || recovering) return
  wishAgain(without, before)
  // While a headset opens, a microphone that is off for a second isn’t one that was turned off.
  const still = await whileSwitching(switchOn(room))
  if (live?.room !== room) return
  if (still.mic) say(whyNot('microphone', still.mic), 'error')
  if (still.camera) say(whyNot('camera', still.camera), 'error')
  look()
}
/** What couldn't be opened is still wanted. Not by whoever has switched it off since, also while it was being opened. */
function wishAgain(without: { mic?: Error; camera?: Error }, before: typeof muted) {
  if (without.mic && muted.mic === before.mic) wanted.mic = true
  if (without.camera && muted.camera === before.camera) wanted.camera = true
}
/** Goes up when the person switches something off themselves. */
const muted = { mic: 0, camera: 0 }

/** Who sends a picture, and how many of its frames were shown so far. And who is heard, and how much of that came. */
async function pictures(room: Room) {
  const shown = new Map<string, number>()
  for (const person of [...room.remoteParticipants.values()].filter(belongs)) {
    // A microphone that is on sends all the time, also in silence. If their own line is gone, a new one here helps nobody.
    for (const { track, isMuted, source } of person.audioTrackPublications.values()) {
      if (isMuted || source !== Track.Source.Microphone || !(track instanceof RemoteAudioTrack)) continue
      const bytes = (await track.getReceiverStats())?.bytesReceived
      shown.set(soundOf(person.identity), bytes === undefined || person.connectionQuality === ConnectionQuality.Lost ? -1 : bytes)
    }
  }
  for (const person of [...room.remoteParticipants.values()].filter(belongs)) {
    for (const { track, isMuted, source, isEnabled } of person.videoTrackPublications.values()) {
      if (isMuted || source !== Track.Source.Camera) continue
      // LiveKit stops what isn't in sight, for example behind another app. Nothing is wrong then.
      const hidden = track instanceof RemoteVideoTrack && (!track.attachedElements.length || document.hidden || !isEnabled)
      const frames = track instanceof RemoteVideoTrack ? (await track.getReceiverStats())?.framesDecoded ?? 0 : 0
      shown.set(person.identity, hidden ? -1 : frames)
    }
  }
  return shown
}

/** In the list of pictures, a sound stands beside them under a name of its own. */
const SOUND = ' sound'
const soundOf = (person: string) => person + SOUND
const isSound = (name: string) => name.endsWith(SOUND)
const whose = (name: string) => (isSound(name) ? name.slice(0, -SOUND.length) : name)
const sentBy = (room: Room, name: string) =>
  [...(room.remoteParticipants.get(whose(name))?.trackPublications.values() ?? [])].filter(({ source }) => source === (isSound(name) ? Track.Source.Microphone : Track.Source.Camera)) as RemoteTrackPublication[]

/** Whoever turned it off themselves sends nothing, and nothing is wrong. */
const switchedOff = (room: Room, name: string) => sentBy(room, name).some(({ isMuted }) => isMuted)

/** One picture or sound, from the beginning. */
async function fetchAnew(room: Room, name: string) {
  const pictures = sentBy(room, name).filter(({ isMuted }) => !isMuted)
  for (const one of pictures) one.setSubscribed(false)
  await wait(300)
  for (const one of pictures) one.setSubscribed(true)
}

/** After a break the media server sometimes stays silent. Then only a new connection helps. */
async function checkPictures(room: Room, before: string[]) {
  let last = await pictures(room)
  const fetched = new Set<string>()
  const still = new Map<string, number>()
  for (let look = 0; look < 10; look++) {
    await wait(2000)
    if (live?.room !== room) return
    if (room.state !== ConnectionState.Connected) continue
    const now = await pictures(room)
    for (const person of new Set([...before, ...now.keys()])) {
      const stands = now.has(person)
        ? now.get(person) !== -1 && now.get(person) === last.get(person)
        : room.remoteParticipants.has(whose(person)) && !switchedOff(room, person)
      still.set(person, stands ? (still.get(person) ?? 0) + 1 : 0)
    }
    const stuck = [...still].filter(([, times]) => times >= 3).map(([person]) => person)
    // While others move, this line is fine, and it's the line of that one person, or only this one picture.
    if (stuck.length && [...now].some(([person, frames]) => isSound(person) === isSound(stuck[0]) && frames > (last.get(person) ?? 0))) {
      for (const person of stuck) if (!fetched.has(person)) { fetched.add(person); still.set(person, 0); void fetchAnew(room, person) }
    } else if (stuck.length) {
      if (repairs++ < 3) await recover()
      return
    }
    last = now
  }
}

/** A call between two people is over when one leaves, but not when their connection breaks for a moment. */
async function endWhenAlone(room: Room, patience = 0) {
  const now = call.get(), me = userOf(room.localParticipant.identity)
  // It still rings at the other one's. Their own line can have broken, or their phone handed it over to their laptop.
  if (awaits === turn && !now?.since) return
  // From now on, and not since this one's own line broke: theirs can have broken with it, and come back a little later.
  const from = performance.now()
  aloneSince ??= from
  while (now?.direct && live?.room === room && ![...room.remoteParticipants.values()].some((one) => belongs(one) && userOf(one.identity) !== me)) {
    const { members: there } = await run<{ members: { user: string }[] }>('calls.members', { room: now.room }).catch(() => ({ members: [{ user: '' }] }))
    // Not how many: right after a break this device may not be among them again yet.
    if (!there.some(({ user }) => user !== me)) {
      if (live?.room !== room) return
      if (performance.now() - from >= patience) {
        say('The call ended.')
        return leaveCall()
      }
    }
    if (live?.room === room && performance.now() - (aloneSince ??= performance.now()) > COMES_BACK) {
      say('The call was cut off.', 'error')
      return leaveCall()
    }
    await wait(800)
  }
}

/** For so long the other one's connection can be gone. That they're still in the call is the server's word, and
 *  meanwhile the microphone is on. */
const COMES_BACK = 120_000
/** Also if this one's own connection is made anew in between. */
let aloneSince: number | null = null

/** The user's own laptop is nobody else. */
const hasCompany = (room: Room) => [...room.remoteParticipants.values()].some((one) => belongs(one) && userOf(one.identity) !== userOf(room.localParticipant.identity))

/** Everybody else has left a group's call. Whoever put the phone down would be heard by anybody who joins later. */
async function leaveWhenLeft(room: Room) {
  while (live?.room === room && !hasCompany(room)) {
    if (performance.now() - (aloneSince ??= performance.now()) > COMES_BACK) {
      say('Everybody else has left the call.')
      return leaveCall()
    }
    await wait(1000)
  }
}

/** A laptop that slept comes back into a group's call that everybody has left, or left for another one. */
async function leaveWhenOver(room: Room, words?: string) {
  await seeWhetherOver(room, words)
  // One that broke once more in the meantime asks again.
  if (live?.room !== room) return
  unsure = false
  // Only the user's own laptop is there, or somebody whom the server names and nobody hears.
  if (!call.get()?.direct && call.get()?.since) void leaveWhenLeft(room)
}

/** Nobody has looked yet whether the others are still there, after a break. */
let unsure = false

async function seeWhetherOver(room: Room, words = 'The call ended while you were away.') {
  // Right after a break the news of who is in it are still on their way. And somebody whose phone has died stays
  // on the lists for half a minute.
  const listed = Date.now() + 60_000
  for (let times = 0; times < 4; times++) {
    await wait(2000)
    const now = call.get()
    if (!now || now.direct || live?.room !== room) return
    if ([...room.remoteParticipants.values()].some(belongs)) {
      if (Date.now() > listed || now.seats.some((seat) => !seat.me && seat.open && !seat.away)) return
      times = -1
      continue
    }
    if (room.state !== ConnectionState.Connected) continue
    const { others, running, there } = await run<{ others: number; running: string | null; there: string[] }>('calls.members', { room: now.room }).catch(() => ({ others: 1, running: null, there: [] }))
    if (others && Date.now() < listed) times = -1
    if (live?.room !== room || others) continue
    if (running && running !== now.call && there.some(wasIn)) return void attempt(joinCall({ ...now, id: now.room }, wanted.camera, { mic: wanted.mic, rings: false, into: running, moves: true }))
    if (times < 3) continue
    say(words)
    const ring = refused
    await leaveCall()
    // It rings now, if it still does for the others.
    if (ring?.room === now.room && ring.until > Date.now() && !call.get()) ringing.set((all) => [...all, ring])
    return
  }
}

async function drop() {
  const old = live
  live = null
  if (!old) return
  // LiveKit does that for those which it knows. This is by what was really sent.
  for (const track of [...opened, ...old.sent]) track.stop()
  // Leaving the page's room object also removes what plays sound.
  old.room.remoteParticipants.forEach((person) => person.trackPublications.forEach(({ track }) => track && takeOff(track)))
  // The server can break the connection whenever it likes. What was heard before that doesn't play again.
  if (call.get()) heardBefore = { call: call.get()!.call, all: await heardBy(old.worker) ?? heardBefore?.all }
  await old.room.disconnect().catch(() => {})
  old.worker.terminate()
}

let heardBefore: { call: string; all: unknown } | null = null
/** Which frames this worker let through. Not for long: a worker that hangs mustn't hold up the call. */
const heardBy = (worker: Worker) => new Promise<unknown>((done) => {
  worker.addEventListener('message', ({ data }) => data?.kind === 'heard' && done(data.data))
  worker.postMessage({ kind: 'heard' })
  setTimeout(done, 500)
})

async function hangUp() {
  turn++
  facing = undefined
  forgetShared()
  starting = false
  recovering = false
  known = []
  sending = 0
  aloneSince = null
  refused = null
  toldOfMine = false
  heardBefore = null
  missing.clear()
  members = new Set()
  away = new Set()
  unseen.theirs = unseen.mine = false
  watched = null
  call.set(null)
  await drop()
}

let leaving: Promise<unknown> = Promise.resolve()
/** Here it's over at once. `leaving` is when the server knows, too. */
function goodbye() {
  leaving = run('calls.leave').catch(() => {})
  return hangUp()
}
export async function leaveCall() {
  await goodbye()
  await leaving
}

/** While a call is still being made, a button only says what the person wants. Off counts at once. */
const later = (change: Partial<Call>) => {
  if (live && !starting && !remakes()) return false
  call.set((now) => now && { ...now, ...change })
  return true
}

/** What is pressed while the one before is still at work counts. */
const pressed = { mic: 0, camera: 0 }
/** Which call was muted because of a call of the phone. */
let held = -1
/** What the person presses. That counts after a call of the phone, too. */
export function setMic(on: boolean) {
  held = -1
  return micGoes(on)
}
async function micGoes(on: boolean) {
  if (!on) muted.mic++
  const press = ++pressed.mic
  wanted.mic = on
  if (later({ mic: on }) && (on || !live)) return
  const { room } = live!
  await attempt(whileSwitching(turnMic(room, on)).catch((error) => {
    // The new connection has taken its place, and switches on what is wanted.
    if (on && live?.room !== room) return
    if (on && press === pressed.mic) wanted.mic = false
    throw { message: whyNot('microphone', error) }
  }))
  look()
}

export async function setCamera(on: boolean) {
  if (!on) muted.camera++
  const press = ++pressed.camera
  wanted.camera = on
  if (later({ camera: on }) && (on || !live)) return
  const { room } = live!
  await attempt(whileSwitching(turnCamera(room, on)).catch((error) => {
    if (on && live?.room !== room) return
    if (on && press === pressed.camera) wanted.camera = false
    throw { message: whyNot('camera', error) }
  }))
  look()
}

export async function setScreen(on: boolean) {
  if (recovering && !on) {
    forgetShared()
    call.set((now) => now && { ...now, screen: false })
  }
  if (!on) {
    goesOut(...SCREEN).forEach((track) => track.stop())
    if (live) await whileSwitching(live.room.localParticipant.setScreenShareEnabled(false)).catch(() => {})
    forgetShared()
    return look()
  }
  // Someone who presses it as soon as the call stands. The system doesn't let the app wait for long.
  for (let tries = 0; call.get() && (starting || remakes()) && tries < 60; tries++) await wait(50)
  if (!call.get()) return
  if (!live || starting || remakes()) return say('The call is still connecting. You can share your screen in a moment.')
  const { room } = live
  if (choosing || room.localParticipant.isScreenShareEnabled) return
  choosing = true
  // The picker can stay open longer than the call, and nobody means to show their screen in the next one.
  const mine = call.get()?.call
  const here = () => call.get()?.call === mine
  let tracks: LocalTrack[] = []
  try {
    tracks = await room.localParticipant.createScreenTracks({ audio: { restrictOwnAudio: true } })
    if (!here()) return
    forgetShared()
    for (const { source, mediaStreamTrack } of tracks) shared.push({ source, track: mediaStreamTrack.clone() })
    try {
      if (live?.room === room) await whileSwitching(Promise.all(tracks.map((track) => room.localParticipant.publishTrack(track))))
    } catch (error) {
      // Most often the connection broke, and the choice needn't be made again for that.
      console.warn('The screen isn’t shared yet', error)
      // From here on only copies go out, and nobody would stop these: the system said for ever that the screen is seen.
      tracks.forEach((track) => track.stop())
      const same = () => here() && live?.room === room && !recovering && !live.rebuilt
      await wait(500)
      for (let tries = 0; same() && room.state !== 'connected' && tries < 60; tries++) await wait(500)
      if (same()) await whileSwitching(Promise.all(shared.filter(({ source }) => !room.localParticipant.getTrackPublication(source)).map(({ source, track }) => room.localParticipant.publishTrack(track.clone(), { source }))))
    }
    // There's a new connection by now, or one that is just being made: that one shares it by itself.
    if (here() && live && live.room !== room && !recovering) await shareAgain(live.room)
  } catch (error) {
    if (here()) forgetShared()
    // Closing the system's picker isn't a mistake.
    if (['NotAllowedError', 'AbortError'].includes((error as Error)?.name)) return
    console.warn('Sharing the screen failed', error)
    if (here()) say('Your screen couldn’t be shared. Try again.', 'error')
  } finally {
    choosing = false
    if (!here() || live?.room !== room) tracks.forEach((track) => track.stop())
    look()
  }
}
let choosing = false

/** What the person shares, for a new connection. Nobody but them can choose it again. It ends when they stop it in the system. */
const shared: { source: Track.Source; track: MediaStreamTrack }[] = []
const forgetShared = () => shared.splice(0).forEach(({ track }) => track.stop())
async function shareAgain(room: Room) {
  for (const { source, track } of shared) {
    if (track.readyState !== 'live') continue
    const again = () => room.localParticipant.publishTrack(track.clone(), { source })
    await again().catch(async () => { await wait(1000); if (live?.room === room && track.readyState === 'live') await again() }).catch((error) => console.warn('Sharing again failed', error))
  }
}

export const canShareScreen = Boolean(navigator.mediaDevices?.getDisplayMedia) && !/Android|iPhone|iPad/.test(navigator.userAgent)

/** Switched off while another camera was being opened. LiveKit only mutes that one, and its light would stay on. */
const darkIfOff = (camera: LocalTrack) => !wanted.camera && camera.mediaStreamTrack.stop()
export async function flipCamera() {
  const { room } = live ?? {}
  const camera = room?.localParticipant.getTrackPublication(Track.Source.Camera)?.videoTrack, at = turn
  if (!room || !camera) {
    // The connection is just being made anew, and the camera opens with it.
    if (call.get() && wanted.camera) facing = facing === 'environment' ? 'user' : 'environment'
    return
  }
  const { resolution } = VideoPresets.h720
  const next = camera.mediaStreamTrack.getSettings().facingMode === 'user' ? 'environment' : 'user'
  await camera.restartTrack({ resolution, facingMode: next }).then(() => {
    darkIfOff(camera)
    // Whoever has hung up since begins the next call with the usual one.
    if (turn === at) facing = next
  }, async (error) => {
    if (live?.room !== room) return
    say(whyNot('camera', error), 'error')
    // The first one has been stopped for it.
    await camera.restartTrack({ resolution, facingMode: next === 'user' ? 'environment' : 'user' }).catch(() => letGo(room, 'videoinput'))
  })
}

export const devices = (kind: MediaDeviceKind) => Room.getLocalDevices(kind, false).catch(() => [] as MediaDeviceInfo[])
/** Neither the new device nor the old one opens. Then the button has to say that nobody hears or sees this person. */
async function letGo(room: Room, kind: MediaDeviceKind) {
  if (live?.room !== room) return
  const mic = kind === 'audioinput'
  wanted[mic ? 'mic' : 'camera'] = false
  await (mic ? mute(Track.Source.Microphone, room.localParticipant.setMicrophoneEnabled(false)) : turnCamera(room, false)).then(undefined, () => {})
  look()
}
/** Nobody pressed anything, so nobody is told if that one can't be opened. But LiveKit has stopped the one before by then, and the button would go on saying that it's on. */
async function goesTo(room: Room, kind: MediaDeviceKind, id: string) {
  const source = kind === 'audioinput' ? Track.Source.Microphone : Track.Source.Camera
  const before = kind === 'audiooutput' ? undefined : room.localParticipant.getTrackPublication(source)?.track?.mediaStreamTrack.getSettings().deviceId
  await room.switchActiveDevice(kind, id).catch(() => kind === 'audiooutput' ? undefined : room.switchActiveDevice(kind, before ?? 'default').catch(() => letGo(room, kind)))
}
/** Whether another device of this person is in the call there. This one can still be listed for a moment after hanging up. */
export const isThereToo = (members: { user: string; device: string }[]) => members.some(({ user, device }) => user === app.get().user_id && device !== app.get().device_id)
export const chosen = (kind: MediaDeviceKind) => (live ? live.room.getActiveDevice(kind) : picked.get()[kind])

/** Nobody looks at anything in such a call. */
export const onlyVoices = (now: Call) => !now.camera && !now.seats.some((seat) => seat.camera || seat.screen)
/** What the person pressed in this call, until a headset comes or goes. */
let speaker: { turn: number; loud?: boolean; headsets: string } = { turn: -1, headsets: '' }
/**
 * An Android phone lists its speaker and the one at the ear as microphones, and by itself takes the loud one:
 * everybody around would hear the call. So a call without pictures begins at the ear, as the phone's own do.
 * With a headset the system decides.
 */
async function route() {
  const room = live?.room
  if (!window.NacreScreen || !room?.localParticipant.getTrackPublication(Track.Source.Microphone)?.track) return
  // The connection can be made anew in the middle of a call.
  if (speaker.turn !== turn) speaker = { turn, headsets: '' }
  const all = await devices('audioinput')
  const now = call.get()
  if (live?.room !== room || !now) return
  
  const ear = all.find(({ label }) => /earpiece/i.test(label))?.deviceId
  const loud = all.find(({ label }) => /speakerphone/i.test(label))?.deviceId
  const headsets = all.map((one) => one.deviceId).filter((id) => ![ear, loud, 'default'].includes(id)).sort().join()
  // Earphones with a wire take the place of the one at the ear.
  if (!loud || (!ear && !headsets)) return void (now.loud !== undefined && call.set({ ...now, loud: undefined }))
  if (headsets !== speaker.headsets) speaker = { turn, headsets }
  const mine = picked.get().audioinput
  // Chosen in the window with the devices.
  const byHand = speaker.loud === undefined && mine && mine !== 'default' && all.some((one) => one.deviceId === mine)
  const next = byHand ? mine : speaker.loud ? loud : headsets || !ear ? 'default' : speaker.loud === false || onlyVoices(now) ? ear : loud
  if (room.getActiveDevice('audioinput') !== next) {
    await whileSwitching(goesTo(room, 'audioinput', next).then(async () => {
      // While it's muted, LiveKit only remembers the new one, and the sound stays where it was.
      const track = room.localParticipant.getTrackPublication(Track.Source.Microphone)?.track
      if (track?.isMuted) await (track as LocalAudioTrack).restartTrack()
    })).catch(() => {})
  }
  if (live?.room === room) call.set((now) => now && { ...now, loud: room.getActiveDevice('audioinput') === loud, headset: Boolean(headsets) && ![loud, ear].includes(room.getActiveDevice('audioinput')) })
}
export async function setLoud(loud: boolean) {
  if (speaker.turn !== turn) speaker = { turn, headsets: '' }
  speaker.loud = loud
  await route()
}
if (window.NacreScreen) {
  let voices = true
  call.subscribe(() => {
    const now = call.get()
    if (!now || voices === onlyVoices(now)) return
    voices = !voices
    // Whoever holds the phone in front of them can't have it at the ear, and the button for the speaker goes with the first picture.
    if (!voices && speaker.loud === false) speaker.loud = undefined
    void route()
  })
  // Earbuds that are put in during the call. Until the person allows it, the page doesn't see them.
  window.nacreDevices = (went) => {
    // As it begins, the call asks by itself. And whoever takes some off isn't asked about others.
    if (live && call.get()?.status !== 'connecting') void (went ? Promise.resolve() : headsetAllowed()).then(route)
  }
  // Or while something else was in front, where nobody can be asked.
  document.addEventListener('visibilitychange', () => { if (!document.hidden && headsetWaited()) window.nacreDevices?.() })
  
  /** The phone's own calls take the microphone, and nobody in this one would know why it's quiet. */
  window.nacrePhoneCall = (on) => {
    onPhone = on
    if (live) sound(live.room)
    if (on && call.get() && wanted.mic) {
      held = turn
      void micGoes(false)
      say('You’re on a phone call, so this one is muted until that ends.')
    } else if (!on && held === turn) {
      held = -1
      if (wanted.mic) return
      void micGoes(true).then(() => wanted.mic && say('Your microphone is on again.'))
    }
  }
}
/** Whether the person chose one, and the list has no entry for what the system uses. A Mac has none, and no system has one for cameras. */
export const canGoBack = (kind: MediaDeviceKind, all: MediaDeviceInfo[]) => Boolean(picked.get()[kind]) && !all.some((one) => one.deviceId === 'default')
export async function choose(kind: MediaDeviceKind, id: string) {
  // Back to what the system uses, where nothing of that name can be asked for.
  const back = id === 'default' && canGoBack(kind, await devices(kind))
  const keep = () => {
    const { [kind]: _, ...others } = picked.get()
    picked.set(back ? others : { ...others, [kind]: id })
  }
  const refused = (error: unknown) => {
    say(kind === 'audiooutput' ? 'This speaker can’t be used right now.' : whyNot(kind === 'audioinput' ? 'microphone' : 'camera', error), 'error')
    return false
  }
  // The call is still being made. It takes them once it's there.
  if (!live) return keep()
  const { room } = live
  const source = kind === 'audioinput' ? Track.Source.Microphone : Track.Source.Camera
  const before = kind === 'audiooutput' ? undefined : room.localParticipant.getTrackPublication(source)?.track?.mediaStreamTrack.getSettings().deviceId
  const goes = back ? room.switchActiveDevice(kind, kind === 'audiooutput' ? '' : id, false).then(() => true) : room.switchActiveDevice(kind, id)
  const works = await goes.catch(async (error) => {
    refused(error)
    if (kind === 'audiooutput') return false
    // LiveKit has stopped the one before, and goes on asking for this one.
    await room.switchActiveDevice(kind, before ?? chosen(kind) ?? 'default').catch(() => letGo(room, kind))
    return false
  })
  if (!works) return
  const camera = kind === 'videoinput' && room.localParticipant.getTrackPublication(source)?.track
  if (camera) darkIfOff(camera)
  keep()
  if (kind === 'audioinput') {
    speaker.loud = undefined
    void route()
  }
  if (kind === 'videoinput') facing = undefined
}
