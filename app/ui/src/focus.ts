/** Where the keyboard goes on when what had it is gone: a deleted message's buttons, somebody who was taken out of
 *  a group, a button that did its work. The browser gives it to nobody then, and the next Tab would begin at the top. */
type Place = { element: Element; message: HTMLElement | null; region: HTMLElement | null }
let last: Place | null = null
/** The last one that wasn't in a window: when that closes, its button can be gone or busy. */
let below: Place | null = null

const REGIONS = '.details, .timeline, .chat-list, .dialog-body, .conversation'

/** A button that was busy can be pressed again: the browser took the keyboard from it, and doesn't give it back. */
export function giveBack(to?: Element | null) {
  const element = last?.element as HTMLButtonElement | undefined
  if (!element?.isConnected || element.disabled || (to && element !== to) || document.activeElement !== document.body) return
  element.focus({ preventScroll: true })
}

if (typeof addEventListener === 'function') {
  addEventListener('focusin', (event) => {
    const element = event.target as Element
    last = { element, message: element.closest<HTMLElement>('.message'), region: element.closest<HTMLElement>(REGIONS) }
    if (!element.closest('dialog')) below = last
  }, true)
  addEventListener('keydown', (event) => {
    if (document.activeElement !== document.body || !last) return
    // Beside the message whose button went, and not at the oldest one.
    const place = last.region?.isConnected ? last : below ?? last
    const { element, message } = place
    const region = message?.isConnected ? message : place.region
    const isGone = !element.isConnected || (element as HTMLButtonElement).disabled
    if (!isGone || !region?.isConnected || region.closest('[inert]')) return
    if (!region.hasAttribute('tabindex')) region.tabIndex = -1
    region.focus({ preventScroll: true })
    // This press was for whatever closes it.
    if (event.key !== 'Escape' || document.activeElement !== region) return
    event.stopImmediatePropagation()
    region.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
  }, true)
}
