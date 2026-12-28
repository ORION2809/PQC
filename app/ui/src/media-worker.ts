/**
 * LiveKit's decrypting worker, told to trust the media server with less.
 *
 * The media server says which tracks are encrypted, and LiveKit plays the others as they come. It
 * could put its own sound under a contact's name that way. Here every track that comes in counts as
 * encrypted: what doesn't open with the sender's key is never played. And a frame plays once, or
 * the server could play again what someone said earlier in the call.
 */
import 'livekit-client/e2ee-worker'
import { Once, type Stamp, stampOf } from './frames'

type Frame = { data: ArrayBuffer }
type Pipe = { person: string; track: string }
type Data = { participantIdentity: string; trackId: string; previousTrackId?: string; operation?: string; readableStream?: ReadableStream<Frame>; writableStream?: WritableStream<Frame> }
type Transformer = { options: { kind: string } & Data; readable: ReadableStream<Frame>; writable: WritableStream<Frame> }

const people = new Map<string, Once>()
const pipes = new Set<Pipe>()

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

const SEALED = { encrypted: true, hasPacketTrailer: false }
const page = self as unknown as { onmessage: (event: { data: { kind: string; data: Data } }) => void; onrtctransform?: (event: { transformer: Transformer }) => void }

const onmessage = page.onmessage
page.onmessage = ({ data: { kind, data } }) => {
  if (kind === 'decode' && data.readableStream && data.writableStream) {
    const { readable, writable } = guarded({ person: data.participantIdentity, track: data.trackId }, data.readableStream, data.writableStream)
    data = { ...data, ...SEALED, readableStream: readable, writableStream: writable }
  } else if (kind === 'setEncrypted' || (kind === 'updateCodec' && data.operation !== 'encode')) {
    // A line that was used before can carry someone else now.
    for (const pipe of pipes) {
      if (pipe.track === (data.previousTrackId ?? data.trackId)) Object.assign(pipe, { person: data.participantIdentity, track: data.trackId })
    }
    data = { ...data, ...SEALED }
  }
  onmessage({ data: { kind, data } })
}

const onrtctransform = page.onrtctransform
if (onrtctransform) {
  page.onrtctransform = ({ transformer }) => {
    const { options, readable, writable } = transformer
    if (options.kind !== 'decode') return onrtctransform({ transformer })
    onrtctransform({ transformer: { options: { ...options, ...SEALED }, ...guarded({ person: options.participantIdentity, track: options.trackId }, readable, writable) } })
  }
}
