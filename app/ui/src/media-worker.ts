/**
 * LiveKit's decrypting worker, told to trust the media server with less.
 *
 * The media server says which tracks are encrypted, and LiveKit plays the others as they come. It
 * could put its own sound under a contact's name that way. Here every track that comes in counts as
 * encrypted: what doesn't open with the sender's key is never played. And a frame plays once, or
 * the server could play again what someone said earlier in the call.
 */
import 'livekit-client/e2ee-worker'
import { canBeNumbered, Once, onceMore, type Stamp, stampOf } from './frames'

type Frame = { data: ArrayBuffer }
type Pipe = { person: string; track: string }
type Data = { participantIdentity: string; trackId: string; keyIndex?: number; previousTrackId?: string; operation?: string; readableStream?: ReadableStream<Frame>; writableStream?: WritableStream<Frame> }
type Transformer = { options: { kind: string } & Data; readable: ReadableStream<Frame>; writable: WritableStream<Frame> }

let people = new Map<string, Once>()
const pipes = new Set<Pipe>()
/** Names of tracks that LiveKit has given to a line which stays silent. */
const unclear = new Set<string>()

/**
 * LiveKit finds what opens a line by the name of its track, and the media server gives the names. With one
 * name for two lines, what one person says would play as the other's. So their own name is part of it here.
 */
const named = (person: string, track: string) => `${track} of ${person}`

/** The stamp is behind the encrypted frame and counts only once the frame could be opened. */
function guarded(pipe: Pipe, readable: ReadableStream<Frame>, writable: WritableStream<Frame>) {
  const stamps = new WeakMap<Frame, Stamp>()
  pipes.add(pipe)
  const before = new TransformStream<Frame, Frame>({
    transform(frame, to) {
      const stamp = stampOf(frame.data)
      if (stamp) stamps.set(frame, stamp)
      to.enqueue(frame)
    },
  })
  const after = new TransformStream<Frame, Frame>({
    transform(frame, to) {
      const stamp = stamps.get(frame)
      if (stamp) {
        const once = people.get(pipe.person) ?? new Once()
        people.set(pipe.person, once)
        if (!once.first(stamp)) return
      }
      to.enqueue(frame)
    },
  })
  readable.pipeTo(before.writable).catch(() => {})
  after.readable.pipeTo(writable).catch(() => {}).finally(() => pipes.delete(pipe))
  return { readable: before.readable, writable: after.writable }
}

/**
 * LiveKit makes the number that each frame is sealed with from its stream and its time. Without the time that would be
 * one number for all frames under one key, and the media server could read along. So such a frame stays here.
 */
function numbered(readable: ReadableStream<Frame>) {
  return readable.pipeThrough(new TransformStream<Frame, Frame>({
    transform(frame, to) {
      if (canBeNumbered(frame)) to.enqueue(frame)
    },
  }))
}

const SEALED = { encrypted: true, hasPacketTrailer: false }
const page = self as unknown as { onmessage: (event: { data: { kind: string; data: Data } }) => void; onrtctransform?: (event: { transformer: Transformer }) => void }

/** A line that was used before can carry someone else now. `null` if nobody can say which line is meant. */
function used(before: string, person: string, track: string): string | null {
  // Two lines can have one name also with the same person: one of them would go on under it, and carry the next one.
  const lines = [...pipes].filter((pipe) => pipe.track === before)
  if (lines.length !== 1 || unclear.has(before)) {
    // LiveKit goes by the new name all the same. That means this line from now on, whoever else has it.
    unclear.add(track)
    return null
  }
  const name = named(lines[0].person, before)
  Object.assign(lines[0], { person, track })
  return name
}

const onmessage = page.onmessage
page.onmessage = ({ data: { kind, data } }) => {
  // A new connection of the same call goes on from where the last one was.
  if (kind === 'heard') return postMessage({ kind, data: people })
  // The app sends no data. LiveKit would answer the server's questions by itself, with words that the server picks
  // under this device's key.
  if (kind === 'encryptDataRequest' || kind === 'decryptDataRequest') return
  // LiveKit takes the key away a moment after it was told to, and until then old frames would still open.
  if (kind === 'key is over') return void setTimeout(() => people.get(data.participantIdentity)?.forget(data.keyIndex!), 8_000)
  if (kind === 'heard before') return void (people = onceMore(data as unknown as Map<string, Once>))
  const { participantIdentity: person, trackId: track } = data ?? {}
  const own = { trackId: named(person, track) }
  if (kind === 'encode' && data.readableStream) data = { ...data, readableStream: numbered(data.readableStream) }
  if (kind === 'decode' && data.readableStream && data.writableStream) {
    const { readable, writable } = guarded({ person, track }, data.readableStream, data.writableStream)
    data = { ...data, ...SEALED, ...own, readableStream: readable, writableStream: writable }
  } else if (kind === 'setEncrypted' || (kind === 'updateCodec' && data.operation !== 'encode')) {
    const previousTrackId = data.previousTrackId === undefined ? undefined : used(data.previousTrackId, person, track)
    if (previousTrackId === null) return
    data = { ...data, ...SEALED, ...own, previousTrackId }
  } else if (kind === 'removeTransform') data = { ...data, ...own }
  onmessage({ data: { kind, data } })
}

const onrtctransform = page.onrtctransform
if (onrtctransform) {
  page.onrtctransform = ({ transformer }) => {
    const { options, readable, writable } = transformer
    if (options.kind !== 'decode') return onrtctransform({ transformer: { options, readable: numbered(readable), writable } })
    const { participantIdentity: person, trackId: track } = options
    onrtctransform({ transformer: { options: { ...options, ...SEALED, trackId: named(person, track) }, ...guarded({ person, track }, readable, writable) } })
  }
}
