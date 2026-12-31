/** Where the keyboard goes on when what had it is gone: a deleted message's buttons, somebody who was taken out of
 *  a group, a button that did its work. The browser gives it to nobody then, and the next Tab would begin at the top. */
let last: { element: Element; region: HTMLElement | null } | null = null

const REGIONS = '.details, .timeline, .chat-list, .dialog-body, .conversation'

if (typeof addEventListener === 'function') {
  addEventListener('focusin', (event) => {
    const element = event.target as Element
    last = { element, region: element.closest<HTMLElement>(REGIONS) }
  }, true)
  addEventListener('keydown', (event) => {
    if (document.activeElement !== document.body || !last) return
    const { element, region } = last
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
