/** Files: opening encrypted ones, and getting ones ready to send. All of it happens on the device. */
import { useEffect, useState } from 'react'
import { listen, run } from './engine'
import { Store, useStore } from './store'
import type { MediaSource } from './types'

const open = new Map<string, Promise<string>>()
const order: string[] = []

// Not the address alone: a profile picture is fetched unencrypted, and may have the address of an encrypted file.
const keyOf = (source: MediaSource) => JSON.stringify(source)

/** Files that only come when someone opens them: very large ones, and more than enough in one day. */
const notHere = new Store<string[]>([])
let asked = false
listen('media.waiting', notHere.set)
export function useNotHere(source: MediaSource): boolean {
  useEffect(() => {
    if (asked) return
    asked = true
    run<string[]>('media.waiting').then(notHere.set, () => {})
  }, [])
  return useStore(notHere).includes('file' in source ? source.file.url : source.url)
}

/** Decrypted files are kept as object URLs, the last hundred of them. `size` is what the message says. */
export function mediaUrl(source: MediaSource, mime?: string, size?: number): Promise<string> {
  const key = keyOf(source)
  let url = open.get(key)
  if (!url) {
    url = run<{ data: string }>('media.get', { source, size }).then(({ data }) => {
      const bytes = Uint8Array.from(atob(data), (letter) => letter.charCodeAt(0))
      return URL.createObjectURL(new Blob([bytes], { type: safeType(mime) }))
    })
    open.set(key, url)
    url.catch(() => open.delete(key))
    order.push(key)
    if (order.length > 100) {
      const old = order.shift()!
      open.get(old)?.then(URL.revokeObjectURL, () => {})
      open.delete(old)
    }
  }
  return url
}

export function forgetMedia() {
  open.forEach((url) => url.then(URL.revokeObjectURL, () => {}))
  open.clear()
  order.length = 0
  asked = false
  notHere.set([])
}

/** A sender picks the type. Only types that can't run as a page are used. */
const safeType = (mime = 'image/jpeg') =>
  /^(image\/(jpeg|png|gif|webp|avif|bmp)|video\/(mp4|webm|quicktime|ogg)|audio\/[\w.+-]+)$/.test(mime) ? mime : 'application/octet-stream'

