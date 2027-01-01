/**
 * Which version of the app this is, and whether a newer one is out. The person's own server says so,
 * so that nobody else learns who has the app. It can only name a number: where the app comes from
 * stands here, and Android takes an update only when it's signed with the same key.
 */
import { inApp, run } from './engine'
import { app, kept, say, Store } from './store'
import { inView } from './system'
import { isNewer } from './versions'

/** Always the newest release. */
export const DOWNLOAD = 'https://github.com/ORION2809/PQC/releases/latest/download/Nacre-android.apk'
/** A server could keep quiet about a newer version. Here everyone can look for themselves. */
export const RELEASES = 'https://github.com/ORION2809/PQC/releases'
const HALF_A_DAY = 12 * 60 * 60 * 1000

/** Null in a browser, which has no version of its own. */
export const version = new Store<string | null>(null)
export const newer = new Store<string | null>(null)
const told = kept('told-newer', '')

let asked = 0
async function look() {
  // Only the app for Android is there to download so far.
  const mine = version.get()
  if (!mine || !/Android/.test(navigator.userAgent) || app.get().phase !== 'ready' || Date.now() - asked < HALF_A_DAY) return
  asked = Date.now()
  const answer = await run<{ version: string | null }>('app.newest').catch(() => null)
  // Without a connection it's asked again soon, but not at every change of the app's state.
  if (!answer) return void (asked = Date.now() - HALF_A_DAY + 60_000)
  newer.set(answer.version && isNewer(answer.version, mine) ? answer.version : null)
  tell()
}
/** Once, and when somebody looks. */
function tell() {
  if (!newer.get() || told.get() === newer.get() || app.get().phase !== 'ready' || !inView()) return
  told.set(newer.get()!)
  say('A newer version of Nacre is out. You find it in the settings.')
}

if (inApp) {
  void import('@tauri-apps/api/app').then(({ getVersion }) => getVersion()).then((mine) => { version.set(mine); void look() }, () => {})
  app.subscribe(() => void look())
  document.addEventListener('visibilitychange', () => setTimeout(tell, 1500))
  setInterval(() => void look(), 10 * 60 * 1000)
}
