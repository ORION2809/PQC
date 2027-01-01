import { useEffect } from 'react'
import { run } from './engine'
import { inCall, leaveCall } from './call'
import { inUse, VoiceRecorder } from './media'
import { canLock, locksAfter } from './phase'
import { captionsStay, lockAfter, refresh, ringing, shutUntil, unsaved } from './store'
import { whenHidden } from './system'
import type { AppState } from './types'

let locking: Promise<unknown> = Promise.resolve()

/** The passcode can be typed before the engine has heard that it should lock. Then it would unlock
 * first and lock after that, and the app would stay locked without a word. */
export const unlock = async (passcode: string) => {
  await locking
  await run('app.unlock', { passcode })
}

export async function lockNow() {
  captionsStay()
  const draft = unsaved()
  // Its goodbye can take a while on a slow line, and nobody should be heard until it's through.
  if (inCall()) void leaveCall()
  const lock = run('app.lock', { draft })
  // What is on the screen goes at once. The engine forgets its keys a moment later, and what it still says until
  // then opens nothing here again.
  shutUntil(lock)
  locking = lock.catch(() => {})
  try {
    await lock
  } catch (error) {
    await refresh()
    throw error
  }
}

/** Whoever sends a sound says how long it is, and one that goes on for ever would keep the app open. */
const LISTENS = 60 * 60_000
/** And a recording that somebody forgot would do the same. */
const SPEAKS = 4 * 60 * 60_000

/** With app lock on, lock after a while without use, or in the background. */
export function useAutoLock(state: AppState) {
  const on = canLock(state)
  useEffect(() => {
    if (!on) return
    let last = Date.now()
    // Someone can set the clock back, and then it would be used for a long time yet.
    let ran = performance.now()
    let touched = last
    let looked = last
    const check = () => {
      // A computer that slept in the middle of a call counts from before that.
      const gap = Date.now() - looked
      const slept = gap > 10_000
      looked = Date.now()
      const after = locksAfter(lockAfter.get()) * 60_000
      const late = Date.now() - last > after || performance.now() - ran > after || Date.now() < last - 60_000
      // Whoever calls would hear it ring on, and nothing here would. It's over after 45 seconds. But one
      // call after the other keeps nothing open.
      // A computer that wakes up after that long doesn't go on with a call: somebody else may have opened it, and
      // the call would hold everything open and the microphone on.
      // A timer behind another app can wait for a minute, too.
      const over = late && (gap > 90_000 || (!inCall() && (!ringing.get().length || Date.now() - last > after + 90_000)))
      if (over) void lockNow().catch(() => {})
      // Whoever speaks into a voice message or listens to one touches nothing meanwhile. A computer
      // that slept in the middle of that has locked by now.
      // After a call it counts from the end, or whoever is called back after a break would hear nothing.
      else if ((inCall() && !slept) || (inUse() && Date.now() - touched < (VoiceRecorder.running ? SPEAKS : LISTENS))) {
        last = Date.now()
        ran = performance.now()
      }
      return over
    }
    // Timers stand still while a computer sleeps, so the first press can come before the next check.
    const used = () => {
      if (check()) return
      last = touched = Date.now()
      ran = performance.now()
    }
    const events = ['pointerdown', 'keydown', 'wheel', 'touchstart', 'input'] as const
    events.forEach((name) => addEventListener(name, used, { passive: true, capture: true }))
    document.addEventListener('visibilitychange', check)
    // It can be opened again from the Dock at any time, by whoever sits there then.
    const shown = whenHidden(() => { if (!inCall()) void lockNow().catch(() => {}) })
    const timer = setInterval(check, 1_000)
    return () => {
      events.forEach((name) => removeEventListener(name, used, { capture: true }))
      document.removeEventListener('visibilitychange', check)
      clearInterval(timer)
      shown()
    }
  }, [on])
}