export function useMedia(source: MediaSource | null | undefined, mime?: string, size?: number) {
  const [state, setState] = useState<{ url: string | null; failed: boolean }>({ url: null, failed: false })
  const key = source ? keyOf(source) : null
  useEffect(() => {
    let current = true
    setState({ url: null, failed: false })
    if (source) {
      mediaUrl(source, mime, size).then(
        (url) => current && setState({ url, failed: false }),
        () => current && setState({ url: null, failed: true }),
      )
    }
    return () => void (current = false)
    // The key names the source.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, mime])
  return state
}

export async function toBase64(blob: Blob): Promise<string> {
  const url = await new Promise<string>((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(reader.result as string)
    reader.onerror = () => reject({ code: 'file', message: 'That file can’t be read.' })
    reader.readAsDataURL(blob)
  })
  return url.slice(url.indexOf(',') + 1)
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

async function shrink(source: CanvasImageSource, width: number, height: number, longest: number, quality: number) {
  const scale = Math.min(1, longest / Math.max(width, height))
  const canvas = document.createElement('canvas')
  canvas.width = Math.max(1, Math.round(width * scale))
  canvas.height = Math.max(1, Math.round(height * scale))
  const context = canvas.getContext('2d')!
  context.fillStyle = '#fff'
  context.fillRect(0, 0, canvas.width, canvas.height)
  context.drawImage(source, 0, 0, canvas.width, canvas.height)
  const blob = await new Promise<Blob>((resolve, reject) =>
    canvas.toBlob((blob) => (blob ? resolve(blob) : reject({ message: 'That picture can’t be read.' })), 'image/jpeg', quality),
  )
  return { blob, width: canvas.width, height: canvas.height }
}

/**
 * Photos are drawn again before sending. That drops what the camera wrote into
 * them, like the place and the device, and makes them smaller.
 */
export async function prepare(file: File, original = false): Promise<Ready> {
  const mime = file.type || 'application/octet-stream'
  if (/^image\/(jpeg|png|webp|bmp|avif|heic|heif)$/.test(mime) && !original) {
    const picture = await createImageBitmap(file).catch(() => null)
    if (picture) {
      const full = await shrink(picture, picture.width, picture.height, 2560, 0.86)
      const small = await shrink(picture, picture.width, picture.height, 640, 0.72)
      picture.close()
      return {
        name: file.name.replace(/\.\w+$/, '') + '.jpg',
        mime: 'image/jpeg',
        data: await toBase64(full.blob),
        width: full.width,
        height: full.height,
        thumbnail: await toBase64(small.blob),
        thumbnail_width: small.width,
        thumbnail_height: small.height,
      }
    }
  }
  if (mime.startsWith('video/')) {
    const still = await firstFrame(file).catch(() => null)
    return { name: file.name, mime, data: await toBase64(file), ...still }
  }
  return { name: file.name, mime, data: await toBase64(file) }
}

async function firstFrame(file: File): Promise<Partial<Ready>> {
  const video = document.createElement('video')
  const url = URL.createObjectURL(file)
  try {
    video.muted = true
    video.playsInline = true
    video.src = url
    await new Promise((resolve, reject) => {
      video.onloadeddata = resolve
      video.onerror = reject
      setTimeout(reject, 5000)
    })
    video.currentTime = Math.min(0.1, video.duration / 2)
    await new Promise((resolve) => {
      video.onseeked = resolve
      setTimeout(resolve, 1500)
    })
    const small = await shrink(video, video.videoWidth, video.videoHeight, 640, 0.72)
    return {
      width: video.videoWidth,
      height: video.videoHeight,
      duration: Number.isFinite(video.duration) ? Math.round(video.duration * 1000) : undefined,
      thumbnail: await toBase64(small.blob),
      thumbnail_width: small.width,
      thumbnail_height: small.height,
    }
  } finally {
    URL.revokeObjectURL(url)
  }
}

/** Records a voice message and measures how loud it is over time. */
export class VoiceRecorder {
  private chunks: Blob[] = []
  private levels: number[] = []
  private timer = 0
  private started = performance.now()
  private constructor(private stream: MediaStream, private recorder: MediaRecorder, private context: AudioContext) {}

  static async start(onLevel: (level: number) => void): Promise<VoiceRecorder> {
    if (!window.MediaRecorder || !navigator.mediaDevices) throw { code: 'no_recorder', message: 'This system can’t record sound.' }
    const stream = await navigator.mediaDevices.getUserMedia({ audio: { echoCancellation: true, noiseSuppression: true } }).catch(() => {
      throw { code: 'microphone', message: 'Allow the microphone to record a voice message.' }
    })
    // AAC first: iPhones play WebM only since iOS 17.4.
    const mimeType = ['audio/mp4;codecs=mp4a.40.2', 'audio/webm;codecs=opus', 'audio/mp4', 'audio/ogg;codecs=opus'].find((type) => MediaRecorder.isTypeSupported(type))
    const context = new AudioContext()
    const voice = new VoiceRecorder(stream, new MediaRecorder(stream, { mimeType, audioBitsPerSecond: 32_000 }), context)
    const meter = context.createAnalyser()
    meter.fftSize = 512
    context.createMediaStreamSource(stream).connect(meter)
    const samples = new Float32Array(meter.fftSize)
    voice.recorder.ondataavailable = ({ data }) => voice.chunks.push(data)
    voice.recorder.start(250)
    voice.timer = window.setInterval(() => {
      meter.getFloatTimeDomainData(samples)
      const level = Math.min(1, Math.sqrt(samples.reduce((sum, value) => sum + value * value, 0) / samples.length) * 4)
      voice.levels.push(level)
      onLevel(level)
    }, 80)
    return voice
  }

  elapsed = () => performance.now() - this.started

  private async end() {
    clearInterval(this.timer)
    if (this.recorder.state !== 'inactive') {
      await new Promise((resolve) => {
        this.recorder.onstop = resolve
        this.recorder.stop()
      })
    }
    this.stream.getTracks().forEach((track) => track.stop())
    await this.context.close()
  }

  cancel = () => this.end()

  async finish(): Promise<Ready> {
    const duration = Math.round(this.elapsed())
    await this.end()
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
