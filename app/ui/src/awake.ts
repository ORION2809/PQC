/** While someone records a voice message or looks at a picture in a call, the screen stays on. */
const reasons = new Set<string>()
let lock: WakeLockSentinel | null = null

export function stayAwake(reason: string, on: boolean) {
  const was = reasons.size > 0
  if (on) reasons.add(reason)
  else reasons.delete(reason)
  if (reasons.size > 0 !== was) void apply()
}

async function apply() {
  const on = reasons.size > 0
  // Android's web view has nothing for this.
  if (window.NacreScreen) return window.NacreScreen.awake?.(on)
  if (!on) {
    void lock?.release().catch(() => {})
    lock = null
  } else if (!lock || lock.released) {
    // It isn't there everywhere, and the system can refuse, for example to save power.
    const got = await navigator.wakeLock?.request('screen').catch(() => null)
    if (!got) return
    if (reasons.size) lock = got
    else void got.release().catch(() => {})
  }
}
// The system takes it away with the page.
document.addEventListener('visibilitychange', () => { if (document.visibilityState === 'visible' && reasons.size) void apply() })
