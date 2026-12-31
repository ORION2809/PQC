// The finished file, the way a person has it: installed on an Android phone and used with a finger's
// worth of steps. The app is the release itself, without the test driver. Android's own test systems
// (the images "google_apis") let a debugger look into every app's web view, and that is how this
// sees the page. On a phone that people buy nobody can do that.
//
//     APK=nacre.apk [OLDER=nacre-before.apk] node tests/ui/installed.mjs [folder for the evidence]
//
// Needs tests/servers.sh with NACRE_TEST_LIVEKIT_URL=wss://127.0.0.1:7443, because a release talks
// to a media server only over TLS. With OLDER, that version is installed first and used with someone
// who has the newest app; then the new file goes over it, and everything has to be there still.
import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { connect } from 'node:net'
import { tmpdir } from 'node:os'
import { basename, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { createServer } from 'node:tls'
import { DESKTOP, person, words } from './person.mjs'

const need = createRequire(fileURLToPath(new URL('../../app/ui/package.json', import.meta.url)))
const { _android } = need('playwright-core')

const APP = 'io.github.orion2809.nacre'
const { APK, OLDER } = process.env
const out = process.argv[2] ?? mkdtempSync(join(tmpdir(), 'nacre-installed-'))
mkdirSync(out, { recursive: true })
const id = Date.now().toString(36)
const PASS = 'a long pass phrase'
const FRONT = 'http://127.0.0.1:8018'
const address = (name) => `@${name}${id}:pqc.localhost`
const wait = (ms) => new Promise((done) => setTimeout(done, ms))
const adb = (...args) => execFileSync('adb', args, { timeout: 240_000, maxBuffer: 1 << 27 })
const shell = (...args) => adb('shell', ...args).toString().trim()
const start = Date.now()
const say = (text) => console.log(`${((Date.now() - start) / 1000).toFixed(1).padStart(6)} s  ${text}`)
const check = (truth, words) => { if (!truth) throw new Error(words) }
async function until(test, words, ms = 60_000) {
  for (const end = Date.now() + ms; Date.now() < end; await wait(300)) if (await test()) return
  throw new Error(words)
}
const picture = (name) => { try { writeFileSync(join(out, `${name}.png`), adb('exec-out', 'screencap', '-p')) } catch (problem) { say(`no picture: ${problem.message.split('\n')[0]}`) } }

/** The media server behind TLS. The certificate is this test's own, and the phone is told to take any. */
function secureMedia() {
  const dir = mkdtempSync(join(tmpdir(), 'nacre-tls-'))
  execFileSync('openssl', ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '2', '-subj', '/CN=127.0.0.1', '-addext', 'subjectAltName=IP:127.0.0.1', '-keyout', join(dir, 'key.pem'), '-out', join(dir, 'cert.pem')], { stdio: 'ignore' })
  createServer({ key: readFileSync(join(dir, 'key.pem')), cert: readFileSync(join(dir, 'cert.pem')) }, (from) => {
    const to = connect(7880, '127.0.0.1')
    from.pipe(to).pipe(from)
    from.on('error', () => to.destroy())
    to.on('error', () => from.destroy())
  }).listen(7443, '127.0.0.1')
}

/** What Android itself asks lies outside the page. This reads the screen as a screen reader does, and presses. */
function press(...names) {
  let seen
  try { seen = adb('exec-out', 'uiautomator', 'dump', '/dev/tty').toString() } catch { return null }
  for (const name of names) for (const [node] of seen.matchAll(/<node [^>]*>/g)) {
    const text = /text="([^"]*)"/.exec(node)?.[1]
    if (text?.toLowerCase() !== name.toLowerCase()) continue
    const [, x1, y1, x2, y2] = /bounds="\[(\d+),(\d+)\]\[(\d+),(\d+)\]"/.exec(node).map(Number)
    shell('input', 'tap', String((x1 + x2) / 2), String((y1 + y2) / 2))
    return text
  }
  return null
}
const asks = () => /GrantPermissionsActivity/.test(shell('dumpsys window | grep -E "mCurrentFocus|mFocusedApp" || true'))
const asked = []
/** Says yes to whatever Android asks, for as long as the test runs, as someone does who wants to use the app. */
function answerAll() {
  setInterval(() => {
    try {
      if (!asks()) return
      if (!asked.length) picture(`android-asks`)
      const pressed = press('While using the app', 'Allow only while using the app', 'Allow')
      if (pressed) { asked.push(pressed); say(`Android asked, and the person pressed “${pressed}”`) }
    } catch {
      // The phone starts again, or has just gone to sleep.
    }
  }, 1500).unref()
}

