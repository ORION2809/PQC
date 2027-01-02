/** Files: opening encrypted ones, and getting ones ready to send. All of it happens on the device. */
import { useEffect, useState, useSyncExternalStore } from 'react'
import { run } from './engine'
import { cleaned, cleanVideo, isOnlySound, isPlaylist, kindOf, moves, plainName, safeType, saysMore, sizeOf, scaleFor } from './pictures'
import { connection, fileKey as keyOf, filesAway, notHere, type FileAway } from './store'
import { stayAwake } from './awake'
import { APPLE_TOUCH, PHONE } from './system'
import type { MediaSource } from './types'

/** `list`: it names other files, and nothing plays it. */
type Opened = { blob: Blob; size: ReturnType<typeof sizeOf>; list?: boolean }
type Kept = { url: Promise<string>; file: Opened | null; uses: number; wanted?: boolean }
const open = new Map<string, Kept>()
/** Goes up when everything is forgotten, so that an answer that comes later isn't kept. */
let life = 0

/** Decrypted files stay in memory up to this many bytes. Chromium writes more than that to the disk, unencrypted. */
const ROOM = PHONE ? 32e6 : 256e6
/** A picture of a few kilobytes can take gigabytes when it's drawn. A phone's best camera makes 50 million points. */
const DRAWN = 64e6
/** Many small ones stand in a chat at once, and nobody has asked for them. */
export const DRAWN_SMALL = 4e6
/** A picture without a small one shows by itself up to this size. */
export const COMES_BY_ITSELF = 2e6
const FACE = 16e6

let asked = false
export const useDeletedThere = (source: MediaSource) => useSyncExternalStore((change) => notHere.subscribe(change), () => notHere.get().get(keyOf(source)) === true)
export function useNotHere(source: MediaSource): boolean {
  useEffect(() => {
    if (asked) return
    asked = true
    const mine = life
    run<FileAway[]>('media.waiting').then((all) => { if (mine === life) filesAway(all) }, () => {})
  }, [])
  // Only the one that changed is drawn again: on some days there are a thousand.
  const key = keyOf(source)
  return useSyncExternalStore((change) => notHere.subscribe(change), () => notHere.get().has(key))
}

function keep(key: string, get: () => Promise<Opened>): Kept {
  const known = open.get(key)
  if (known) {
    // The newest stand last.
    open.delete(key)
    open.set(key, known)
    return known
  }
  const mine = life
  const kept: Kept = { url: Promise.resolve(''), file: null, uses: 0 }
  kept.url = get().then((file) => {
    if (mine !== life) throw { code: 'locked', message: 'Nacre was locked.' }
    kept.file = file
    trim(kept)
    // Nobody lets go of one that was only saved or sent on.
    setTimeout(() => mine === life && trim(), 60_000)
    return URL.createObjectURL(file.blob)
  })
  open.set(key, kept)
  kept.url.catch(() => open.get(key) === kept && open.delete(key))
  return kept
}

function trim(newest?: Kept) {
  let bytes = [...open.values()].reduce((sum, { file }) => sum + (file?.blob.size ?? 0), 0)
  for (const [key, kept] of open) {
    if (bytes <= ROOM) return
    if (kept.uses || !kept.file || kept === newest) continue
    bytes -= kept.file.blob.size
    drop(key, kept)
  }
}

function drop(key: string, { url }: Kept) {
  open.delete(key)
  url.then(URL.revokeObjectURL, () => {})
}

/** Where somebody stopped listening, until the app is closed. */
export const heardUntil = new Map<string, number>()
export function forgetMedia() {
  heardUntil.clear()
  life++
  open.forEach((kept, key) => drop(key, kept))
  asked = false
  notHere.set(new Map())
}

