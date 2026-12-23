import { useEffect } from 'react'
import { run } from './engine'
import { forgetMedia } from './media'
import { inCall } from './call'
import { lockAfter } from './store'
import type { AppState } from './types'

export async function lockNow() {
  await run('app.lock')
  forgetMedia()
}

/** With app lock on, lock after a while without use, or in the background. */
export function useAutoLock(state: AppState) {
  const on = state.has_passcode && Boolean(state.user_id)
  useEffect(() => {
    if (!on) return
    let last = Date.now()
    const used = () => void (last = Date.now())
    const check = () => {
      if (!inCall() && Date.now() - last > lockAfter.get() * 60_000) void lockNow()
    }
    const events = ['pointerdown', 'keydown', 'wheel', 'touchstart'] as const
    events.forEach((name) => addEventListener(name, used, { passive: true }))
    document.addEventListener('visibilitychange', check)
    const timer = setInterval(check, 5_000)
    return () => {
      events.forEach((name) => removeEventListener(name, used))
      document.removeEventListener('visibilitychange', check)
      clearInterval(timer)
    }
  }, [on])
}
