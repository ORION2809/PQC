/** What a phone does around the page: its bars, its keyboard and its back button. */
import { stayAwake } from './awake'
import { call, onlyVoices } from './call'
import { hush, VoiceRecorder } from './media'
import { askSystem, callsShown, permitted } from './notifications'
import { app, connection, notify, openRoom, say, searched, secretsShown, shieldScreen, stayConnected } from './store'
import { APPLE_TOUCH, shieldScreenHere, OPEN_WINDOWS } from './system'

declare global {
  interface Window {
    /** Made by MainActivity.kt. */
    NacreScreen?: { ready(): void; pressed(): string; shows?(kind: string): boolean; records?(on: boolean): void; dark(on: boolean): void; keep(call: boolean, connected: boolean, offline: boolean): void; expects(on: boolean): void; ring(on: boolean): void; awake?(on: boolean): void; retries?(on: boolean): void; ear?(on: boolean): void; fills?(on: boolean): void; headset?(): boolean; shield(on: boolean): void; guard?(on: boolean): void; copySecret(text: string): void }
    nacreBars?: (top: number, bottom: number) => void
    nacreBack?: () => boolean
    nacreSilenced?: () => void
    /** The headphones are gone, and what plays would go on for everybody around. */
    nacreNoisy?: () => void
    /** A press that didn't count, because another app shows something over this one. */
    nacreCovered?: () => void
    nacreHeadset?: () => void
    /** Earphones or a headset came or went during a call. */
    nacreDevices?: (went?: boolean) => void
    /** A call of the phone's own begins or ends during one of the app's. */
    nacrePhoneCall?: (on: boolean) => void
  }
}

const root = document.documentElement

// A phone turns its screen off after a while without a touch, also in the middle of a video call.
call.subscribe(() => stayAwake('call', Boolean(call.get()?.seats.some((seat) => seat.camera || seat.screen))))

// Android's web view says nothing about the bars that lie over the page, so the app does.
window.nacreBars = (top, bottom) => {
  root.style.setProperty('--bar-top', `${top}px`)
  root.style.setProperty('--bar-bottom', `${bottom}px`)
}

/** How large an iPhone or iPad writes in all apps, next to its usual size. Android's web view does this by itself. */
const USUAL = 17
if (APPLE_TOUCH) {
  const line = document.createElement('div')
  line.setAttribute('aria-hidden', 'true')
  line.style.cssText = 'position: fixed; visibility: hidden; pointer-events: none; -webkit-text-size-adjust: none; font: -apple-system-body'
  line.textContent = 'x'
  // On a phone only the letters grow. If the space between things grew as well, the screen would be full of it.
  // An iPad doesn't know this and has more room, so everything grows there.
  const tall = (adjust: string) => {
    const word = document.createElement('div')
    word.textContent = 'x'
    word.style.cssText = `position: fixed; visibility: hidden; font-size: 20px; -webkit-text-size-adjust: ${adjust}`
    document.body.append(word)
    const { height } = word.getBoundingClientRect()
    word.remove()
    return height
  }
  const lettersOnly = tall('200%') > 1.5 * tall('100%')
  // It changes while the app is open, too.
  new ResizeObserver(() => {
    const size = Math.min(2, Math.max(0.8, parseFloat(getComputedStyle(line).fontSize) / USUAL)) || 1
    // Not on the root: every distance is counted from its letters.
    if (lettersOnly) document.body.style.setProperty('-webkit-text-size-adjust', `${Math.round(100 * size)}%`)
    else root.style.fontSize = `calc(16px * var(--text-scale) * ${size})`
  }).observe(line)
  document.body.append(line)
}

