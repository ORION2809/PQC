/**
 * Many people click everything twice, and a trembling finger taps twice. The second tap lands on
 * whatever stands there by then: the microphone where “Send” was, or the button that closes what the
 * first one opened. So a second one at the same place, right after the first, does nothing.
 */
const SOON = 350
const NEAR = 24
/** What one can well want to press quickly, one time after the other. */
const QUICK = '.emoji-picker, input, textarea, select, video, audio'

let last = { at: -Infinity, x: 0, y: 0 }

/** Says whether this tap only repeats the one before. */
export function repeats(at: number, x: number, y: number) {
  const again = at - last.at < SOON && Math.hypot(x - last.x, y - last.y) < NEAR
  // The third one counts from the first: whoever goes on tapping gets every other tap at least.
  if (!again) last = { at, x, y }
  return again
}

/** Someone did something else in between. */
export const anew = () => void (last.at = -Infinity)

/** A key that is held presses whatever gets the focus meanwhile: the first line of the menu it opened, or “Create”. */
const held = (event: KeyboardEvent) => {
  if (event.key !== 'Enter' || !event.repeat || !(event.target instanceof Element)) return
  if (event.target.closest('button, a, summary, [role=button], [role=menuitem], [role=switch]')) event.preventDefault()
}

export function listenForTaps() {
  addEventListener('keydown', held, true)
  for (const other of ['keydown', 'input', 'contextmenu']) addEventListener(other, anew, true)
  addEventListener('click', (event) => {
    // The keyboard has no place on the screen, and a program knows what it does.
    if (!event.isTrusted || !event.detail || !(event.target instanceof Element)) return
    const button = event.target.closest('button, a, label, summary, [role=button], [role=menuitem], [role=switch]')
    if (event.target.closest(QUICK) || !repeats(event.timeStamp, event.clientX, event.clientY) || !button) return
    event.preventDefault()
    event.stopImmediatePropagation()
  }, true)
}
