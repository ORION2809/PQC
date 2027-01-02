// One device in someone's hand: the real interface in a window, with an ear on what it asks the engine.
import { closeSync, openSync, readFileSync, readSync, readdirSync, rmSync } from 'node:fs'
import { join } from 'node:path'
import { REPO } from './stack.mjs'
import { until, wait } from './dice.mjs'
import { electron } from '../ui/electron.mjs'
import { passing } from '../passing.mjs'

export const SIZES = { phone: '390x844', small: '320x568', desktop: '1280x820', tablet: '820x1180' }

/** Runs in the page before the app does. */
function ear({ skew, sluggish = 0 }) {
  // The page's own idea of the time follows the clock of its device, also when a day passes at once.
  const Real = Date
  window.shiftClock = (skew) => {
    window.Date = class extends Real {
      constructor(...rest) { rest.length ? super(...rest) : super(Real.now() + skew) }
      static now() { return Real.now() + skew }
    }
  }
  if (skew) window.shiftClock(skew)
  const ear = (window.ear = { pending: new Map(), rooms: null, opened: [], state: null, online: null, writing: {}, times: {}, sluggish })
  const short = (args) => JSON.parse(JSON.stringify(args ?? {}, (key, value) => (typeof value === 'string' && value.length > 6000 ? `${value.length} letters` : value)))
  const tell = (one) => window.told?.(one)
  ear.asked = (id, command, args) => {
    ear.pending.set(id, { command, args: short(args), at: performance.now() })
    if (command === 'timeline.open') {
      const others = ear.opened.filter((room) => room !== args.room)
      // Forwarding opens a chat behind the one on the screen.
      const behind = [...document.querySelectorAll('.dialog')].some((one) => one.textContent.startsWith('Forward to'))
      ear.opened = behind ? [args.room, ...others] : [...others, args.room]
    }
    ear.times[command] = (ear.times[command] ?? 0) + 1
    if (command === 'timeline.close') ear.opened = ear.opened.filter((room) => room !== args.room)
  }
  // What the engine told the interface about each open chat, put together without any hurry. When a
  // message is missing on the screen, this says which of the two lost it.
  ear.told = {}
  const name = (item) => ({ event: item.event ?? null, at: item.at ?? null, kind: item.kind, text: (item.text ?? '').slice(-24), ...(item.problem && { problem: item.problem }) })
  ear.follow = (room, session, changes, items) => {
    const all = (ear.told[room] ??= {})
    const one = (all[session] ??= { early: [], items: null, steps: [] })
    if (items) { one.items = items.map(name); changes = one.early; one.steps.push(`open ${items.length}`) }
    else if (!one.items) return void one.early.push(...changes)
    for (const change of changes) {
      const { op, at } = change
      one.steps.push(`${op} ${at ?? change.length ?? change.items?.length ?? ''}`)
      if (op === 'reset') one.items = change.items.map(name)
      else if (op === 'append') one.items.push(...change.items.map(name))
      else if (op === 'insert') one.items.splice(at, 0, name(change.item))
      else if (op === 'set') one.items[at] = name(change.item)
      else if (op === 'remove') one.items.splice(at, 1)
      else if (op === 'truncate') one.items.length = Math.min(one.items.length, change.length)
    }
    for (const old of Object.keys(all)) if (Number(old) < session - 200 || Object.keys(all).length > 6 && Number(old) === Math.min(...Object.keys(all).map(Number))) delete all[old]
  }
  // An older list can come after a newer one, see order.ts.
  let newest = null
  const listed = ({ rooms, order }) => {
    if (order && newest && order[0] === newest[0] && order[1] < newest[1]) return
    newest = order
    ear.rooms = rooms
  }
  ear.answered = (id, ok, error) => {
    const one = ear.pending.get(id)
    if (!one) return
    ear.pending.delete(id)
    if (one.command === 'rooms.list' && ok) listed(ok)
    if (one.command === 'timeline.open' && ok) ear.follow(one.args.room, ok.session, [], ok.items)
    if (ok?.phase) ear.state = ok
    if (['timeline.typing', 'timeline.save_draft', 'media.get', 'rooms.info', 'trust.changed', 'trust.contact', 'timeline.older', 'calls.members'].includes(one.command) && !error) return
    tell({ command: one.command, args: one.args, error: error ?? null, asks: Boolean(ok?.newcomers?.length || ok?.changed !== undefined), room: ok?.room, ms: Math.round(performance.now() - one.at) })
  }
  ear.event = (event, data) => {
    if (event === 'rooms.list') listed(data)
    if (event === 'app.state') ear.state = data
    if (event === 'app.connection') ear.online = data
    if (event === 'timeline.not_changed') tell({ command: event, args: { room: data.room }, error: null })
    if (event === 'timeline.changes') ear.follow(data.room, data.session, data.changes)
    if (event === 'timeline.typing') { ear.writing[data.room] = data.people; ear.typing = (ear.typing ?? 0) + 1 }
  }
  // Asks the engine something behind the interface's back.
  const own = new Map()
  let socket = null
  ear.run = (command, args = {}) => new Promise((resolve, reject) => {
    const id = 1e9 + own.size
    own.set(id, ({ ok, error }) => (error ? reject(Object.assign(new Error(error.message), { code: error.code })) : resolve(ok)))
    Socket.prototype.send.call(socket, JSON.stringify({ id, command, args }))
  })
  // What the engine would say only an hour later, like the question about a new device.
  ear.say = (event, data) => socket.dispatchEvent(new MessageEvent('message', { data: JSON.stringify({ event, data }) }))
  const late = new WeakMap()
  const soon = (event, act) => {
    if (!late.has(event)) late.set(event, ear.behind ?? Math.random() * ear.sluggish)
    if (late.get(event) > 0) setTimeout(act, late.get(event))
    else act()
  }
  const Socket = window.WebSocket
  window.WebSocket = class extends Socket {
    constructor(url, ...rest) {
      super(url, ...rest)
      if (!/\/engine\?profile=/.test(url)) return
      this.addEventListener('message', (event) => {
        const { data } = event, message = JSON.parse(data)
        if (own.has(message.id)) return void own.get(message.id)(message)
        if (message.event) ear.event(message.event, message.data)
        else soon(event, () => ear.answered(message.id, message.ok, message.error))
      })
      this.addEventListener('close', () => {
        for (const [, one] of ear.pending) tell({ command: one.command, args: one.args, error: { code: 'gone', message: 'the engine went away' }, ms: Math.round(performance.now() - one.at) })
        ear.pending.clear()
      })
      this.ours = true
      socket = this
    }
    // A busy phone answers late, and not in the order in which it was asked. What it tells by
    // itself comes meanwhile.
    set onmessage(heard) {
      if (!this.ours) return void (super.onmessage = heard)
      super.onmessage = (event) => (JSON.parse(event.data).event ? heard(event) : soon(event, () => heard(event)))
    }
    send(data) {
      if (this.ours) {
        const { id, command, args } = JSON.parse(data)
        ear.asked(id, command, args)
      }
      super.send(data)
    }
  }
  // A dozen cameras at once are too much for one computer, so everyone sends a small picture.
  const ask = MediaDevices.prototype.getUserMedia
  MediaDevices.prototype.getUserMedia = function (want) { return ask.call(this, want?.video ? { ...want, video: { width: 320, height: 180, frameRate: 8 } } : want) }
  const share = MediaDevices.prototype.getDisplayMedia
  if (share) MediaDevices.prototype.getDisplayMedia = function (want) { return share.call(this, { ...want, video: { width: 640, height: 480, frameRate: 4 } }) }
  // What the clipboard got. There is only one on this computer, for everyone.
  Object.defineProperty(navigator, 'clipboard', { value: { writeText: async (text) => void (ear.copied = text), readText: async () => ear.copied ?? '' } })
}