const escape = (from: Element) => from.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
/** Closes what lies on top. False when there's nothing left but the list of chats. */
let covered = 0
window.nacreCovered = () => {
  if (performance.now() - covered < 8000) return
  covered = performance.now()
  say('Another app shows something on top of Nacre, so that press didn’t count. Close it, then press again.', 'error')
}
window.nacreBack = () => {
  const menu = document.querySelector('.menu')
  if (menu) return escape(menu), true
  const dialog = [...document.querySelectorAll(OPEN_WINDOWS)].at(-1)
  if (dialog) return dialog.dispatchEvent(new Event('cancel', { cancelable: true })), true
  if (document.querySelector('.call, .emoji-picker')) return escape(document.body), true
  const details = document.querySelector<HTMLElement>('.details [aria-label="Close details"]')
  if (details) return details.click(), true
  // A page without the chats, such as the one for a new recovery key, has nothing behind it.
  if (!document.querySelector('.home')) return false
  // The list with what was found lies over all chats. Without the focus in its field: the keyboard would come again.
  if (!openRoom.get() && searched.get() && app.get().phase === 'ready') return searched.set(''), true
  if (!openRoom.get()) return false
  if (history.state?.chat) history.back()
  else openRoom.set(null)
  return true
}

/** A mouse with a button for “back” would close the chat behind whatever is open, with all that was typed there. */
addEventListener('mouseup', (event) => {
  if (event.button !== 3 && event.button !== 4) return
  event.preventDefault()
  if (event.button === 3) window.nacreBack?.()
}, true)

/** Nobody looks at anything in such a call, and a cheek presses what it touches. */
const isAtEar = () => {
  const now = call.get()
  return !!now && now.status !== 'connecting' && !now.loud && !now.headset && onlyVoices(now)
}

if (window.NacreScreen) {
  const screen = window.NacreScreen
  let was: boolean | undefined
  let planned = 0
  // These screens are dark at the top in both themes.
  const look = () => {
    planned = 0
    const dark = root.dataset.theme === 'dark' || !!document.querySelector('.call, .viewer, .start')
    if (dark !== was) screen.dark((was = dark))
  }
  const soon = () => void (planned ||= requestAnimationFrame(look))
  new MutationObserver(soon).observe(root, { attributeFilter: ['data-theme'], childList: true, subtree: true })
  soon()
  let told = ''
  let offline = false
  const keep = () => {
    const now = call.get()
    // A locked app has forgotten its keys and hears nothing. Android's notice mustn't promise more.
    // Where Android shows nothing from this app, nobody would hear of what comes.
    const connected = stayConnected.get() && notify.get().on && (permitted.get() || callsShown.get()) && app.get().phase === 'ready'
    // Android asks for each permission when it's needed, so tell it again when something new is used.
    const news = `${connected} ${offline} ${now ? `${now.status === 'connecting'} ${now.mic} ${now.camera}` : ''}`
    if (news === told) return
    told = news
    screen.keep(now !== null, connected, offline)
  }
  for (const store of [call, app, notify, stayConnected, permitted, callsShown]) store.subscribe(keep)
  let near = false
  call.subscribe(() => { if (isAtEar() !== near) screen.ear?.((near = !near)) })
  // Its notice says that messages can come. Not when there has been no connection for a while.
  let gone = 0
  connection.subscribe(() => {
    if (connection.get() !== 'online') screen.retries?.(true)
    if (connection.get() !== 'online') return void (gone ||= setTimeout(() => { offline = true; keep() }, 60_000))
    screen.retries?.(false)
    clearTimeout(gone)
    gone = 0
    offline = false
    keep()
  })
  // A password manager can help with signing in and with the recovery key. It gets all that stands in a page for that,
  // so it isn't asked where people write messages or their passcode.
  let fills: boolean | undefined
  const fill = () => {
    const on = ['signed_out', 'needs_password'].includes(app.get().phase) || secretsShown.get() > 0
    if (on !== fills) screen.fills?.((fills = on))
  }
  for (const store of [app, secretsShown]) store.subscribe(fill)
  fill()
  // Locked or not: whoever is signed in expects to hear of messages, and has to know when the app is closed.
  const expect = () => {
    const { phase } = app.get()
    if (phase !== 'starting') screen.expects(stayConnected.get() && notify.get().on && ['ready', 'locked', 'needs_password'].includes(phase))
  }
  for (const store of [app, notify, stayConnected]) store.subscribe(expect)
  expect()
  keep()
  void askSystem()
  // The phone's own calls take the microphone from a voice message too.
  window.nacreSilenced = () => VoiceRecorder.silenced()
  window.nacreNoisy = () => hush()
  // Android refuses it while another app is in front, for example when the person left before the account was open.
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState !== 'visible') return
    told = ''
    keep()
  })
  screen.ready()
}