function install(file) {
  const said = adb('install', '-r', file).toString().trim().split('\n').at(-1)
  check(said === 'Success', `Android doesn’t install ${basename(file)}: ${said}`)
  const version = /versionName=(\S+)/.exec(shell('dumpsys', 'package', APP))?.[1]
  const abi = /primaryCpuAbi=(\S+)/.exec(shell('dumpsys', 'package', APP))?.[1]
  say(`${basename(file)} is installed: version ${version}, for ${abi}`)
  return version
}

/** From the list of downloads, with everything that Android asks on the way. */
async function installByHand(file) {
  adb('push', file, '/sdcard/Download/Nacre-android.apk')
  // A browser tells Android of a file when it's there. A list that was opened before stays empty.
  shell('am', 'broadcast', '-a', 'android.intent.action.MEDIA_SCANNER_SCAN_FILE', '-d', 'file:///sdcard/Download/Nacre-android.apk')
  await until(() => shell('content', 'query', '--uri', 'content://media/external/downloads', '--projection', '_display_name', '|| true').includes('Nacre-android.apk'), 'Android doesn’t list the file', 60_000)
  shell('am', 'start', '-a', 'android.intent.action.VIEW_DOWNLOADS')
  let shown = 0
  const tap = async (...names) => {
    let pressed
    await until(async () => (pressed = press(...names)), `Android shows none of these: ${names.join(', ')}`, 40_000)
    await wait(1500)
    picture(`0-by-hand-${++shown}`)
    return pressed
  }
  await tap('Nacre-android.apk')
  if (await tap('Install', 'Settings') === 'Settings') {
    // Android asks again by itself after that.
    await tap('Allow from this source')
    await tap('Install')
  }
  await until(() => shell('pm', 'list', 'packages', APP).includes(APP), 'the app isn’t installed after all these presses', 90_000)
  picture('0-by-hand-done')
  say('Installed by hand from the list of downloads')
  shell('input', 'keyevent', 'HOME')
  shell('pm', 'uninstall', APP)
}

let device
// The version before is used the way its own tests used it, since a button can get another name.
const before = process.env.OLD_WORDS ? (await import(process.env.OLD_WORDS)).words : words
async function open(use = words, launch = true) {
  if (launch) shell('monkey', '-p', APP, '-c', 'android.intent.category.LAUNCHER', '1')
  device ??= (await _android.devices())[0]
  // After an update or a new start, the one of the process before is still known for a moment.
  let view
  await until(async () => {
    const [now] = shell('pidof', APP, '|| true').split(' ')
    return (view = now && device.webViews().find((one) => one.pid() === Number(now)))
  }, 'the app shows no page', 90_000)
  const page = await view.page()
  page.setDefaultTimeout(120_000) // the file for phones is translated here, and slow at times
  const problems = []
  page.on('pageerror', (error) => problems.push(`error: ${error.message}`))
  const me = use({ page, problems, server: FRONT, back: async () => shell('input', 'keyevent', 'BACK') })
  await page.locator('.start, .chat-list').first().waitFor()
  me.agent = await page.evaluate(() => navigator.userAgent)
  return me
}

const playing = (one) => one.page.evaluate(() => [...document.querySelectorAll('.tile video')].filter((video) => video.videoWidth > 0 && video.currentTime > 0.3).length)
const hears = (one) => one.page.evaluate(() => [...document.querySelectorAll('audio')].filter((audio) => audio.srcObject?.active && !audio.paused).length)
async function call(phone, friend, name) {
  await friend.button('Video call').click()
  await phone.button('Answer').click()
  // Android asks for the microphone and then for the camera, while the call has begun already.
  await Promise.all([phone, friend].map((one) => one.page.getByTestId('call-protected').waitFor({ timeout: 90_000 })))
  for (const [who, one] of [['the phone', phone], ['the friend', friend]]) {
    await until(async () => (await hears(one)) >= 1, `${who} hears nothing in the call`, 120_000)
    await until(async () => (await playing(one)) >= 1, `${who} sees no picture in the call`, 120_000)
  }
  await phone.button('Turn the camera on').click({ timeout: 4000 }).catch(() => {})
  await until(async () => (await playing(phone)) === 2 && (await playing(friend)) === 2, 'not both pictures are there in the call', 90_000)
  await wait(3000)
  picture(name)
  await friend.button('Leave the call').click()
  await phone.page.getByTestId('call').waitFor({ state: 'detached' })
  say('A call with sound and both pictures, protected on both sides')
}