/** What can be seen, in the page. */
function look() {
  const text = (one) => (one?.innerText ?? one?.textContent ?? '').trim()
  const rows = [...document.querySelectorAll('.chat-list .chat-row')]
  const open = document.querySelector('.home')?.dataset.open === 'true'
  const windows = [...document.querySelectorAll('dialog[open]:not(.incoming)')]
  // The one on top is the one that opened last, wherever it stands in the page. Only that one can be pressed.
  const { left, top, width, height } = windows.at(-1)?.getBoundingClientRect() ?? {}
  const above = windows.length > 1 ? document.elementFromPoint(left + width / 2, top + height / 2)?.closest('dialog') : null
  if (windows.includes(above)) windows.push(...windows.splice(windows.indexOf(above), 1))
  const dialogs = windows.map((one) => one.getAttribute('aria-label') ?? '')
  const field = document.querySelector('.composer textarea')
  return {
    heading: text(document.querySelector('.start h1')) || (document.querySelector('.home') ? 'home' : document.querySelector('.splash') ? 'splash' : ''),
    state: window.ear?.state?.phase, online: window.ear?.online, offline: Boolean(document.querySelector('.offline')),
    open, title: text(document.querySelector('.conversation-title b')), room: open ? window.ear?.opened.at(-1) : null,
    status: text(document.querySelector('.conversation-title small')),
    dialogs, menu: Boolean(document.querySelector('.menu')), picker: Boolean(document.querySelector('.emoji-picker')), details: Boolean(document.querySelector('.details')),
    draft: field?.value ?? null, editing: text(document.querySelector('.editing b')) || null, recording: Boolean(document.querySelector('.recording')),
    changed: Boolean(document.querySelector('.changed')), blocked: Boolean(document.querySelector('.blocked')),
    invites: document.querySelectorAll('[data-testid=invite]').length, rows: rows.length,
    filter: text(document.querySelector('.chip[aria-selected=true]')), query: document.querySelector('.chat-list input[type=search]')?.value ?? '',
    call: document.querySelector('[data-testid=call]')?.dataset.status ?? (document.querySelector('.small-call') ? 'small' : null),
    incoming: Boolean(document.querySelector('[data-testid=incoming]')), ongoing: Boolean(document.querySelector('.ongoing')),
    toasts: [...document.querySelectorAll('.toast')].map((one) => ({ text: text(one), error: one.classList.contains('error') })),
    problems: [...document.querySelectorAll('.field-error')].map(text),
    waiting: [...(window.ear?.pending.values() ?? [])].map((one) => ({ command: one.command, ms: Math.round(performance.now() - one.at) })),
    spinners: [...document.querySelectorAll('.spinner:not(.still)')].filter((one) => one.getClientRects().length).map((one) => one.getAttribute('aria-label') ?? one.parentElement?.className ?? ''),
    size: [innerWidth, innerHeight], wide: document.documentElement.scrollWidth > innerWidth + 1,
  }
}