/** `unasked` is what nobody opened. It has to be small, and there's only so much of it in a day. */
async function fetched(source: MediaSource, mime?: string, size?: number, unasked = false, of?: string): Promise<Opened> {
  const { data } = await run<{ data: string }>('media.get', { source, size, unasked, of })
  // Letter by letter: made from the text at once, a list of all its letters would be there for a moment, and a
  // video fills the memory of a small phone with that.
  const letters = atob(data)
  const bytes = new Uint8Array(letters.length)
  for (let at = 0; at < letters.length; at++) bytes[at] = letters.charCodeAt(at)
  return { blob: new Blob([bytes], { type: safeType(mime) }), size: sizeOf(bytes), list: isPlaylist(bytes) }
}
const file = (source: MediaSource, mime?: string, size?: number, unasked?: boolean) => keep(keyOf(source), () => fetched(source, mime, size, unasked))
/** `size` is what the message says. */
export const mediaUrl = (source: MediaSource, mime?: string, size?: number): Promise<string> => {
  const kept = file(source, mime, size)
  kept.wanted = true
  return kept.url
}

/** A film was closed before it was here. On a slow line the next one would share the way with it. */
export function letGo(source: MediaSource) {
  const key = keyOf(source)
  const kept = open.get(key)
  if (!kept || kept.file || kept.uses || kept.wanted) return
  // It can be too late to stop it. What arrives then would stay in the memory until the app is closed, and not go with the lock.
  drop(key, kept)
  void run('media.stop', { source }).catch(() => {})
}

const NO_SOUND = { code: 'forbidden', message: 'This isn’t a sound or a video.' }
/** The same for something that is played. What its message calls it doesn't count, nor what it was opened as before. */
export async function playUrl(source: MediaSource, mime?: string, size?: number): Promise<string> {
  const kept = file(source, mime, size)
  kept.wanted = true
  const url = await kept.url
  if (kept.file?.list !== false) throw NO_SOUND
  return url
}

/** Keeps a file while something plays it. */
export function hold(source: MediaSource): () => void {
  const kept = open.get(keyOf(source))
  if (!kept) return () => {}
  kept.uses++
  return () => { kept.uses-- }
}