let failed = 0
let phone, friend
try {
  secureMedia()
  adb('root'); adb('wait-for-device')
  answerAll()
  // Some phones have none of Google's services. A web view from before 2024 also closes with them.
  if (process.env.WITHOUT_GOOGLE) say(shell('pm disable-user --user 0 com.google.android.gms'))
  shell('echo "_ --ignore-certificate-errors" > /data/local/tmp/webview-command-line; chmod 644 /data/local/tmp/webview-command-line')
  for (const port of [8018, 7443, 7881]) adb('reverse', `tcp:${port}`, `tcp:${port}`)
  say(`Android ${shell('getprop', 'ro.build.version.release')} (API ${shell('getprop', 'ro.build.version.sdk')}), ${shell('getprop', 'ro.product.cpu.abilist')}`)
  shell('pm', 'uninstall', APP, '|| true')

  if (process.env.BY_HAND) await installByHand(APK)
  const first = install(OLDER ?? APK)
  if (process.env.TOO_OLD) {
    // Nobody has updated anything on this phone since 2018. The app can't work there, and has to say why.
    shell('monkey', '-p', APP, '-c', 'android.intent.category.LAUNCHER', '1')
    await wait(25_000)
    picture('1-too-old')
    let seen = ''
    await until(() => { try { seen = adb('exec-out', 'uiautomator', 'dump', '/dev/tty').toString() } catch {} return /can’t start/.test(seen) && /Android System WebView/.test(seen) }, 'the app doesn’t say that the phone’s web view is too old', 40_000)
    say('The app says that Android System WebView needs an update')
    process.exit(0)
  }
  phone = await open(OLDER ? before : words)
  say(/Chrome\/[\d.]+/.exec(phone.agent)?.[0] ?? phone.agent)
  picture('1-first-screen')
  friend = await person(`mira${id}`, DESKTOP)
  const key = await phone.register(`tomas${id}`, 'Tomás', PASS)
  await phone.keepRecovery(key)
  say('An account on the server, with a recovery key')
  await friend.keepRecovery(await friend.register(`mira${id}`, 'Mira', PASS))
  await friend.button('New chat').first().click()
  await friend.page.getByLabel('Find people').fill(address('tomas'))
  await friend.page.locator('.person', { hasText: address('tomas') }).click()
  await friend.say('Is the boat dry?')
  await phone.page.getByTestId('invite').waitFor()
  await phone.button('Accept').click()
  // With the first chat the app asks whether it may show notifications.
  await wait(8000)
  await phone.sees('Is the boat dry?')
  await phone.say('Dry as a bone')
  await friend.sees('Dry as a bone')
  await wait(2500)
  picture('2-chat')
  say('Messages go both ways')
  await call(phone, friend, '3-call')

  if (OLDER) {
    // As when somebody downloads the next version and opens the file.
    const second = install(APK)
    check(second !== first, `both files say that they are version ${first}`)
    phone = await open()
    await wait(8000)
    await phone.page.getByRole('heading', { name: 'Chats' }).waitFor()
    await phone.chat('Mira').click()
    await phone.sees('Is the boat dry?')
    await phone.sees('Dry as a bone')
    say('After the update the account and the old messages are there')
    await friend.say('And the oars?')
    await phone.sees('And the oars?')
    await phone.say('In the shed')
    await friend.sees('In the shed')
    picture('4-after-the-update')
    say('Messages go both ways after the update')
    await call(phone, friend, '5-call-after-the-update')
  }
  const wanted = process.env.VERSION
  check(!wanted || (await phone.page.evaluate(() => window.__TAURI_INTERNALS__.invoke('plugin:app|version'))) === wanted, `the app isn’t version ${wanted}`)
  // Its server says that 9.9.9 is out.
  if (process.env.NACRE_TEST_NEWEST) {
    await phone.back()
    await phone.button('Settings').last().click()
    await phone.page.locator('.settings .row', { hasText: `Version ${process.env.NACRE_TEST_NEWEST} is out` }).waitFor()
    await phone.page.getByTestId('version').scrollIntoViewIfNeeded()
    check((await phone.page.getByTestId('version').textContent()) === `Nacre ${wanted}`, 'the settings don’t say which version this is')
    picture('6-settings')
    say('The settings say which version this is, and that a newer one is out')
  }
  // Closed for good and opened again.
  shell('am', 'force-stop', APP)
  phone = await open()
  await phone.chat('Mira').click()
  await phone.sees('Dry as a bone')
  say('Closed and opened again, everything is there')
  // Whoever presses a notification while the app is closed gets to its chat. Android starts it with what the
  // notification's maker wrote into it.
  const inChat = () => phone.page.locator('.conversation-title').isVisible()
  for (let press = 0; press < 3 && await inChat(); press++) { await phone.back(); await wait(2500) }
  const room = await phone.chat('Mira').getAttribute('data-room')
  check(room, 'the list doesn’t say which chat it is')
  shell('am', 'force-stop', APP)
  shell(`am start -n ${APP}/.MainActivity -a android.intent.action.MAIN -c android.intent.category.LAUNCHER --es LocalNotficationObject '${JSON.stringify({ id: 1, extra: { room } })}'`)
  phone = await open(words, false)
  await until(inChat, 'the chat of the notification doesn’t open', 30_000)
  say('A notification opens its chat when the app was closed')
  // While another app is open, a message still arrives and shows. From the list of chats, because what
  // drives this test lets the page believe that somebody still looks at it. The first press of Back may
  // only close the keyboard.
  for (let press = 0; press < 3 && await inChat(); press++) { await phone.back(); await wait(2500) }
  check(!(await inChat()), 'Back doesn’t lead to the list of chats')
  shell('input', 'keyevent', 'HOME')
  await wait(3000)
  await friend.say('Shall we row out?')
  // It doesn't say from whom, or what, until someone chooses that.
  const notices = () => shell('dumpsys', 'notification', '--noredact').split('NotificationRecord(').slice(1).filter((one) => one.includes(`pkg=${APP}`)).map((one) => /android\.text=\w+ \((.*)\)/.exec(one)?.[1])
  await until(() => notices().includes('New message'), 'a message doesn’t show while another app is open').catch((problem) => { throw new Error(`${problem.message}, only: ${notices().join(' | ')}`) })
  shell('monkey', '-p', APP, '-c', 'android.intent.category.LAUNCHER', '1')
  await phone.chat('Mira').click()
  await phone.sees('Shall we row out?')
  say('A message shows as a notification while another app is open')
  const google = () => shell('pidof com.google.android.gms.persistent || true')
  if (google()) {
    // Google's services restart whenever they update themselves. Nothing here may depend on them.
    const was = shell('pidof', APP)
    shell(`kill -9 ${google()} || true`)
    await wait(5000)
    check(shell('pidof', APP, '|| true') === was, 'Android closed the app when Google’s services restarted')
    say('Google’s services restarted, and the app stayed')
  }
  // A phone that runs out of memory ends the process that draws the page. The app comes back by itself.
  await wait(15_000)
  const was = shell('pidof', APP)
  shell('for one in $(ps -A -o PID,NAME | grep sandboxed_process | sed "s/^ *//" | cut -d" " -f1); do kill -9 $one; done; true')
  await until(() => { const now = shell('pidof', APP, '|| true'); return now && now !== was }, 'the app stays away after Android ended its page', 60_000)
  phone = await open(words, false)
  await phone.chat('Mira').click()
  await phone.sees('Dry as a bone')
  say('Android ended the page for its memory, and the app came back by itself')
  const crashes = adb('logcat', '-d', '-b', 'crash').toString()
  check(!crashes.includes(APP), `the app crashed: ${crashes.slice(0, 1500)}`)
  check(!phone.problems.length, `the page complains: ${phone.problems.join(' | ')}`)
  say('No crash')
} catch (error) {
  failed = 1
  console.log(`FAIL ${error.message.replace(/\u001b\[\d+m/g, '').split('\n').slice(0, 12).join(' | ')}`)
  picture('failed-phone')
  await friend?.shot(join(out, 'failed-friend.png')).catch(() => {})
  for (const [who, one] of [['phone', phone], ['friend', friend]]) {
    const text = await Promise.race([one?.page.evaluate(() => document.body.innerText.replace(/\s+/g, ' ').slice(0, 600)), wait(5000)]).catch((problem) => String(problem))
    console.log(`     ${who}: ${text}`)
  }
  try { console.log(shell('dumpsys window | grep -E "mCurrentFocus|mFocusedApp"')) } catch {}
}
await Promise.race([friend?.app.close(), wait(5000)])
process.exit(failed)