/** The messages of the open chat, as they stand on the screen. */
function messages() {
  return [...document.querySelectorAll('.timeline .message')].map((one) => {
    const bubble = one.querySelector('.bubble')
    const bodies = [...bubble.querySelectorAll('.body')]
    const words = bodies.at(-1)?.textContent ?? ''
    return {
      event: one.dataset.event ?? null, own: one.dataset.own === 'true', state: one.dataset.state, quiet: bubble.classList.contains('quiet'),
      text: words, quote: bubble.querySelector('.quoted span')?.textContent ?? null, edited: /edited/.test(bubble.querySelector('.meta')?.textContent ?? ''),
      file: bubble.querySelector('.file b')?.textContent ?? bubble.querySelector('.picture-button')?.getAttribute('aria-label') ?? (bubble.querySelector('.sound') ? 'sound' : null),
      broken: Boolean(bubble.querySelector('.picture-gone')), why: bubble.querySelector('.picture-gone')?.dataset.why, warning: one.querySelector('.warning:not(.failed)')?.textContent.trim() ?? null,
      reactions: [...one.querySelectorAll('.reactions button')].map((button) => `${button.firstChild.textContent}${button.querySelector('small')?.textContent ?? 1}${button.getAttribute('aria-pressed') === 'true' ? '*' : ''}`).sort(),
      tick: one.querySelector('.meta svg[aria-label]:last-child')?.getAttribute('aria-label') ?? null,
      dies: Boolean(bubble.querySelector('.meta [aria-label=Disappears]')),
    }
  })
}

