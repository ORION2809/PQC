/** What goes through the system in the app, and through the page in a browser. */
import { inApp } from './engine'
import { fileName } from './names'

/** An iPad says that it's a Mac, but no Mac can be touched. */
export const APPLE_TOUCH = /iPhone|iPad/.test(navigator.userAgent) || (/Macintosh/.test(navigator.userAgent) && navigator.maxTouchPoints > 1)
export const PHONE = /Android/.test(navigator.userAgent) || APPLE_TOUCH
const WINDOWS = /Windows/.test(navigator.userAgent)
/** Closing the window ends the app. On a Mac only the window goes. */
export const ENDS_WITH_WINDOW = inApp && !PHONE && !/Macintosh/.test(navigator.userAgent)

/** Asks the shell of a computer to do something. */
export const inShell = async (what: 'in_call' | 'close_app', args?: Record<string, unknown>) => {
  if (inApp && !PHONE) await import('@tauri-apps/api/core').then(({ invoke }) => invoke(what, args)).catch(() => {})
}
/** Someone closes the window in the middle of a call. */
export const whenClosed = (ask: () => void) => {
  if (!ENDS_WITH_WINDOW) return () => {}
  const stop = import('@tauri-apps/api/event').then(({ listen }) => listen('close_asked', ask))
  return () => void stop.then((over) => over(), () => {})
}

/** Android lets a call use a Bluetooth headset only if the person allows it. It asks when one is connected. */
export const headsetAllowed = () => new Promise<void>((done) => {
  if (!window.NacreScreen?.headset?.()) return done()
  window.nacreHeadset = done
  setTimeout(done, 30_000)
})

/** The system says it in a line of its own. What's there isn't the whole file. */
export const whyNotSaved = (error: unknown) =>
  /os error (28|112|122)\b|no space|not enough space/i.test(String((error as Error)?.message ?? error)) ? 'There isn’t enough room there, so the file isn’t complete. Save it somewhere else.' : 'The file couldn’t be saved there, or not all of it. Try another place.'

/** Save bytes where the person says. False when they changed their mind. */
export async function saveFile(name: string, bytes: Blob): Promise<boolean> {
  if (inApp) {
    const [{ save }, { writeFile }] = await Promise.all([import('@tauri-apps/plugin-dialog'), import('@tauri-apps/plugin-fs')])
    const place = await save({ defaultPath: fileName(name) })
    if (!place) return false
    try {
      if (/Android/.test(navigator.userAgent)) await writeInParts(place, bytes)
      else await writeFile(place, new Uint8Array(await bytes.arrayBuffer()))
    } catch (error) {
      throw { code: 'disk', message: whyNotSaved(error) }
    }
    // Windows and a Mac then ask before they start a program that somebody sent.
    if (/Windows|Mac OS/.test(navigator.userAgent)) await (await import('@tauri-apps/api/core')).invoke('came_from_elsewhere', { path: place })
    return true
  }
  const link = document.createElement('a')
  link.href = URL.createObjectURL(bytes)
  link.download = fileName(name)
  link.click()
  setTimeout(() => URL.revokeObjectURL(link.href), 1000)
  return true
}

/** On Android everything goes over to the app as text, about four letters for each byte. A film at once would need more memory than a phone gives. */
async function writeInParts(place: string, bytes: Blob) {
  const { open } = await import('@tauri-apps/plugin-fs')
  const file = await open(place, { read: false, write: true, create: true, truncate: true })
  try {
    for (let at = 0; at < bytes.size; ) {
      const part = new Uint8Array(await bytes.slice(at, at + 2 ** 20).arrayBuffer())
      const written = await file.write(part)
      if (!written) throw new Error('Nothing more could be written.')
      at += written
    }
  } finally {
    await file.close()
  }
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

let asking = 0
/** While the app asks something, Android passes on no presses through what another app lays over it. */
export function guardPresses(more: 1 | -1) {
  asking += more
  window.NacreScreen?.guard?.(asking > 0)
}

export const clearCopy = () => navigator.clipboard.writeText('')

/** Take the copy back as soon as the person was away and is here again, whatever the app shows then. */
export function clearOnReturn(done = () => {}) {
  let away = !inView()
  const left = () => { away ||= !inView() }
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
  addEventListener('click', (event) => {
    const link = (event.target as HTMLElement).closest?.('a[href^="http"]') as HTMLAnchorElement | null
    // The plugin may have opened it already.
    if (!link || event.defaultPrevented) return
    event.preventDefault()
    void openLink(link.href)
  })
}

/** What a browser says a file is, by its name. Only for those that are shown as more than a file. */
const KINDS: Record<string, string> = {
  png: 'image/png', jpg: 'image/jpeg', jpeg: 'image/jpeg', gif: 'image/gif', webp: 'image/webp', avif: 'image/avif', heic: 'image/heic', bmp: 'image/bmp', svg: 'image/svg+xml',
  mp4: 'video/mp4', m4v: 'video/mp4', webm: 'video/webm', mov: 'video/quicktime', mp3: 'audio/mpeg', m4a: 'audio/mp4', ogg: 'audio/ogg', wav: 'audio/wav', pdf: 'application/pdf',
}

/**
 * The web view of Linux says that something was dropped, but not which files. There the window says
 * how they are called, and hands over what is in them. See dropped.rs.
 */
export function watchDrops(take: (files: File[], unread: number) => void) {
  if (!inApp || PHONE || !/Linux/.test(navigator.userAgent)) return () => {}
  const stop = import('@tauri-apps/api/event').then(({ listen }) => listen<string[]>('dropped', async ({ payload: names }) => {
    // Whoever drops a second photo while the first one still stands there wants to send both.
    if (!names.length || [...document.querySelectorAll(OPEN_WINDOWS)].some((one) => !one.querySelector('.file-previews'))) return
    const { invoke } = await import('@tauri-apps/api/core')
    const read = await Promise.all(names.map((name, index) =>
      invoke<ArrayBuffer>('read_dropped', { index }).then((bytes) => [new File([bytes], name, { type: KINDS[name.slice(name.lastIndexOf('.') + 1).toLowerCase()] ?? '' })], () => []),
    ))
    const files = read.flat()
    take(files, names.length - files.length)
  }))
  return () => void stop.then((over) => over())
}

/** Whether someone looks at the app. A web view on a phone can be in front without having the focus. */
export const inView = () => (PHONE ? document.visibilityState === 'visible' : document.hasFocus())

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
