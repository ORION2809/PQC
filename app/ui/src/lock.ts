import { useEffect } from 'react'
import { run } from './engine'
import { inCall } from './call'
import { inUse } from './media'
import { app, lockAfter, refresh } from './store'
import type { AppState } from './types'

let locking: Promise<unknown> = Promise.resolve()

/** The passcode can be typed before the engine has heard that it should lock. Then it would unlock
 * first and lock after that, and the app would stay locked without a word. */
export const unlock = async (passcode: string) => {
  await locking
  await run('app.unlock', { passcode })
}

export async function lockNow() {
  // What is on the screen goes at once. The engine forgets its keys a moment later.
  app.set((now) => ({ ...now, phase: 'locked' }))
  const lock = run('app.lock')
  locking = lock.catch(() => {})
  try {
    await lock
  } catch (error) {
    await refresh()
    throw error
  }
}

/** With app lock on, lock after a while without use, or in the background. */
export function useAutoLock(state: AppState) {
  const on = state.has_passcode && Boolean(state.user_id) && state.phase !== 'locked'
  useEffect(() => {
    if (!on) return
    let last = Date.now()
    const check = () => {
      const over = !inCall() && Date.now() - last > lockAfter.get() * 60_000
      if (over) void lockNow().catch(() => {})
      // Whoever speaks into a voice message or listens to one touches nothing meanwhile. A computer
      // that slept in the middle of that has locked by now.
      else if (inUse()) last = Date.now()
      return over
    }
    // Timers stand still while a computer sleeps, so the first press can come before the next check.
    const used = () => void (check() || (last = Date.now()))
    const events = ['pointerdown', 'keydown', 'wheel', 'touchstart'] as const
    events.forEach((name) => addEventListener(name, used, { passive: true, capture: true }))
    document.addEventListener('visibilitychange', check)
    const timer = setInterval(check, 1_000)
    return () => {
      events.forEach((name) => removeEventListener(name, used, { capture: true }))
      document.removeEventListener('visibilitychange', check)
      clearInterval(timer)
    }
  }, [on])
}
