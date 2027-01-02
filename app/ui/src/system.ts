/** What goes through the system in the app, and through the page in a browser. */
import { inApp } from './engine'
import { fileName } from './names'

/** An iPad says that it's a Mac, but no Mac can be touched. */
export const APPLE_TOUCH = /iPhone|iPad/.test(navigator.userAgent) || (/Macintosh/.test(navigator.userAgent) && navigator.maxTouchPoints > 1)
export const PHONE = /Android/.test(navigator.userAgent) || APPLE_TOUCH
const WINDOWS = /Windows/.test(navigator.userAgent)
const COMPUTER = inApp && !PHONE
/** There somebody can refuse the app its notifications, and the app doesn't hear of it. */
export const REFUSES_SILENTLY = COMPUTER && !/Linux/.test(navigator.userAgent)
/** Its keyboard: Ctrl moves within a text there, and Command is for the app. */
export const MAC = /Macintosh/.test(navigator.userAgent)
export const LINUX = /Linux/.test(navigator.userAgent) && !PHONE
/** Closing the window ends the app. On a Mac only the window goes. */
export const ENDS_WITH_WINDOW = COMPUTER && !/Macintosh/.test(navigator.userAgent)

/** Asks the shell of a computer to do something. */
export const inShell = async (what: 'in_call' | 'close_app', args?: Record<string, unknown>) => {
  if (COMPUTER) await import('@tauri-apps/api/core').then(({ invoke }) => invoke(what, args)).catch(() => {})
}
const when = <T = void>(what: string, happens: (said: T) => void) => {
  if (!COMPUTER) return () => {}
  const stop = import('@tauri-apps/api/event').then(({ listen }) => listen<T>(what, ({ payload }) => happens(payload)))
  return () => void stop.then((over) => over(), () => {})
}
/** Someone closes the window in the middle of a call. */
export const whenClosed = (ask: (about: 'window' | 'app') => void) => when('close_asked', ask)
/** On a Mac its window was closed, and the app goes on. */
export const whenHidden = (then: () => void) => when('window_hidden', then)

/** Android lets a call use a Bluetooth headset only if the person allows it. It asks when one is connected. */
/** Asked once at a time: the answer to a second question would go to nobody, and the call would wait for the first one. */
let headset: Promise<void> | null = null
/** There was something to ask while the app wasn't in front. Only then it's asked on coming back: whoever said no isn't asked at each return. */
let waited = false
export const headsetWaited = () => waited && !(waited = false)
export const headsetAllowed = () => (headset ??= askForHeadset().finally(() => { headset = null }))
const askForHeadset = () => new Promise<void>((done) => {
  // Android shows a question only for the app that is in front, and one at a time: behind another app, or while it asks for the
  // microphone, this one would never be answered.
  // `headset` is the question itself.
  if (!inView()) {
    waited = Boolean(window.NacreScreen?.headset)
    return done()
  }
  if (!window.NacreScreen?.headset?.()) return done()
  window.nacreHeadset = done
  // While that question stands, Android answers every other one with nothing, and the microphone would stay closed.
  setTimeout(done, 300_000)
})

/** The system says it in a line of its own. What's there isn't the whole file. */
export const whyNotSaved = (error: unknown) =>
  /os error (28|112|122)\b|no space|not enough space/i.test(String((error as Error)?.message ?? error)) ? 'There isn’t enough room there, so the file isn’t complete. Save it somewhere else.' : 'The file couldn’t be saved there, or not all of it. Try another place.'

/** On Android everything goes over to the app as text, about four letters for each byte. A film at once would need more memory than a phone gives. */
const PART = 2 ** 20

/** The phone keeps one answer for the question where. With two of them at a time one file would get the other's place. */
let asks: Promise<unknown> = Promise.resolve()