/** Something to show for as long as it's on the screen. A picture that claims an absurd size isn't drawn. */
function useKept(key: string | null, get: () => Kept, picture: boolean, drawn = DRAWN) {
  const [state, setState] = useState<{ url: string | null; failed: boolean; why?: string }>({ url: null, failed: false })
  useEffect(() => {
    let current = true
    let again = 0
    let stop = () => {}
    setState({ url: null, failed: false })
    if (key === null) return
    let kept: Kept
    // On a bad connection it says that it didn't load, and goes on trying. Only a file that the
    // server doesn't have any more is gone, or one that isn't what its message says.
    const load = (tries: number) => {
      const mine = (kept = get())
      mine.uses++
      mine.url.then(
        (url) => {
          const size = mine.file?.size
          const fits = picture ? size && size.width * size.height <= drawn : mine.file?.list === false
          if (current) setState(fits ? { url, failed: false } : { url: null, failed: true, why: picture && size ? 'large' : undefined })
        },
        (problem) => {
          if (!current) return
          setState({ url: null, failed: true, why: problem?.code })
          if (['not_found', 'forbidden', 'too_big', 'locked', 'broken', 'another_picture'].includes(problem?.code)) return
          const next = (tries: number) => {
            stop()
            clearTimeout(again)
            mine.uses--
            load(tries)
          }
          // Enough for one day. A file in a chat comes by itself on the next one, and a face only if it's asked for.
          if (problem?.code === 'later') return void (again = window.setTimeout(() => next(0), 3_600_000))
          again = window.setTimeout(() => next(tries + 1), Math.min(60_000, 3000 * 2 ** tries))
          // Whoever has it in front of them was told that it opens as soon as there's a connection.
          let was = connection.get()
          stop = connection.subscribe(() => {
            const [before, now] = [was, connection.get()]
            was = now
            if (now === 'online' && before !== now) next(0)
          })
        },
      )
    }
    load(0)
    return () => {
      current = false
      stop()
      clearTimeout(again)
      kept.uses--
      trim()
    }
    // The key names the source.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, picture, drawn])
  return state
}

export const useMedia = (source: MediaSource | null | undefined, mime: string | undefined, picture: boolean, size?: number, unasked?: boolean, drawn?: number) =>
  useKept(source ? keyOf(source) : null, () => file(source!, mime, size, unasked), picture, drawn)

/** What was sent from here has an address of this device until it's on the server. When that changes, what is on the screen stays there: a film would begin anew. */
export function useSame(...[source, mime, picture, size, unasked, drawn]: Parameters<typeof useMedia>) {
  const [now, setNow] = useState(source)
  const got = useMedia(now, mime, picture, size, unasked, drawn)
  const key = (one: typeof source) => (one ? keyOf(one) : '')
  const stays = key(now) === key(source) || (got.url !== null && key(now).includes('send-queue.localhost') && !key(source).includes('send-queue.localhost') && key(source) !== '')
  useEffect(() => { if (!stays) setNow(source) }, [stays, key(source)])
  return got
}

/** Profile pictures come from anyone, at any size. They are drawn small, one after the other. */
let turn: Promise<unknown> = Promise.resolve()
export const useFace = (url: string | null | undefined, of: string) =>
  useKept(url ? `face ${url} ${of}` : null, () => keep(`face ${url} ${of}`, async () => {
    const { blob, size } = await fetched({ url: url! }, undefined, undefined, true, of)
    if (!size || size.width * size.height > FACE) throw { code: 'too_big', message: 'That picture is too large.' }
    const mine = turn.then(async () => {
      const picture = await createImageBitmap(blob).catch(() => { throw { code: 'broken', message: 'That picture can’t be read.' } })
      const small = await shrink(picture, picture.width, picture.height, Math.min(1024, 256 * (Math.max(size.width, size.height) / Math.min(size.width, size.height))), 0.86)
      picture.close()
      return { blob: small.blob, size: { width: small.width, height: small.height } }
    })
    turn = mine.catch(() => {})
    return mine
  }), true)

export async function toBase64(blob: Blob): Promise<string> {
  const url = await new Promise<string>((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(reader.result as string)
    reader.onerror = () => reject({ code: 'file', message: 'That file can’t be read.' })
    reader.readAsDataURL(blob)
  })
  // Of an empty file some browsers say only “data:”.
  return url.includes(',') ? url.slice(url.indexOf(',') + 1) : ''
}

export type Ready = {
  name: string
  mime: string
  data: string
  width?: number
  height?: number
  duration?: number
  waveform?: number[]
  thumbnail?: string
  thumbnail_width?: number
  thumbnail_height?: number
}

async function shrink(source: CanvasImageSource, width: number, height: number, longest: number, quality: number, shortest?: number, points?: number) {
  const scale = scaleFor(width, height, longest, shortest, points)
  const canvas = document.createElement('canvas')
  canvas.width = Math.max(1, Math.round(width * scale))
  canvas.height = Math.max(1, Math.round(height * scale))
  // Of this one file. The others that were chosen with it still go.
  const problem = { code: 'file', message: 'That picture can’t be read.' }
  const context = canvas.getContext('2d')
  if (!context) throw problem
  context.fillStyle = '#fff'
  context.fillRect(0, 0, canvas.width, canvas.height)
  context.drawImage(source, 0, 0, canvas.width, canvas.height)
  const blob = await new Promise<Blob>((resolve, reject) =>
    canvas.toBlob((blob) => (blob ? resolve(blob) : reject(problem)), 'image/jpeg', quality),
  )
  return { blob, width: canvas.width, height: canvas.height }
}

/** Drawn again. That drops what the camera wrote into it, like the place and the device, and makes it smaller. */
async function redrawn(file: Blob) {
  const picture = await createImageBitmap(file).catch(() => null)
  if (!picture) return null
  try {
    return {
      full: await shrink(picture, picture.width, picture.height, 2560, 0.86, 1080),
      small: await shrink(picture, picture.width, picture.height, 640, 0.72, 320, 1e6),
    }
  } finally {
    picture.close()
  }
}

/** A picture for a profile or a group. Everyone on the server can see it, so nothing else may be in it. */
export async function portrait(file: File): Promise<{ picture: string; mime: string }> {
  const drawn = await redrawn(file)
  if (!drawn) throw { code: 'picture', message: 'Nacre can’t read that picture. Choose a JPEG or a PNG.' }
  return { picture: await toBase64(drawn.small.blob), mime: 'image/jpeg' }
}

/**
 * Gets a file ready to send. Not clean: a picture or video that may still say where and with what
 * it was made.
 */
export async function prepare(file: File, original = false): Promise<{ ready: Ready; clean: boolean }> {
  let mime = file.type || 'application/octet-stream'
  // Before it's read: a long film fills the memory of a phone, and the page would be gone without a word.
  const limit = (await run<number | null>('media.limit').catch(() => null)) ?? 380 * 1024 * 1024
  // A photo gets smaller on its way.
  if (file.size > (mime.startsWith('image/') && !original ? 4 * limit : limit)) throw { code: 'too_big', message: `Files can be up to ${Math.floor(limit / 1024 / 1024)} MB.` }
  const bytes = new Uint8Array(await file.arrayBuffer().catch(() => { throw { code: 'file', message: 'That file can’t be read.' } }))
  const kind = kindOf(bytes)
  // A Mac and Windows take every “.ts” for a film of a television. It can be a program, and such a film begins with this sign.
  if (/^video\/(mp2t|vnd\.dlna\.mpeg-tts)$/.test(mime) && bytes[0] !== 0x47) mime = 'application/octet-stream'
  const video = mime.startsWith('video/') || ((kind === 'mp4' || kind === 'webm') && !mime.startsWith('audio/'))
  // The system doesn't know what a file without an ending is, and then nobody could play it.
  if (video && mime === 'application/octet-stream') mime = `video/${kind}`
  const picture = !video && (mime.startsWith('image/') || (kind !== null && kind !== 'mp4' && kind !== 'webm'))
  const name = original || !(picture || video) ? file.name : plainName(file.name, video ? 'Video' : 'Photo')
  // Voice memos of a phone say where they were made.
  const sound = !video && !picture && kind === 'mp4'
  let clean = original || !(picture || video || sound)
  if (picture && !original) {
    // Drawing would leave only the first picture of one that moves.
    const same = moves(bytes) ? cleaned(bytes) : null
    if (same) return { ready: { name, mime: `image/${kind}`, data: await toBase64(new Blob([same])), ...await stillOf(new Blob([same], { type: `image/${kind}` })) }, clean: true }
    const drawn = moves(bytes) ? null : await redrawn(file)
    if (drawn) {
      const { full, small } = drawn
      const ready = {
        name: name.replace(/\.\w+$/, '') + '.jpg',
        mime: 'image/jpeg',
        data: await toBase64(full.blob),
        width: full.width,
        height: full.height,
        thumbnail: await toBase64(small.blob),
        thumbnail_width: small.width,
        thumbnail_height: small.height,
      }
      return { ready, clean: true }
    }
  }
  let still = video ? await firstFrame(file).catch(() => null) : null
  // A recording without any picture, in the kind of file that films come in. Everybody else would get an empty film.
  if (still && !still.width && still.duration && isOnlySound(bytes)) {
    mime = `audio/${kind}`
    still = { duration: still.duration }
  }
  if ((video || sound) && !original) clean = cleanVideo(bytes)
  // A drawing (SVG), a scan or an iPhone's own format: no device shows it as it is, so it goes as a file that can be saved.
  if (picture && !['jpeg', 'png', 'gif', 'webp', 'bmp'].includes(String(kind)) && mime !== 'image/avif') {
    return { ready: { name: file.name, mime: 'application/octet-stream', data: await toBase64(new Blob([bytes])) }, clean }
  }
  // Without a small one everybody would see a grey box until they press it.
  const long = mime.startsWith('audio/') ? { duration: await lengthOf(file) } : null
  const small = still ?? long ?? (picture ? await stillOf(new Blob([bytes], { type: mime.startsWith('image/') ? mime : `image/${kind}` })) : {})
  return { ready: { name: clean ? name : file.name, mime, data: await toBase64(new Blob([bytes])), ...small }, clean }
}

/** A file that somebody sent, on its way to others. They get it without the place and the device, as with one's own. Not clean: it may still say that. */
export async function sentOn(file: Blob): Promise<{ file: Blob; clean: boolean }> {
  const bytes = new Uint8Array(await file.arrayBuffer())
  const kind = kindOf(bytes)
  if (kind === 'mp4' || kind === 'webm') {
    const clean = cleanVideo(bytes)
    return { file: new Blob([bytes], { type: file.type }), clean }
  }
  if (kind === 'jpeg' && saysMore(bytes)) {
    const drawn = await redrawn(file)
    return { file: drawn?.full.blob ?? file, clean: Boolean(drawn) }
  }
  if (kind === 'heif' || kind === 'tiff') return { file, clean: false }
  const without = cleaned(bytes)
  return { file: without ? new Blob([without], { type: file.type }) : file, clean: Boolean(without) || !['gif', 'png', 'webp'].includes(String(kind)) }
}

/** The small picture that goes along with a photo or a video. For one that is sent on it's drawn anew,
 *  because the one that came with it can show something else. None for a picture that moves by itself in
 *  the chat: a larger one waits until somebody presses it, and everybody would see an empty box until then. */
export async function stillOf(file: Blob): Promise<Partial<Ready>> {
  if (file.type.startsWith('video/')) return firstFrame(file).catch(() => ({}))
  if (!file.type.startsWith('image/')) return {}
  const bytes = new Uint8Array(await file.arrayBuffer())
  const size = sizeOf(bytes)
  const moving = moves(bytes)
  if (moving && bytes.length <= COMES_BY_ITSELF) return size ?? {}
  if (!size || size.width * size.height > DRAWN) return moving && size ? size : {}
  const picture = await createImageBitmap(file).catch(() => null)
  if (!picture) return moving ? size : {}
  try {
    const small = await shrink(picture, picture.width, picture.height, 640, 0.72, 320, 1e6)
    return { width: picture.width, height: picture.height, thumbnail: await toBase64(small.blob), thumbnail_width: small.width, thumbnail_height: small.height }
  } finally {
    picture.close()
  }
}

/** How long a sound is, in milliseconds. Whoever gets it sees that before they play it. */
async function lengthOf(file: Blob): Promise<number | undefined> {
  if (isPlaylist(new Uint8Array(await file.arrayBuffer()))) return undefined
  const audio = document.createElement('audio')
  const url = URL.createObjectURL(file)
  try {
    audio.preload = 'metadata'
    audio.src = url
    await new Promise((resolve) => {
      audio.onloadedmetadata = audio.onerror = resolve
      setTimeout(resolve, 3000)
    })
    return Number.isFinite(audio.duration) && audio.duration > 0 ? Math.round(audio.duration * 1000) : undefined
  } finally {
    URL.revokeObjectURL(url)
  }
}

async function firstFrame(file: Blob): Promise<Partial<Ready>> {
  if (isPlaylist(new Uint8Array(await file.arrayBuffer()))) throw NO_SOUND
  const video = document.createElement('video')
  const url = URL.createObjectURL(file)
  try {
    video.muted = true
    video.playsInline = true
    video.src = url
    await new Promise((resolve, reject) => {
      // An iPhone loads no picture by itself, only once somebody looks for a place in it.
      video.onloadedmetadata = resolve
      video.onerror = reject
      setTimeout(reject, 5000)
    })
    const long = Number.isFinite(video.duration)
    const about = {
      // Nothing here knows this kind of film, and how large it is stood in the message already.
      ...(video.videoWidth && { width: video.videoWidth, height: video.videoHeight }),
      duration: long ? Math.round(video.duration * 1000) : undefined,
    }
    await new Promise((resolve) => {
      video.onseeked = resolve
      video.currentTime = long ? Math.min(0.1, video.duration / 2) : 0.1
      setTimeout(resolve, 4000)
    })
    if (video.readyState < video.HAVE_CURRENT_DATA || !about.width) return about
    const small = await shrink(video, video.videoWidth, video.videoHeight, 640, 0.72)
    return {
      ...about,
      thumbnail: await toBase64(small.blob),
      thumbnail_width: small.width,
      thumbnail_height: small.height,
    }
  } finally {
    URL.revokeObjectURL(url)
  }
}

/** One sound at a time: the next one ends the one before. */
let sounding: HTMLAudioElement | null = null
let hushed = 0
/** What the person wishes for last. Of two that take a moment to load, only the second one plays. */
let wishes = 0
export const askedLast = () => { const mine = ++wishes; return () => wishes === mine }
/** To ask before something plays that took a moment to load: does a call or a recording want silence since? */
export const quietSince = () => { const then = hushed; return () => hushed !== then || VoiceRecorder.running > 0 }
export const hush = () => {
  hushed++
  stop()
}
const stop = () => {
  sounding?.pause()
  document.querySelectorAll<HTMLVideoElement>('.viewer video').forEach((video) => video.pause())
}
/** A film has a sound of its own. */
export const silence = () => { wishes++; sounding?.pause() }
export function plays(sound: HTMLAudioElement) {
  if (sounding !== sound) stop()
  sounding = sound
  // A phone that goes dark holds the page, and the sound ends in the middle.
  const listens = () => stayAwake('listens', PHONE && Boolean(sounding && !sounding.paused))
  sound.addEventListener('pause', listens, { once: true })
  listens()
}
/** Someone listens, watches or speaks, and touches nothing meanwhile. */
export const inUse = () =>
  VoiceRecorder.running > 0 || Boolean(sounding && !sounding.paused) || [...document.querySelectorAll('video')].some((video) => !video.paused && (!video.muted || !!video.closest('.viewer')))

/** What helps when the system doesn't give a microphone or a camera. Allowing it only does if it was that. */
export function whyNot(what: 'microphone' | 'camera', error: unknown): string {
  const name = (error as Error | undefined)?.name ?? ''
  if (['NotFoundError', 'OverconstrainedError'].includes(name)) return `No ${what} was found. Connect one and try again.`
  if (['NotReadableError', 'AbortError'].includes(name)) return `The ${what} doesn’t answer. Another app may be using it.`
  return `Nacre may not use the ${what}. Allow it for Nacre in your system’s settings, and try again.`
}

/** Records a voice message and measures how loud it is over time. */
export class VoiceRecorder {
  static running = 0
  /** Another app has the microphone now, and the rest would be empty. What was said stays. */
  static silenced() {
    VoiceRecorder.now.forEach(({ recorder }) => { if (recorder.state !== 'inactive') recorder.stop() })
  }
  private static now = new Set<VoiceRecorder>()
  private chunks: Blob[] = []
  private levels: number[] = []
  private timer = 0
  private started = performance.now()
  /** When the microphone was last listened to. A computer that sleeps does nothing, and its clocks can go on. */
  private heard = { at: performance.now(), day: Date.now() }
  /** The microphone can go while someone speaks, for example because it was pulled out. */
  private over = 0
  private isStopped: Promise<unknown>
  private constructor(private stream: MediaStream, private recorder: MediaRecorder, private context: AudioContext) {
    this.isStopped = new Promise((done) => recorder.addEventListener('stop', done))
  }

  static async start(onLevel: (level: number) => void): Promise<VoiceRecorder> {
    if (!window.MediaRecorder || !navigator.mediaDevices) throw { code: 'no_recorder', message: 'This system can’t record sound.' }
    // First of all: as soon as the microphone is open the phone takes it for a call, and then no music would stop for it.
    const alone = () => { if (!VoiceRecorder.running) window.NacreScreen?.records?.(false) }
    window.NacreScreen?.records?.(true)
    const stream = await navigator.mediaDevices.getUserMedia({ audio: { echoCancellation: true, noiseSuppression: true } }).catch((error) => {
      alone()
      throw { code: 'microphone', message: whyNot('microphone', error) }
    })
    // AAC first: iPhones play WebM only since iOS 17.4.
    const mimeType = ['audio/mp4;codecs=mp4a.40.2', 'audio/webm;codecs=opus', 'audio/mp4', 'audio/ogg;codecs=opus'].find((type) => MediaRecorder.isTypeSupported(type))
    let context: AudioContext | undefined, voice: VoiceRecorder, meter: AnalyserNode
    try {
      context = new AudioContext()
      voice = new VoiceRecorder(stream, new MediaRecorder(stream, { mimeType, audioBitsPerSecond: 32_000 }), context)
      meter = context.createAnalyser()
      meter.fftSize = 512
      context.createMediaStreamSource(stream).connect(meter)
      voice.recorder.start(250)
    } catch (error) {
      alone()
      stream.getTracks().forEach((track) => track.stop())
      void context?.close()
      throw error
    }
    const samples = new Float32Array(meter.fftSize)
    voice.recorder.ondataavailable = ({ data }) => voice.chunks.push(data)
    voice.recorder.addEventListener('stop', voice.isOver)
    // Somebody calls on the phone, or talks to the phone itself: another app has the microphone now, and the rest would be empty.
    if (APPLE_TOUCH) stream.getAudioTracks()[0]?.addEventListener('mute', () => { if (voice.recorder.state !== 'inactive') voice.recorder.stop() })
    VoiceRecorder.running++
    VoiceRecorder.now.add(voice)
    stayAwake('voice', true)
    voice.timer = window.setInterval(() => {
      // Whoever opens the lid an hour later doesn't speak any more.
      if (voice.slept()) return void (voice.recorder.state !== 'inactive' && voice.recorder.stop())
      voice.heard = { at: performance.now(), day: Date.now() }
      meter.getFloatTimeDomainData(samples)
      const level = Math.min(1, Math.sqrt(samples.reduce((sum, value) => sum + value * value, 0) / samples.length) * 4)
      voice.levels.push(level)
      onLevel(level)
    }, 80)
    return voice
  }

  /** A window that nobody sees is woken less often. */
  private slept = () => Math.max(performance.now() - this.heard.at, Date.now() - this.heard.day) > (document.hidden ? 90_000 : 30_000)
  elapsed = () => (this.over || (this.slept() ? this.heard.at : performance.now())) - this.started
  /** Nothing is recorded any more. Without `cancel` or `finish` before, the microphone is gone. */
  stopped = () => this.over > 0

  /** Once for each recording. Otherwise nothing else could be played any more. */
  private isOver = () => {
    if (this.over) return
    this.over = this.slept() ? this.heard.at : performance.now()
    clearInterval(this.timer)
    VoiceRecorder.running--
    VoiceRecorder.now.delete(this)
    if (!VoiceRecorder.running) window.NacreScreen?.records?.(false)
    stayAwake('voice', VoiceRecorder.running > 0)
    // Otherwise the phone goes on saying that this app listens.
    this.stream.getTracks().forEach((track) => track.stop())
  }

  private ended: Promise<void> | null = null
  private end = () => (this.ended ??= this.stop())
  private async stop() {
    clearInterval(this.timer)
    if (this.recorder.state !== 'inactive') this.recorder.stop()
    // The last piece comes just before that, also when it stopped by itself. A phone whose sound is in use elsewhere
    // may never say so, and what was spoken until then is here already.
    await Promise.race([this.isStopped, new Promise((done) => setTimeout(done, 3000))])
    this.isOver()
    this.stream.getTracks().forEach((track) => track.stop())
    // Nothing waits for that: an iPhone can leave it open for good.
    void this.context.close().catch(() => {})
  }

  cancel = () => this.end()

  async finish(): Promise<Ready> {
    const duration = Math.round(this.elapsed())
    await this.end()
    // Another app can hold the microphone, and then nothing comes. Nobody could play that.
    if (!this.chunks.some((chunk) => chunk.size)) throw { code: 'microphone', message: 'The microphone gave no sound, so there is nothing to send. Try again.' }
    const mime = this.recorder.mimeType.split(';')[0]
    const bars = 60
    const waveform = Array.from({ length: Math.min(bars, this.levels.length) }, (_, bar, all = Math.min(bars, this.levels.length)) => {
      const part = this.levels.slice(Math.floor((bar * this.levels.length) / all), Math.floor(((bar + 1) * this.levels.length) / all))
      return Math.max(0, ...part)
    })
    const name = `Voice message.${mime.includes('mp4') ? 'm4a' : mime.includes('ogg') ? 'ogg' : 'webm'}`
    return { name, mime, duration, waveform, data: await toBase64(new Blob(this.chunks, { type: mime })) }
  }
}