export class Gadget {
  /** @param owner the person, @param engine from `stack().device()` */
  constructor(owner, engine, size, heard) {
    Object.assign(this, { owner, engine, size, heard, name: engine.name, problems: [], skew: 0 })
  }
  async open() {
    const { app, page } = await electron({
      args: ['--no-sandbox', '--js-flags=--expose-gc', join(REPO, 'tests/ui/window.cjs')],
      env: { ...process.env, LD_PRELOAD: '', LC_ALL: 'C.UTF-8', NACRE_WINDOW_DATA: (this.data ??= passing('nacre-user')), NACRE_WINDOW_SIZE: SIZES[this.size], NACRE_WINDOW_URL: 'about:blank' },
    })
    Object.assign(this, { app, page })
    this.page.setDefaultTimeout(12_000)
    this.page.on('pageerror', (error) => this.trouble('page', `${error.message.slice(0, 160)}\n${(error.stack ?? '').split('\n').filter((line) => /^\s*at /.test(line)).slice(0, 9).map((line) => line.trim().replace(/\(?https?:\/\/[^ ]*\/assets\/|\(app:\/\/[^ ]*\/assets\//, '(')).join(' < ')}`))
    this.page.on('crash', () => this.trouble('crash', 'the window crashed'))
    this.page.on('console', (line) => line.type() === 'error' && this.trouble('console', `${line.text()} ${line.location().url.split('?')[0].replace(/^https?:\/\/[^/]*/, '')}`))
    this.page.on('dialog', (dialog) => dialog.dismiss().catch(() => {}))
    await this.page.exposeBinding('told', (_, one) => this.heard(this, one))
    await this.page.addInitScript(ear, { skew: this.skew * 1000, sluggish: Number(process.env.NACRE_SLUGGISH ?? 0) })
    // As many times slower as this says, like a busy test machine or an old phone.
    if (process.env.NACRE_SLOW_PAGE) await (await this.page.context().newCDPSession(this.page)).send('Emulation.setCPUThrottlingRate', { rate: Number(process.env.NACRE_SLOW_PAGE) })
    await this.page.goto(this.engine.url)
    // On a busy machine the page can lose its line to the engine right at the start. The app itself has no such line.
    for (let tries = 0; tries < 3; tries++) {
      if (await until(async () => (await this.look()).heading !== 'splash', 15_000, 200)) break
      await this.page.goto(this.engine.url)
    }
    // Some have an old phone. A page that is always quick here never shows what goes wrong there.
    if (process.env.NACRE_OLD_PHONES && this.owner.processor) await (await this.page.context().newCDPSession(this.page)).send('Emulation.setCPUThrottlingRate', { rate: this.owner.processor })
  }
  trouble(kind, text) {
    this.problems.push({ at: Date.now(), kind, text: text.replace(/access_token=[^&\s]+/g, 'access_token=…').slice(0, 900) })
  }
  look() { return this.page.evaluate(look) }
  messages() { return this.page.evaluate(messages) }
  rooms() { return this.page.evaluate(() => window.ear?.rooms ?? null) }
  /** Asks the engine again what is in a chat. This cuts the interface off from its news, so only at the end. */
  diagnose(room, event, at = 0) {
    return this.page.evaluate(async ([room, event, at]) => {
      // On a real phone nobody listens in.
      const all = window.ear?.told[room] ?? {}
      const last = Object.entries(all).at(-1)
      const from = last?.[1].items ?? []
      return { sessions: Object.keys(all), told: from.some((one) => one.event === event), toldCount: from.length, around: at && [from.findLast((one) => one.at && one.at <= at), from.find((one) => one.at > at)].map((one) => one && [one.event, one.at - at]), begins: from.some((one) => one.kind === 'start'), steps: last?.[1].steps.slice(-25), tail: from.slice(-4), is: from.find((one) => one.event === event) ?? null, drawn: Boolean(document.querySelector(`[data-event="${event}"]`)) }
    }, [room, event, at])
  }
  /** The events of a chat as they are stored, when it's opened again from there. */
  async stored(room) {
    const events = await this.page.evaluate(async (room) => {
      await window.ear.run('timeline.open', { room, afresh: true })
      for (let time = 0; time < 40; time++) if ((await window.ear.run('timeline.older', { room })).at_start) break
      const { items } = await window.ear.run('timeline.open', { room })
      return items.flatMap((one) => one.event ?? [])
    }, room).catch(() => null)
    // The interface got none of that news.
    await this.reload().catch(() => {})
    return events
  }
  /**
   * The lines of the engine's log that fit. A piece cut out of a text keeps the whole text in memory, and with a log of a
   * hundred megabytes a few findings filled all there was. So each line is a text of its own, and only a part is read at once.
   */
  lines(fits) {
    const found = [], file = openSync(this.engine.log, 'r'), part = Buffer.alloc(4_000_000)
    try {
      for (let rest = Buffer.alloc(0), size; (size = readSync(file, part)) > 0 || rest.length;) {
        const all = Buffer.concat([rest, part.subarray(0, size)]), end = size > 0 ? all.lastIndexOf(10) + 1 : all.length
        for (const line of all.toString('utf8', 0, size ? Math.max(0, end - 1) : end).replace(/\u001b\[\d+m/g, '').split('\n')) if (fits(line)) found.push(Buffer.from(line).toString())
        if (!size) break
        rest = Buffer.from(all.subarray(end))
      }
    } finally { closeSync(file) }
    return found
  }
  /** What the engine wrote down about messages that it couldn't send. */
  unsent() { return this.said(/when sending request/) }
  said(pattern) {
    try { return this.lines((line) => pattern.test(line)).slice(-4).map((line) => line.replace(/access_token=[^&\s]+/g, '…').slice(0, 500)) } catch { return [] }
  }
  /** Where the engine broke off, each with the line of words that follows it. */
  panics() {
    let next = false
    try {
      const lines = this.lines((line) => { const it = next || line.includes(' panicked at '); next = line.includes(' panicked at '); return it })
      return lines.flatMap((line, at) => (line.includes(' panicked at ') ? [`${line} ${lines[at + 1] ?? ''}`.slice(0, 600)] : []))
    } catch { return [] }
  }
  /** What the engine wrote down around a time, for a message that is nowhere. */
  about(at) {
    try {
      const near = (line) => { const then = Date.parse(line.slice(0, 27)); return then > at - 3000 && then < at + 30_000 }
      return this.lines((line) => /^\d{4}-/.test(line) && near(line)).slice(0, 40).map((line) => line.replace(/access_token=[^&\s]+/g, 'access_token=…').slice(11, 260))
    } catch { return [] }
  }
  /** What the server told this device about a chat before and after a time, and in which order. */
  news(room, at) {
    try {
      const told = this.lines((line) => line.includes('matrix_sdk::news') && line.includes(room))
      const from = told.findIndex((line) => Date.parse(line.slice(0, 27)) > at - 2000)
      return from < 0 ? [] : told.slice(Math.max(0, from - 8), from + 44).map((line) => `${line.slice(11, 23)} ${/limited=(true)/.test(line) ? 'with a gap ' : ''}${line.replace(/.*matrix_sdk::news: /, '').replace(/ room_id=.*/, '').slice(0, 360)}`)
    } catch { return [] }
  }
  /** What the engine wrote down about one key: when it was given to somebody, with the message that carried it, and when it came. */
  keyStory(session, user) {
    try {
      const lines = this.lines((line) => line.includes(session))
      const given = lines.filter((line) => line.includes('Created batch')).map((line) => [line.slice(11, 23), ...[...line.matchAll(/\("(\w+)", "([^"]+)", "(\w+)"\)/g)].filter((one) => one[2] === user).map((one) => `${one[3]} by ${one[1]}`)])
      return { given: given.slice(0, 8), missed: lines.filter((line) => /Can't find the room key/.test(line)).map((line) => line.slice(11, 19)).filter((at, k, all) => !k || k === all.length - 1), came: lines.filter((line) => /handle_key|m\.room_key/.test(line) && !/Can't find the room key/.test(line)).slice(0, 5).map((line) => [line.slice(11, 23), /message_index=\d+/.exec(line)?.[0], line.split('}: ').at(-1).slice(0, 90)]) }
    } catch { return null }
  }
  /** What this device wrote down about a message from another device that carried a key. */
  carried(message) {
    try {
      return this.lines((line) => message && line.includes(message)).slice(0, 3).map((line) => `${line.slice(11, 23)} ${line.replace(/.*matrix_sdk/, 'matrix_sdk').slice(0, 260)}`)
    } catch { return [] }
  }
  /** What the engine wrote down about keys around a time, for a message that can't be opened. */
  aboutKeys(at) {
    try {
      const near = (line) => { const then = Date.parse(line.slice(0, 27)); return then > at - 90_000 && then < at + 20_000 }
      return this.lines((line) => /^\d{4}-/.test(line) && near(line) && /sendToDevice|to-device|claim|session|room key|withheld|been deleted|one-time/i.test(line)).slice(-6).map((line) => line.replace(/access_token=[^&\s]+/g, '…').replace(/one_time_key: .*?\}, (?=\w+:)/, '').slice(0, 320))
    } catch { return [] }
  }
  /** Asks the engine itself for older messages, and tells what it says and how long that takes. */
  askOlder(room) {
    return this.page.evaluate(async (room) => {
      const said = []
      for (let time = 0; time < 3; time++) {
        const from = Date.now()
        const answer = await Promise.race([window.ear.run('timeline.older', { room }).catch((error) => error.code ?? error.message), new Promise((done) => setTimeout(() => done('nothing for 20 s'), 20_000))])
        said.push([answer?.at_start ?? answer, Date.now() - from])
      }
      return said
    }, room).catch(() => null)
  }
  shot(path) { return this.page.screenshot({ path, timeout: 10_000 }).catch(() => {}) }
  button(name, within = this.page) { return within.getByRole('button', { name, ...(typeof name === 'string' && { exact: true }) }) }
  get field() { return this.page.getByRole('textbox', { name: 'Message', exact: true }) }

  async reload() { await this.page.goto(this.engine.url) }
  /** The system ends the app, and its owner opens it again. */
  async crash(meanwhile = 800) {
    await this.engine.kill()
    await wait(meanwhile)
    await this.engine.up()
    await this.reload()
  }
  /** For good. What the window kept on the disk is about 3 MB, and goes too. */
  async close() {
    await this.app?.close().catch(() => {})
    if (this.data) rmSync(this.data, { recursive: true, force: true, maxRetries: 3 })
  }

  /** A changed message is asked about first when somebody joined after it went out. These people always want it to go. */
  async sendItToo() {
    // On a real phone nobody sees whether the engine still thinks about it.
    let quiet = 0
    const asked = await until(async () => {
      const now = await this.look()
      if (now.dialogs.some((one) => one.startsWith('Send it to '))) return 'asked'
      quiet = now.waiting?.some((one) => one.command === 'timeline.edit') ? 0 : quiet + 1
      return quiet > 5
      // Without a connection the engine asks the server for a while who is in the chat.
    }, 40_000, 100)
    if (asked === 'asked') await this.button('Send').last().click()
  }

  /** Everything that lies on top goes away, the way a person does it. */
  async tidy() {
    for (let tries = 0; tries < 8; tries++) {
      const now = await this.look()
      // Someone's request to compare can lie on top of it.
      if (now.recording && !now.dialogs.length) { await this.button('Throw away').click().catch(() => {}); continue }
      if (now.menu || now.picker) { await this.page.keyboard.press('Escape'); await wait(80); if ((await this.look()).menu) await this.page.locator('.menu-back').click({ position: { x: 2, y: 2 } }).catch(() => {}); continue }
      if (now.dialogs.length) {
        // This question stays until it's answered.
        if (now.dialogs.at(-1).startsWith('Did you add ')) { await this.page.getByRole('button', { name: /^Yes, (it’s|they’re) mine$/ }).click({ timeout: 3000 }).catch(() => {}); await until(async () => !(await this.look()).dialogs.some((one) => one.startsWith('Did you add ')), 5000, 100); continue }
        // So does this one, after somebody has started over.
        if (/^Keep th(is person|ese people) blocked\?$/.test(now.dialogs.at(-1))) { await this.button('Keep blocked').click({ timeout: 3000 }).catch(() => {}); await wait(300); continue }
        // Something came in between when they removed one of their devices.
        if (/^Th(is device isn|ese devices aren)’t removed yet$/.test(now.dialogs.at(-1))) { await this.button(/^Keep (it|them)$/).click({ timeout: 3000 }).catch(() => {}); await wait(300); continue }
        // Another test signed in by hand.
        if (now.dialogs.at(-1) === 'Did you sign in on another device?') { await wait(700); await this.button('Yes, that was me').click({ timeout: 3000 }).catch(() => {}); await wait(120); continue }
        if (now.dialogs.at(-1) === 'Don’t send it?' || /^Don’t send these \d+ files\?$/.test(now.dialogs.at(-1))) { await this.button('Don’t send').last().click({ timeout: 3000 }).catch(() => {}); await wait(120); continue }
        // The last one is on top. Escape is what the system offers everywhere.
        await this.page.keyboard.press('Escape')
        await wait(120)
        continue
      }
      // A call that fills the screen is made small, to get at the rest.
      if (now.call && now.call !== 'small') { await this.button('Make the call small').click({ timeout: 2000 }).catch(() => {}); await wait(100); if (tries > 4) return now; continue }
      if (now.details) { await this.button('Close details').click({ timeout: 3000 }).catch(() => {}); continue }
      return now
    }
    return this.look()
  }
  async home() {
    const now = await this.tidy()
    if (now.open && this.size !== 'desktop') {
      // A press at the same place right after another one doesn't count, and the button that makes a call small was there.
      for (let tries = 0; tries < 3; tries++) {
        await this.button('Back to chats').click({ timeout: 4000 }).catch(() => {})
        if (await until(async () => !(await this.look()).open, 600, 60)) break
      }
    }
    if (now.query) await this.button('Clear search').click({ timeout: 4000 }).catch(() => {})
    return this.look()
  }
  /** Opens a chat by its id, by clicking on its line. */
  async enter(room) {
    const now = await this.tidy()
    if (now.open && now.room === room) return true
    await this.home()
    // Right after a start the page can be there before its chats are.
    const wanted = await until(async () => (await this.rooms())?.find((one) => one.id === room), (await this.rooms())?.length ? 1500 : 10_000)
    if (!wanted || wanted.invited) return false
    const tab = wanted.archived ? 'Archived' : 'All'
    if ((await this.look()).filter !== tab) await this.page.getByRole('tab', { name: tab }).click()
    // The order can change between looking and clicking, so look at what opened.
    for (let tries = 0; tries < 4; tries++) {
      const list = ((await this.rooms()) ?? []).filter((one) => !one.invited && one.archived === wanted.archived)
      const at = list.toSorted((a, b) => Number(b.pinned) - Number(a.pinned)).findIndex((one) => one.id === room)
      if (at < 0) return false
      await this.page.locator('.chat-list .list-scroll > ul').first().locator('.chat-row').nth(at).click().catch(async (error) => {
        const drawn = await this.page.locator('.chat-list').innerText().catch(() => ''), now = await this.look()
        throw new Error(`${error.message.split('\n')[0]} | wanted line ${at} of ${list.length}: ${list.map((one) => one.name).join(', ')} | the list shows: ${drawn.replaceAll('\n', ' / ').slice(0, 500)} | ${now.heading} ${now.filter} ${now.title}`)
      })
      if (await until(async () => { const seen = await this.look(); return seen.open && seen.room === room }, 1500, 60)) return true
      await this.home()
    }
    return false
  }
  /** All of the open chat, from its beginning. */
  async all(limit = 60_000) {
    await until(async () => (await this.look()).spinners.every((one) => one !== 'Loading messages'), 15_000)
    const whole = await until(() => this.page.evaluate(() => {
      const view = document.querySelector('.timeline')
      if (!view) return false
      if (document.querySelector('.beginning')) return true
      view.scrollTop = 0
      view.dispatchEvent(new Event('scroll'))
      return false
    }), limit, 150)
    // What a person would see who keeps scrolling up in vain.
    const how = whole ? null : await this.page.evaluate(async () => {
      const looks = []
      for (let time = 0; time < 8; time++) {
        const view = document.querySelector('.timeline')
        const drawn = view?.querySelectorAll('.message') ?? []
        looks.push({ top: Math.round(view?.scrollTop ?? -1), height: view?.scrollHeight, inside: view?.clientHeight, drawn: drawn.length, first: drawn[0]?.dataset.event?.slice(0, 8), older: view?.querySelector('.older')?.className, toEnd: Boolean(document.querySelector('.to-end')) })
        if (view) { view.scrollTop = 0; view.dispatchEvent(new Event('scroll')) }
        await new Promise((next) => setTimeout(next, 250))
      }
      return looks
    }).catch(() => null)
    // The beginning can be on the screen a moment before the last messages under it.
    let list = await this.messages()
    await until(async () => { const before = list.length; await wait(400); list = await this.messages(); return list.length === before }, 10_000, 0)
    return { whole: Boolean(whole), how, list }
  }
  async toEnd() {
    await this.page.evaluate(() => { const view = document.querySelector('.timeline'); if (view) { view.scrollTop = view.scrollHeight; view.dispatchEvent(new Event('scroll')) } })
    await this.page.locator('.to-end').click({ timeout: 700 }).catch(() => {})
  }
  bubble(event) { return this.page.locator(`.message[data-event="${event}"] .bubble`) }
  async menu(event, entry) {
    const bubble = this.bubble(event)
    await bubble.scrollIntoViewIfNeeded({ timeout: 4000 })
    // The first line of a big picture or a long text can be out of sight, so aim at what is seen.
    await bubble.click({ button: 'right', position: { x: 12, y: 12 } })
    await this.page.getByRole('menuitem', { name: entry, exact: true }).click({ timeout: 4000 })
  }
  /** What it takes to keep the app running. */
  async cost() {
    const memory = (pid) => { try { return Math.round(Number(/VmRSS:\s+(\d+)/.exec(readFileSync(`/proc/${pid}/status`, 'utf8'))[1]) / 1024) } catch { return null } }
    const files = (pid) => { try { return readdirSync(`/proc/${pid}/fd`).length } catch { return null } }
    const page = await this.page.evaluate(() => { window.gc?.(); return { heap: Math.round(performance.memory.usedJSHeapSize / 1e6), nodes: document.querySelectorAll('*').length } }).catch(() => ({}))
    return { engine: memory(this.engine.pid()), files: files(this.engine.pid()), ...page }
  }
}