/** Save bytes where the person says. False when they changed their mind. `secret`: no other account of this computer may read it. `begins`: they have picked a place. */
export async function saveFile(name: string, bytes: Blob, secret = false, begins?: () => void): Promise<boolean> {
  if (inApp) {
    // The shell asks where, and keeps that to itself. See its saving.rs.
    const { invoke } = await import('@tauri-apps/api/core')
    try {
      const begin = () => invoke<number | null>('save_begin', { name: fileName(name), secret })
      savesNow++
      const answer = asks.then(begin, begin)
      // The news that the app is in front again can come a moment later.
      asks = answer.catch(() => {}).finally(() => setTimeout(() => savesNow--, 500))
      const number = await answer
      if (number === null) return false
      begins?.()
      for (let at = 0; at < bytes.size; at += PART) {
        const part = new Uint8Array(await bytes.slice(at, at + PART).arrayBuffer())
        await invoke('save_part', part, { headers: { number: String(number) } })
      }
      await invoke('save_end', { number })
    } catch (error) {
      throw { code: 'disk', message: whyNotSaved(error) }
    }
    return true
  }
  const link = document.createElement('a')
  link.href = URL.createObjectURL(bytes)
  link.download = fileName(name)
  link.click()
  setTimeout(() => URL.revokeObjectURL(link.href), 1000)
  return true
}

/** Windows can keep a picture of every window for its own search, and other programs can take one too. Linux has no way to ask for less. */
const shieldWindow = async (on: boolean) => (await import('@tauri-apps/api/window')).getCurrentWindow().setContentProtected(on)
export const shieldScreenHere: ((on: boolean) => void) | undefined =
  window.NacreScreen ? (on) => window.NacreScreen!.shield(on)
  // An iPad says that it's a Mac.
  : inApp && !PHONE && (WINDOWS || (/Mac OS/.test(navigator.userAgent) && !navigator.maxTouchPoints)) ? (on) => void shieldWindow(on).catch(() => {})
  : undefined

/** The recovery key. Android, Windows and many desktops on Linux keep a list of what was copied, and Apple's devices hand it on to each other. */
export async function copySecret(text: string) {
  if (window.NacreScreen) return window.NacreScreen.copySecret(text)
  if (inApp && /Windows|Mac OS|Linux/.test(navigator.userAgent) && await (await import('@tauri-apps/api/core')).invoke('copy_secret', { text })) return
  await navigator.clipboard.writeText(text)
}

/** The web view of Linux says nothing of a picture that somebody pastes, like a screenshot. The app itself can see it. */
export async function pastedPicture(): Promise<File | null> {
  if (!inApp || PHONE || !/Linux/.test(navigator.userAgent)) return null
  const bytes = await (await import('@tauri-apps/api/core')).invoke<ArrayBuffer>('pasted_picture').catch(() => null)
  return bytes?.byteLength ? new File([bytes], 'picture.png', { type: 'image/png' }) : null
}

let asking = 0
/** While the app asks something, Android passes on no presses through what another app lays over it. */
export function guardPresses(more: 1 | -1) {
  asking += more
  window.NacreScreen?.guard?.(asking > 0)
}

export const clearCopy = () => navigator.clipboard.writeText('')
/** The window where a file is to be saved takes the place of the app, and nobody has gone anywhere. */
let savesNow = 0

/** Take the copy back as soon as the person was away and is here again, whatever the app shows then. */
export function clearOnReturn(done = () => {}, leaves = () => {}) {
  let away = !inView()
  const left = () => { if (!inView() && !savesNow) { away = true; leaves() } }
  const back = () => {
    if (away && inView()) clearCopy().then(() => { stop(); done() }, () => {})
  }
  const events = [['blur', left], ['visibilitychange', left], ['focus', back], ['visibilitychange', back], ['click', back]] as const
  const stop = () => events.forEach(([name, work]) => removeEventListener(name, work, true))
  events.forEach(([name, work]) => addEventListener(name, work, true))
  return stop
}

export async function openLink(url: string) {
  if (inApp) await (await import('@tauri-apps/plugin-opener')).openUrl(url)
  else window.open(url, '_blank', 'noopener')
}

/** In the app a link would do nothing by itself. It opens in the browser. */
if (inApp) {
  const opens = (event: MouseEvent) => {
    const link = (event.target as HTMLElement).closest?.('a[href^="http"]') as HTMLAnchorElement | null
    // The plugin may have opened it already.
    if (!link || event.defaultPrevented) return
    event.preventDefault()
    openLink(link.href).catch(() => tell())
  }
  addEventListener('click', opens)
  // The wheel of a mouse asks for a new window, and there is none.
  addEventListener('auxclick', (event) => event.button === 1 && opens(event))
}
let tell = () => {}
/** Nothing else shows that a link couldn't be opened. */
export const whenLinkFails = (then: () => void) => { tell = then }

