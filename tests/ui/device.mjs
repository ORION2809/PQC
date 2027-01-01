// The real app on an emulator, a simulator or this computer, with the same
// words that Playwright gives us for a browser, so that one test fits both.
//
// The app was built with the feature `test-driver` and connects to us.
import { execFile, execFileSync, spawn } from 'node:child_process'
import { mkdtempSync, readFileSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { SERVER, SWIPE, words } from './person.mjs'

const APP = 'io.github.orion2809.nacre'
const wait = (ms) => new Promise((done) => setTimeout(done, ms))

/** Where the engine on the iPhone writes. The simulator's apps can write anywhere on the Mac. */
export const PHONE_LOG = join(tmpdir(), 'nacre-phone')
const PORTS = [8018, 7880, 7881, 4999]
/** How long the phone was away until now, in milliseconds. Whoever waits for something adds it. */
export let phoneAway = 0
/**
 * Asks the phone. On a busy computer the emulator can be "offline" for a minute, which says nothing
 * about the app: then this waits until it's back and asks again.
 */
export function adb(args, options = {}) {
  for (let turn = 0; ; turn++) {
    // A whole emulator can stop moving. Without a limit the test would wait for it for ever.
    try { return execFileSync('adb', args, { timeout: 60_000, ...options }) } catch (problem) {
      const away = /device offline|no devices|device '.*' not found|device still/.test(`${problem.message} ${problem.stderr ?? ''}`)
      if (turn === 4 || !(away || problem.code === 'ETIMEDOUT')) throw problem
      const start = Date.now()
      console.log('     the phone is away for a moment')
      if (away) try { execFileSync('adb', ['reconnect', 'offline'], { timeout: 10_000, stdio: 'ignore' }) } catch {}
      phoneThere()
      for (const port of PORTS) try { execFileSync('adb', ['reverse', `tcp:${port}`, `tcp:${port}`], { timeout: 10_000, stdio: 'ignore' }) } catch {}
      phoneAway += Date.now() - start
    }
  }
}
/**
 * Android itself has to answer, whatever the app does. When it says nothing for three minutes, the
 * emulator is gone or stands still: the test says so with the code 75, and starts again elsewhere.
 */
export function phoneThere() {
  for (const end = Date.now() + 180_000; Date.now() < end; ) {
    try { if (execFileSync('adb', ['shell', 'echo', 'here'], { timeout: 20_000, stdio: ['ignore', 'pipe', 'ignore'] }).toString().includes('here')) return } catch {}
    execFileSync('sleep', ['2'])
  }
  console.log('     the phone itself answers nothing for three minutes')
  process.exit(75)
}

const PLATFORMS = {
  android: {
    start() {
      for (const port of PORTS) adb(['reverse', `tcp:${port}`, `tcp:${port}`])
      // The app asks for each of these when it's needed. A test that wants to see that answers it itself.
      for (const one of process.env.NACRE_ASKS ? [] : ['CAMERA', 'RECORD_AUDIO', 'POST_NOTIFICATIONS']) adb(['shell', 'pm', 'grant', APP, `android.permission.${one}`])
      adb(['shell', 'am', 'start', '-n', `${APP}/.MainActivity`])
    },
    back: async () => void adb(['shell', 'input', 'keyevent', 'BACK']),
    /** Says yes to what Android asks, until the app may do all of this. Says whether it may. */
    async allow(...wanted) {
      const ask = (...args) => adb(['shell', ...args], { maxBuffer: 1 << 26 }).toString()
      const all = () => wanted.every((one) => new RegExp(`${one}: granted=true`).test(ask('dumpsys', 'package', APP)))
      for (const end = Date.now() + 90_000; Date.now() < end && !all(); await wait(1000)) {
        const screen = ask('rm -f /sdcard/nacre.xml; uiautomator dump /sdcard/nacre.xml > /dev/null; cat /sdcard/nacre.xml 2> /dev/null; true')
        const [, x, y, right, bottom] = screen.match(/permission_allow_(?:foreground_only_)?button"[^>]*bounds="\[(\d+),(\d+)\]\[(\d+),(\d+)\]"/)?.map(Number) ?? []
        if (right) ask('input', 'tap', `${(x + right) >> 1}`, `${(y + bottom) >> 1}`)
      }
      return all()
    },
    picture: () => adb(['exec-out', 'screencap', '-p'], { maxBuffer: 1 << 26 }),
    stop: () => adb(['shell', 'am', 'force-stop', APP]),
    /** What sweeping it out of the list of open apps does: the screen goes, the process may stay. */
    sweep: () => {
      const task = adb(['shell', 'am', 'stack', 'list']).toString().match(new RegExp(`taskId=(\\d+): ${APP}/`))?.[1]
      if (!task) throw new Error('The app has no screen to sweep away')
      adb(['shell', 'am', 'stack', 'remove', task])
    },
  },
  ios: {
    // A finger from the left edge. The simulator can't be touched from outside.
    back: (page) => page.evaluate(SWIPE),
    start() {
      for (const one of ['microphone', 'camera']) execFileSync('xcrun', ['simctl', 'privacy', 'booted', 'grant', one, APP])
      // What the engine writes down is kept, each start in a file of its own.
      const log = `${PHONE_LOG}-${(this.starts = (this.starts ?? 0) + 1)}.log`
      execFileSync('xcrun', ['simctl', 'launch', `--stdout=${log}`, `--stderr=${log}`, 'booted', APP], { env: { ...process.env, SIMCTL_CHILD_NACRE_LOG_FILE: `${log}.txt`, SIMCTL_CHILD_NACRE_LOG: 'warn,nacre_engine=info,matrix_sdk_ui::sync_service=info' } })
    },
    picture() {
      const file = join(mkdtempSync(join(tmpdir(), 'nacre-shot-')), 'shot.png')
      execFileSync('xcrun', ['simctl', 'io', 'booted', 'screenshot', file], { stdio: 'ignore' })
      return readFileSync(file)
    },
    stop: () => execFileSync('xcrun', ['simctl', 'terminate', 'booted', APP]),
    /** What the Mac and the app are doing. The simulator's apps are processes of the Mac. */
    // The simulator puts its own folder in front of the log's path.
    busy: `for one in ${PHONE_LOG}-*.log.txt ~/Library/Developer/CoreSimulator/Devices/*/data${PHONE_LOG}-*.log.txt "$(xcrun simctl get_app_container booted ${APP} data 2> /dev/null)/tmp/nacre-engine.txt"; do [ -s "$one" ] && echo "== $one, $(wc -l < "$one") lines" && grep -ivE 'token|eyJ' "$one" | tail -n 80 | cut -c1-260; done
      for one in $(pgrep -x Nacre); do lsof -nP -a -p $one -iTCP | awk '{print $8, $9, $10}' | sort | uniq -c | head -15; done
      curl -s -m 10 -o /dev/null -w 'the server answers %{http_code} after %{time_total} s\\n' ${SERVER}/_matrix/client/versions
      uptime; top -l 2 -n 12 -o cpu -stats pid,command,cpu,mem | tail -13
      for one in $(pgrep -x Nacre) $(ps -axo pid,comm | grep WebKit.WebContent | awk '{print $1}' | tail -2); do
        ps -o pid,etime,comm -p $one | cut -c1-200; sample $one 2 -mayDie 2> /dev/null | sed -n '/Call graph/,/Total number/p' | cut -c1-170 | head -60
      done`,
  },
  // The desktop app, to try all this without an emulator.
  desktop: {
    start() {
      const home = (this.home ??= mkdtempSync(join(tmpdir(), 'nacre-home-')))
      this.app = spawn(process.env.NACRE_APP, [], { env: { ...process.env, HOME: home, XDG_DATA_HOME: join(home, 'data'), NACRE_TEST_SECRET_FILE: join(home, 'secret'), NACRE_TEST_SIZE: '390x844' }, stdio: ['ignore', 'inherit', 'inherit'] })
    },
    picture: () => execFileSync('import', ['-window', 'root', 'png:-'], { maxBuffer: 1 << 26 }),
    stop() { this.app.kill() },
  },
}

/** Runs in the page. Finds elements the way a person names them. */
function toolbox() {
  const clean = (text) => (text ?? '').replace(/\s+/g, ' ').trim()
  const fits = (text, wanted, exact) => (exact ? clean(text) === clean(wanted) : clean(text).toLowerCase().includes(clean(wanted).toLowerCase()))
  const name = (one) => one.getAttribute('aria-label') ?? ([...(one.labels ?? [])].map((label) => label.textContent).join(' ') || one.textContent)
  const ROLES = {
    button: 'button:not([role]), [role=button]',
    textbox: 'textarea, input:not([type]), input[type=text], input[type=password]',
    dialog: 'dialog[open], [role=dialog], [role=alertdialog]',
    heading: 'h1, h2, h3, h4',
  }
  const visible = (one) => {
    const box = one.getBoundingClientRect()
    return box.width > 0 && box.height > 0 && getComputedStyle(one).visibility !== 'hidden'
  }
  function find(steps) {
    let found = [document.documentElement]
    for (const step of steps) {
      const inside = (css) => [...new Set(found.flatMap((one) => [...one.querySelectorAll(css)]))]
      if (step.css) found = inside(step.css)
      else if (step.role) found = inside(ROLES[step.role] ?? `[role=${step.role}]`).filter((one) => step.name === undefined || fits(name(one), step.name, step.exact))
      else if (step.label) found = inside('[aria-label], input, textarea, select').filter((one) => fits(one.getAttribute('aria-label') ?? [...(one.labels ?? [])].map((label) => label.textContent).join(' '), step.label, step.exact))
      else if (step.text) found = inside('*').filter((one) => fits(one.textContent, step.text, step.exact) && ![...one.children].some((child) => fits(child.textContent, step.text, step.exact)))
      else if (step.either) found = [...new Set(step.either.flatMap(find))]
      if (step.hasText) found = found.filter((one) => fits(one.textContent, step.hasText))
      if (step.at !== undefined) found = found.slice(step.at, step.at === -1 ? undefined : step.at + 1)
    }
    return found
  }
  const set = (field, value) => {
    const kind = field instanceof HTMLTextAreaElement ? HTMLTextAreaElement : HTMLInputElement
    Object.getOwnPropertyDescriptor(kind.prototype, 'value').set.call(field, value)
    field.dispatchEvent(new Event('input', { bubbles: true }))
  }
  return {
    count: (steps) => find(steps).length,
    one: (steps) => find(steps)[0],
    shows: (steps) => find(steps).some(visible),
    texts: (steps) => find(steps).map((one) => one.textContent),
    value: (steps) => find(steps)[0].value,
    /** Says what's in the way, or null when it was done. */
    act(steps, what, arg, turn) {
      // On a busy phone the answer can come too late, and the test asks again. One tap stays one tap.
      const done = (window.nacreDone ??= new Set())
      if (done.has(turn)) return null
      const all = find(steps).filter((one) => what === 'files' || visible(one))
      if (all.length !== 1) return `${all.length} elements`
      const [one] = all
      if (one.disabled || one.getAttribute('aria-disabled') === 'true') return 'it’s disabled'
      if (what === 'files') {
        const list = new DataTransfer()
        for (const { name, type, data } of arg) list.items.add(new File([Uint8Array.from(atob(data), (letter) => letter.charCodeAt(0))], name, { type }))
        one.files = list.files
        one.dispatchEvent(new Event('change', { bubbles: true }))
        done.add(turn)
        return null
      }
      one.scrollIntoView({ block: 'nearest' })
      const box = one.getBoundingClientRect()
      const at = { clientX: box.x + box.width / 2, clientY: box.y + box.height / 2, bubbles: true, cancelable: true }
      const top = document.elementFromPoint(at.clientX, at.clientY)
      if (!top || !(one.contains(top) || top.contains(one))) return `it’s covered by ${top?.className}`
      if (what === 'menu') top.dispatchEvent(new MouseEvent('contextmenu', { ...at, button: 2 }))
      if (what === 'click') {
        for (const kind of ['pointerdown', 'mousedown', 'pointerup', 'mouseup']) top.dispatchEvent(new (kind.startsWith('p') ? PointerEvent : MouseEvent)(kind, at))
        one.focus?.()
        one.click()
      }
      if (what === 'fill') {
        one.focus()
        set(one, arg)
      }
      if (what === 'key') one.dispatchEvent(new KeyboardEvent('keydown', { key: arg, bubbles: true, cancelable: true }))
      done.add(turn)
      return null
    },
  }
}

const TYPES = { jpg: 'image/jpeg', webm: 'video/webm', mp4: 'video/mp4', txt: 'text/plain' }

class Locator {
  constructor(page, steps) { Object.assign(this, { page, steps }) }
  with(step) {
    // It goes to the page as JSON, which has no patterns: nothing would ever fit, and nobody would know why.
    for (const [what, wanted] of Object.entries(step)) if (wanted instanceof RegExp) throw new Error(`On a phone ${what} has to be words, not ${wanted}`)
    return new Locator(this.page, [...this.steps, step])
  }
  locator(css, { hasText } = {}) { return this.with({ css, hasText }) }
  getByRole(role, { name, exact } = {}) { return this.with({ role, name, exact }) }
  getByLabel(label, { exact } = {}) { return this.with({ label, exact }) }
  getByText(text, { exact } = {}) { return this.with({ text, exact }) }
  getByTestId(id) { return this.with({ css: `[data-testid="${id}"]` }) }
  first() { return this.with({ at: 0 }) }
  last() { return this.with({ at: -1 }) }
  nth(at) { return this.with({ at }) }
  or(other) { return new Locator(this.page, [{ either: [this.steps, other.steps] }]) }
  ask(what, ...args) { return this.page.tool(what, this.steps, ...args) }
  /** Works on the one element, as in a window. */
  scrollIntoViewIfNeeded() { return this.evaluate((one) => one.scrollIntoView({ block: 'nearest' })) }
  async evaluate(work, arg) { await this.waitFor(); return this.page.evaluate(`([steps, arg]) => (${work})(window.nacreTools.one(steps), arg)`, [this.steps, arg]) }
  scrollIntoViewIfNeeded() { return this.evaluate((one) => one.scrollIntoView({ block: 'nearest' })) }
  count() { return this.ask('count') }
  isVisible() { return this.ask('shows') }
  allTextContents() { return this.ask('texts') }
  async textContent() { await this.waitFor(); return (await this.ask('texts'))[0] }
  inputValue() { return this.ask('value') }
  async waitFor({ state = 'visible', timeout = 45_000 } = {}) {
    await this.until(timeout, state === 'detached' ? 'it’s still there' : 'it isn’t there', async () => (state === 'detached' ? !(await this.ask('count')) : this.ask('shows')))
  }
  async until(timeout, problem, test) {
    let asks = Date.now() + 3000
    for (const end = Date.now() + timeout * (process.env.NACRE_PHONE === 'ios' ? 3 : 1); ; await wait(200)) {
      if (await test().catch(() => false)) return
      // The test signs in by hand here and there, and ten minutes later the app asks whether that was them.
      if (Date.now() > asks) {
        asks = Date.now() + 5000
        await this.page.evaluate(() => [...document.querySelectorAll('dialog[open]')].find((one) => one.innerText.includes('Did you sign in on another device?'))?.querySelectorAll('footer button, button').forEach((one) => one.innerText.trim() === 'Yes, that was me' && one.click())).catch(() => {})
      }
      if (Date.now() > end) {
        const page = await this.page.evaluate(() => { const all = document.body.innerText.replace(/\s+/g, ' '); return all.length > 500 ? `${all.slice(0, 150)} … ${all.slice(-350)}` : all }).catch(() => null)
        throw new Error(`${problem}: ${JSON.stringify(this.steps)} on the page “${page}”`)
      }
    }
  }
  async act(what, arg) {
    let problem
    // What was in the way at first can be another thing than at the end.
    const problems = new Set()
    const turn = `${Date.now()} ${Math.random()}`
    await this.until(45_000, `couldn’t ${what}`, async () => { if (problem = await this.ask('act', what, arg, turn)) problems.add(problem); return !problem }).catch((error) => { throw new Error(`${error.message} (${problems.size ? [...problems].join(', then ') : problem})`) })
  }
  click({ button } = {}) { return this.act(button === 'right' ? 'menu' : 'click') }
  fill(text) { return this.act('fill', text) }
  press(key) { return this.act('key', key) }
  async pressSequentially(text, { delay = 30 } = {}) {
    const before = await this.inputValue()
    for (let end = 1; end <= text.length; end++) {
      await this.fill(before + text.slice(0, end))
      await wait(delay)
    }
  }
  setInputFiles(path) {
    const name = path.split('/').at(-1)
    return this.act('files', [{ name, type: TYPES[name.split('.').at(-1)], data: readFileSync(path).toString('base64') }])
  }
}

export async function device(kind, server) {
  const platform = PLATFORMS[kind]
  let line
  const waiting = new Map()
  const listener = createServer((socket) => {
    line = socket
    socket.on('error', () => {})
    createInterface({ input: socket }).on('line', (text) => {
      const { id, ok, error, page: seen } = JSON.parse(text)
      if (seen !== undefined) return console.log(`     ? the page itself says: ${seen}`)
      const answer = waiting.get(id)
      waiting.delete(id)
      if (error) answer?.reject(new Error(error))
      else answer?.resolve(ok)
    })
  })
  await new Promise((done) => listener.listen(4999, '127.0.0.1', done))
  let next = 1
  let looked = 0
  const script = (text) => new Promise((resolve, reject) => {
    const id = next++
    waiting.set(id, { resolve, reject })
    setTimeout(() => {
      if (!waiting.delete(id)) return
      reject(new Error('the app didn’t answer'))
      if (!platform.busy || looked++ > 2) return
      const probe = next++
      waiting.set(probe, { resolve: (loads) => console.log(`     ? loads: ${loads.join(', ')}`), reject() {} })
      line?.write(`${JSON.stringify({ id: probe, probe: true })}\n`)
      execFile('bash', ['-c', platform.busy], { maxBuffer: 1 << 26 }, (_, said) => console.log(`${text.slice(-160)}\n${said}`.replace(/^/gm, '     ? ')))
    }, 15_000)
    if (!line) return reject(new Error('the app hasn’t connected'))
    line.write(`${JSON.stringify({ id, script: text })}\n`)
  })
  const page = {
    evaluate: (work, arg) => script(`(${work})(${JSON.stringify(arg) ?? ''})`),
    tool: (what, ...args) => script(`(window.nacreTools ??= (${toolbox})()).${what}(...${JSON.stringify(args)})`),
    async screenshot({ path }) { writeFileSync(path, platform.picture()) },
    setDefaultTimeout() {},
  }
  const root = new Locator(page, [])
  for (const word of ['locator', 'getByRole', 'getByLabel', 'getByText', 'getByTestId']) page[word] = (...args) => root[word](...args)

  const open = async () => {
    platform.start()
    for (let tries = 0; ; tries++) {
      if (await page.tool('shows', [{ css: 'body' }]).catch(() => false)) break
      if (tries > 240) throw new Error('the app never connected')
      await wait(500)
    }
    // Without a window manager no window has the focus. A phone's app has it.
    if (kind === 'desktop') await page.evaluate(() => { document.hasFocus = () => true })
    // Neither has a microphone or a camera, so the test brings some.
    if (kind !== 'android') await page.evaluate(() => {
      const media = navigator.mediaDevices
      if (!media) throw new Error('this page can’t reach any microphone or camera')
      MediaDevices.prototype.getUserMedia = async ({ audio, video }) => {
        const tracks = []
        if (audio) {
          const context = new AudioContext()
          const tone = context.createOscillator()
          const end = context.createMediaStreamDestination()
          tone.connect(end)
          tone.start()
          tracks.push(...end.stream.getAudioTracks())
        }
        if (video) {
          const canvas = Object.assign(document.createElement('canvas'), { width: 320, height: 180 })
          const paint = canvas.getContext('2d')
          setInterval(() => {
            paint.fillStyle = 'rgb(0 135 0)'
            paint.fillRect(0, 0, 320, 180)
            paint.fillStyle = 'white'
            paint.fillRect((Date.now() / 20) % 320, 80, 20, 20)
          }, 100)
          tracks.push(...canvas.captureStream(10).getVideoTracks())
        }
        return new MediaStream(tracks)
      }
    })
    // What the app says about itself, for the moment when a step fails.
    await page.evaluate(() => {
      const kept = (window.nacreLog = [])
      const keep = (level, parts) => {
        kept.push(`${new Date().toISOString().slice(11, 23)} ${level} ${parts.map((part) => (part instanceof Error ? `${part.name}: ${part.message}` : typeof part === 'object' ? JSON.stringify(part)?.slice(0, 200) : String(part))).join(' ')}`.replace(/access_token=[^&\s"]+/g, 'access_token=…').slice(0, 400))
        if (kept.length > 300) kept.shift()
      }
      for (const level of ['info', 'log', 'warn', 'error']) {
        const say = console[level].bind(console)
        console[level] = (...parts) => { keep(level, parts); say(...parts) }
      }
      addEventListener('error', (event) => keep('error', [event.message]))
      addEventListener('unhandledrejection', (event) => keep('rejected', [event.reason]))
      // Counts what a call sends and gets.
      window.nacreLinks = []
      const Link = window.RTCPeerConnection
      if (Link) window.RTCPeerConnection = class extends Link { constructor(...rest) { super(...rest); window.nacreLinks.push(this) } }
    })
  }
  await open()
  const report = () => page.evaluate(async () => {
    const media = []
    for (const link of window.nacreLinks) {
      if (link.connectionState === 'closed') continue
      for (const one of (await link.getStats()).values()) if (/bound-rtp/.test(one.type)) media.push(`${link.connectionState} ${one.type} ${one.kind} packets ${one.packetsReceived ?? one.packetsSent} frames ${one.framesDecoded ?? one.framesEncoded ?? '-'} ${one.decoderImplementation ?? one.encoderImplementation ?? ''}`)
    }
    const view = document.querySelector('.timeline')
    // Whether the engine still answers, and what it thinks of its connection.
    const ask = (command) => Promise.race([window.__TAURI_INTERNALS__?.invoke('engine', { command, args: {} }).then((one) => JSON.stringify(one).slice(0, 200), (error) => `no: ${JSON.stringify(error)}`), new Promise((done) => setTimeout(() => done('nothing for 5 s'), 5000))])
    const engine = { state: await ask('app.state'), profile: await ask('account.profile') }
    // How the chats stand in the engine. If that is newer than the list on the screen, the news of it didn't come.
    engine.rooms = await Promise.race([window.__TAURI_INTERNALS__?.invoke('engine', { command: 'rooms.list', args: {} }).then(({ rooms, order }) => JSON.stringify([order, rooms.map((one) => [one.at, one.in_call, one.unread, one.preview?.content?.kind, one.preview?.content?.text?.slice(0, 40)])]), (error) => `no: ${JSON.stringify(error)}`), new Promise((done) => setTimeout(() => done('nothing for 8 s'), 8000))])
    const words = (css) => document.querySelector(css)?.innerText.replace(/\s+/g, ' ').slice(0, 300)
    return { engine, said: words('.toasts'), box: words('.composer'), looks: `${document.visibilityState}, focus ${document.hasFocus()}, ${innerWidth}x${innerHeight} (page ${document.documentElement.clientHeight}, seen ${Math.round(visualViewport?.height)} from ${Math.round(visualViewport?.pageTop)}, keyboard ${document.documentElement.style.getPropertyValue("--keyboard")}) at ${devicePixelRatio}, timeline ${view ? `${view.scrollTop}+${view.clientHeight} of ${view.scrollHeight}` : 'closed'}`, browser: navigator.userAgent, transform: typeof window.RTCRtpScriptTransform, streams: typeof window.RTCRtpSender?.prototype.createEncodedStreams, devices: (await navigator.mediaDevices?.enumerateDevices().catch(() => []))?.map((one) => one.kind), media, log: window.nacreLog.splice(0).slice(-40) }
  })
  const problems = []
  /** Closes the whole app, runs `meanwhile`, and opens it again. */
  const reopen = async (meanwhile, stop = () => platform.stop()) => {
    stop()
    line?.destroy()
    line = undefined
    await wait(1500)
    await meanwhile?.()
    await open()
  }
  /** What the machine and the engine are doing, for the moment when a step fails. */
  const look = platform.busy && (() => execFileSync('bash', ['-c', platform.busy], { maxBuffer: 1 << 26, timeout: 60_000 }).toString())
  const app = { report, look, reopen, sweep: platform.sweep, allow: platform.allow, async close() { platform.stop(); line?.destroy(); listener.close() } }
  return words({ app, page, problems, server, back: platform.back && (() => platform.back(page)) })
}