if (APPLE_TOUCH && '__TAURI_INTERNALS__' in window) {
  let told = ''
  let planned = 0
  // These screens are dark at the top in both themes.
  const look = () => {
    planned = 0
    const dark = root.dataset.theme === 'dark' || !!document.querySelector('.call, .viewer, .start')
    const at_ear = isAtEar()
    if (`${dark} ${at_ear}` === told) return
    told = `${dark} ${at_ear}`
    void import('@tauri-apps/api/core').then(({ invoke }) => invoke('phone_looks', { dark, atEar: at_ear })).catch(() => {})
  }
  const soon = () => void (planned ||= requestAnimationFrame(look))
  new MutationObserver(soon).observe(root, { attributeFilter: ['data-theme'], childList: true, subtree: true })
  call.subscribe(soon)
  soon()
  // The app lies under a cover until it's sure that no chat shows that the lock should have closed. The lock looks at
  // the same moment, and what it says is drawn with the next picture but one.
  const ready = () => requestAnimationFrame(() => requestAnimationFrame(() => void import('@tauri-apps/api/core').then(({ invoke }) => invoke('page_is_ready')).catch(() => {})))
  document.addEventListener('visibilitychange', () => document.hidden || setTimeout(ready))
}

if (shieldScreenHere) {
  let shielded = false
  const shield = () => {
    // The recovery key opens everything, and the app itself sends people to another one with it. A picture of it
    // would stay in the list of open apps.
    const on = secretsShown.get() > 0 || (shieldScreen.get() ?? app.get().has_passcode)
    if (on !== shielded) shieldScreenHere!((shielded = on))
  }
  for (const store of [app, shieldScreen, secretsShown]) store.subscribe(shield)
  shield()
}

// An iPhone has no back button. There a finger from the left edge goes back, and the chat follows it.
if (APPLE_TOUCH) {
  let start: Touch | null = null
  let page: HTMLElement | null = null
  const slide = (by: number) => page?.style.setProperty('translate', by ? `${by}px` : '')
  addEventListener('touchstart', ({ touches }) => {
    // A second finger, while the chat is on its way with the first one.
    if (start) slide(0)
    start = touches.length === 1 && touches[0].clientX < 24 ? touches[0] : null
    page = document.querySelector(`${OPEN_WINDOWS}, .menu, .call, .details`) ? null : document.querySelector('.conversation')
  }, { passive: true, capture: true })
  addEventListener('touchmove', (event) => {
    if (!start) return
    const [x, y] = [event.touches[0].clientX - start.clientX, event.touches[0].clientY - start.clientY]
    if (Math.abs(y) > 30 && Math.abs(y) > x) return slide(0), void (start = null)
    if (x > 8) event.preventDefault()
    slide(Math.max(0, x))
  }, { passive: false, capture: true })
  addEventListener('touchend', (event) => {
    if (!start) return
    const far = event.changedTouches[0].clientX - start.clientX > Math.min(120, innerWidth / 3)
    start = null
    slide(0)
    if (far) window.nacreBack!()
  }, { capture: true })
  addEventListener('touchcancel', () => slide((start = null, 0)), { capture: true })
}

// An iPhone lays its keyboard over the page and leaves the page as tall as it was.
if (APPLE_TOUCH && window.visualViewport) {
  const view = window.visualViewport
  const fit = () => {
    // From iOS 26 on `innerHeight` is what the keyboard leaves of it. The page stays as tall all the same.
    const hidden = Math.max(innerHeight, root.clientHeight) - view.height
    root.style.setProperty('--keyboard', hidden > 80 && view.scale === 1 ? `${hidden}px` : '0px')
    root.toggleAttribute('data-low', hidden > 80 && view.scale === 1 && view.height < 320)
    if (hidden > 80) scrollTo(0, 0)
  }
  view.addEventListener('resize', fit)
}