/** What a browser says a file is, by its name. Only for those that are shown as more than a file. */
const KINDS: Record<string, string> = {
  png: 'image/png', jpg: 'image/jpeg', jpeg: 'image/jpeg', gif: 'image/gif', webp: 'image/webp', avif: 'image/avif', heic: 'image/heic', bmp: 'image/bmp', svg: 'image/svg+xml',
  mp4: 'video/mp4', m4v: 'video/mp4', webm: 'video/webm', mov: 'video/quicktime', mp3: 'audio/mpeg', m4a: 'audio/mp4', ogg: 'audio/ogg', wav: 'audio/wav', flac: 'audio/flac', aac: 'audio/aac', opus: 'audio/ogg', oga: 'audio/ogg', pdf: 'application/pdf',
}

/**
 * The web view of Linux says that something was dropped, but not which files. There the window says
 * how they are called, and hands over what is in them. See dropped.rs.
 */
export function watchDrops(take: (files: File[], unread: number, more: number, links: string[]) => void) {
  if (!inApp || PHONE || !/Linux/.test(navigator.userAgent)) return () => {}
  const stop = import('@tauri-apps/api/event').then(({ listen }) => listen<{ names: string[]; left_out: number; more?: number; links?: string[] }>('dropped', async ({ payload: { names, left_out, more = 0, links = [] } }) => {
    // Whoever drops a second photo while the first one still stands there wants to send both.
    if (!(names.length + left_out + links.length) || [...document.querySelectorAll(OPEN_WINDOWS)].some((one) => !one.querySelector('.file-previews'))) return
    const { invoke } = await import('@tauri-apps/api/core')
    const read = await Promise.all(names.map((name, index) =>
      invoke<ArrayBuffer>('read_dropped', { index }).then((bytes) => [new File([bytes], name, { type: KINDS[name.slice(name.lastIndexOf('.') + 1).toLowerCase()] ?? '' })], () => []),
    ))
    const files = read.flat()
    take(files, names.length - files.length + left_out, more, links)
  }))
  return () => void stop.then((over) => over())
}

/** Whether someone looks at the app. A web view on a phone can be in front without having the focus. */
export const inView = () => (PHONE ? document.visibilityState === 'visible' : document.hasFocus())

/** On a computer the window stays in front when the person goes away. Nobody reads what comes then. */
const AWAY = 120_000
let touched = Date.now()
let pointer = ''
export const isHere = () => PHONE || Math.abs(Date.now() - touched) < AWAY
/** Told when they touch something again after that. */
export const RETURNED = 'nacre-returned'
if (!PHONE) for (const name of ['pointermove', 'pointerdown', 'keydown', 'wheel', 'touchstart', 'focus']) addEventListener(name, (event) => {
  // The page itself gives the focus to a text box. And when something moves under a mouse that lies still,
  // that can count as a move.
  if (name === 'focus' && event.target !== window) return
  if (name === 'pointermove') {
    const at = `${(event as PointerEvent).screenX} ${(event as PointerEvent).screenY}`
    if (at === pointer) return
    pointer = at
  }
  const was = isHere()
  touched = Date.now()
  if (!was) dispatchEvent(new Event(RETURNED))
}, { passive: true, capture: true })

/** Windows that lie over everything else, like the settings or a picture. */
export const OPEN_WINDOWS = 'dialog[open]:not(.incoming)'
/** Whether one of them covers the chat that is open, or its details do on a phone. Nobody reads it then. */
export const isCovered = () => Boolean(document.querySelector('.viewer[open], .dialog.wide[open]') || (matchMedia('(max-width: 760px)').matches && document.querySelector('.details')))
/** Before something that the person asked for would show behind them. As if they had pressed Escape. */
export const closeWindows = () => {
  closing = true
  for (const one of [...document.querySelectorAll(OPEN_WINDOWS)].reverse()) one.dispatchEvent(new Event('cancel', { cancelable: true }))
  closing = false
}
/** Whether a window goes because of that, and nobody has closed it. */
export const closedByApp = () => closing
let closing = false
