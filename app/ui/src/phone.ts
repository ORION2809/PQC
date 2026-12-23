/** What a phone does around the page: its bars, its keyboard and its back button. */
import { call } from './call'
import { openRoom } from './store'

declare global {
  interface Window {
    /** Made by MainActivity.kt. */
    NacreScreen?: { ready(): void; dark(on: boolean): void; calling(on: boolean): void }
    nacreBars?: (top: number, bottom: number) => void
    nacreBack?: () => boolean
  }
}

const root = document.documentElement

// Android's web view says nothing about the bars that lie over the page, so the app does.
window.nacreBars = (top, bottom) => {
  root.style.setProperty('--bar-top', `${top}px`)
  root.style.setProperty('--bar-bottom', `${bottom}px`)
}

const escape = (from: Element) => from.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
/** Closes what lies on top. False when there's nothing left but the list of chats. */
window.nacreBack = () => {
  const menu = document.querySelector('.menu')
  if (menu) return escape(menu), true
  const dialog = [...document.querySelectorAll('dialog[open]')].at(-1)
  if (dialog) return dialog.dispatchEvent(new Event('cancel', { cancelable: true })), true
  if (document.querySelector('.call, .emoji-picker')) return escape(document.body), true
  const details = document.querySelector<HTMLElement>('.details [aria-label="Close details"]')
  if (details) return details.click(), true
  if (!openRoom.get()) return false
  if (history.state?.chat) history.back()
  else openRoom.set(null)
  return true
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
  // Android asks for each permission when it's needed, so tell it again when something new is used.
  let using = ''
  call.subscribe(() => {
    const now = call.get()
    const uses = now ? `${now.status === 'connecting'} ${now.mic} ${now.camera}` : ''
    if (uses !== using) screen.calling(Boolean((using = uses)))
  })
  screen.ready()
}

// An iPhone lays its keyboard over the page and leaves the page as tall as it was.
if (/iPhone|iPad/.test(navigator.userAgent) && window.visualViewport) {
  const view = window.visualViewport
  const fit = () => {
    const hidden = innerHeight - view.height
    root.style.setProperty('--keyboard', hidden > 80 && view.scale === 1 ? `${hidden}px` : '0px')
    if (hidden > 80) scrollTo(0, 0)
  }
  view.addEventListener('resize', fit)
}
