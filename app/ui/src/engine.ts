/** How the interface reaches the engine: inside the app, or over the development bridge. */
import { tidy } from './names'

export type EngineError = { code: string; message: string }
type Listener = (data: any) => void

const listeners = new Map<string, Set<Listener>>()

export function listen(event: string, listener: Listener): () => void {
  const set = listeners.get(event) ?? new Set()
  listeners.set(event, set.add(listener))
  return () => void set.delete(listener)
}

function deliver(event: string, data: unknown) {
  tidy(data)
  listeners.get(event)?.forEach((listener) => listener(data))
}

interface Transport {
  run(command: string, args: object): Promise<any>
}

declare global {
  interface Window {
    __TAURI_INTERNALS__?: unknown
  }
}

export const inApp = Boolean(window.__TAURI_INTERNALS__)
export const profile = new URLSearchParams(location.search).get('profile') ?? 'me'

class AppTransport implements Transport {
  private ready = import('@tauri-apps/api/event').then(({ listen }) =>
    listen<{ event: string; data: unknown }>('engine', ({ payload }) => deliver(payload.event, payload.data)),
  )
  async run(command: string, args: object) {
    await this.ready
    const { invoke } = await import('@tauri-apps/api/core')
    return invoke('engine', { command, args })
  }
}

class BridgeTransport implements Transport {
  private next = 1
  private waiting = new Map<number, { resolve: (value: any) => void; reject: (error: EngineError) => void }>()
  private socket: Promise<WebSocket> | null = null

  private connect(): Promise<WebSocket> {
    this.socket ??= new Promise((resolve, reject) => {
      const scheme = location.protocol === 'https:' ? 'wss' : 'ws'
      const socket = new WebSocket(`${scheme}://${location.host}/engine?profile=${encodeURIComponent(profile)}`)
      socket.onopen = () => resolve(socket)
      socket.onmessage = ({ data }) => {
        const message = JSON.parse(data)
        if (message.event) return deliver(message.event, message.data)
        const waiting = this.waiting.get(message.id)
        this.waiting.delete(message.id)
        if (message.error) waiting?.reject(message.error)
        else waiting?.resolve(message.ok)
      }
      socket.onclose = () => {
        this.socket = null
        const error = { code: 'bridge', message: 'The development bridge went away.' }
        this.waiting.forEach(({ reject }) => reject(error))
        this.waiting.clear()
        reject(error)
      }
    })
    return this.socket
  }

  async run(command: string, args: object) {
    const socket = await this.connect()
    const id = this.next++
    return new Promise((resolve, reject) => {
      this.waiting.set(id, { resolve, reject })
      socket.send(JSON.stringify({ id, command, args }))
    })
  }
}

/** `?demo` in a development build: made-up people, no server. See demo.ts. */
class DemoTransport implements Transport {
  private ready = import('./demo').then(({ demo }) => demo(deliver, new URLSearchParams(location.search).get('demo') || 'chats'))
  async run(command: string, args: object) {
    return (await this.ready).run(command, args)
  }
}

const transport: Transport = inApp
  ? new AppTransport()
  : import.meta.env.DEV && new URLSearchParams(location.search).has('demo')
    ? new DemoTransport()
    : new BridgeTransport()

/** Run an engine command. Failures reject with an `EngineError`. */
/** What someone does in a chat arrives there in the order in which they did it. */
const IN_ORDER = new Set(['timeline.send', 'timeline.send_file', 'timeline.edit', 'timeline.react'])
const before = new Map<string, Promise<unknown>>()

function inOrder(queue: string, go: () => Promise<any>): Promise<any> {
  const turn = (before.get(queue) ?? Promise.resolve()).then(go)
  const over = turn.catch(() => {}).then(() => void (before.get(queue) === over && before.delete(queue)))
  before.set(queue, over)
  return turn
}

export const run = <T = any>(command: string, args: object = {}): Promise<T> => {
  const go = () => transport.run(command, args)
  if (!('room' in args)) return go().then(tidy)
  // Drafts have a queue of their own: they're saved while a message is still on its way.
  const queue = IN_ORDER.has(command) ? `${args.room}` : command === 'timeline.save_draft' ? `draft ${args.room}` : null
  return (queue ? inOrder(queue, go) : go()).then(tidy)
}

export const words = (error: unknown): string =>
  (error as EngineError)?.message ?? 'Something went wrong. Try again.'
export const code = (error: unknown): string => (error as EngineError)?.code ?? 'unknown'
