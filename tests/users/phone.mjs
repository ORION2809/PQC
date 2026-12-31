// One of the test users has a real phone: the app on an Android emulator or an iPhone simulator.
// Pages there can't be listened to and have no mouse, so this one does less than the others, and
// writes down by itself what it did. What only a phone has comes on top: its back button, another
// app in front, a turned screen, and being closed by the system.
import { execFileSync } from 'node:child_process'
import { device } from '../ui/device.mjs'
import { until, wait } from './dice.mjs'
import { Gadget } from './gadget.mjs'
import { TOKEN } from './book.mjs'
import { EMOJI, words } from './people.mjs'
import { join } from 'node:path'
import { REPO } from './stack.mjs'

const APP = 'io.github.orion2809.nacre'
const adb = (...args) => execFileSync('adb', ['shell', ...args], { maxBuffer: 1 << 26, timeout: 60_000 }).toString()

export class Phone extends Gadget {
  constructor(owner, kind, line, heard) {
    super(owner, { name: `${owner.id}-${kind}`, line, alive: () => true, pid: () => null, fullDisk() {}, clock() {}, up: async () => {}, kill: async () => {}, close: async () => line.close() }, 'phone', heard)
    this.kind = kind
  }
  async open() {
    const it = await device(this.kind === 'linux' ? 'desktop' : this.kind, this.engine.line.url)
    Object.assign(this, { app: it.app, page: it.page, back: it.back, it })
    // Clicks on a phone wait three quarters of a minute, and then something is really wrong.
    this.page.keyboard = { press: async (key) => { if (key === 'Escape') await this.page.evaluate(() => window.nacreBack()) } }
    await this.look_in()
  }
  /** Asks the engine beside the interface, which works from the page. */
  async look_in() { await this.page.evaluate(() => { window.asked = (command, args = {}) => window.__TAURI_INTERNALS__.invoke('engine', { command, args }) }) }
  rooms() { return this.page.evaluate(async () => (await window.asked('rooms.list')).rooms) }
  async look() {
    const now = await super.look()
    // Which chat is open: the line that is marked in the list.
    now.room = now.open ? await this.page.evaluate(async () => {
      const { rooms } = await window.asked('rooms.list')
      const tab = document.querySelector('.chip[aria-selected=true]')?.textContent
      const list = rooms.filter((one) => !one.invited && one.archived === (tab === 'Archived')).sort((a, b) => Number(b.pinned) - Number(a.pinned))
      const at = [...document.querySelectorAll('.chat-list .list-scroll > ul:first-of-type .chat-row')].findIndex((one) => one.getAttribute('aria-current') === 'true')
      return list[at]?.id ?? null
    }) : null
    now.online = now.offline ? 'offline' : 'online'
    return now
  }
  button(name, within = this.page) { return within.getByRole('button', { name, exact: true }) }
  bubble(event) { return this.page.locator(`.message[data-event="${event}"] .bubble`) }
  async menu(event, entry) { await this.bubble(event).click({ button: 'right' }); await wait(300); await this.page.getByRole('menuitem', { name: entry, exact: true }).click() }
  async toEnd() { await this.page.evaluate(() => { const view = document.querySelector('.timeline'); if (view) { view.scrollTop = view.scrollHeight; view.dispatchEvent(new Event('scroll')) } document.querySelector('.to-end')?.click() }) }
  async tidy() {
    for (let tries = 0; tries < 8; tries++) {
      const now = await this.look()
      if (now.recording) { await this.button('Throw away').click(); continue }
      if (now.call && now.call !== 'small') { await this.button('Make the call small').click(); await wait(300); continue }
      if (!now.menu && !now.picker && !now.dialogs.length && !now.details) return now
      await this.page.evaluate(() => window.nacreBack())
      await wait(400)
    }
    return this.look()
  }
  async home() {
    const now = await this.tidy()
    if (now.open) { await this.page.evaluate(() => window.nacreBack()); await wait(500) }
    if ((await this.look()).query) await this.button('Clear search').click()
    return this.look()
  }
  async crash(meanwhile = 800) { await this.app.reopen(() => wait(meanwhile)); await this.look_in() }
  async reload() { await this.crash(300) }
  shot() { return Promise.resolve() }
  async cost() {
    if (this.kind !== 'android') return {}
    const said = adb('dumpsys', 'meminfo', APP)
    return { app: Math.round(Number(/TOTAL PSS:\s+(\d+)/.exec(said)?.[1] ?? 0) / 1024) }
  }
  async close() { await this.app.close().catch(() => {}) }
  /** For the book: what the engine would have been asked. */
  tell(command, args, error = null) { this.heard(this, { command, args, error, ms: 0 }) }
}

/** The same shape as in moves.mjs. */
const chats = async (g) => ((await g.rooms()) ?? []).filter((one) => !one.invited && !one.over)
const some = async (g, c) => { const all = await chats(g); return all.length ? c.dice.pick(all).id : null }
const text = (c, g) => `${words(g.owner.words, c.dice)} #${c.book.token(c.dice)}`.trim()
async function at(g, room) {
  if (!(await g.enter(room))) throw new Error('the chat doesn’t open')
  await until(async () => (await g.look()).draft !== null, 15_000)
}
async function send(g, room, words, then = null) {
  await g.field.fill(words)
  await wait(150)
  await g.button('Send').click()
  const done = await until(async () => (await g.look()).draft === '', 8000)
  // The engine takes it a moment later, or the words come back into the box.
  const first = words.split('\n')[0].trim()
  // Closed at that moment: afterwards it's in the chat, or still in the box.
  await then?.()
  const taken = await until(async () => (await g.messages()).some((one) => one.own && one.text.includes(first)) || ((await g.look()).draft ? 'back' : false), 8000, 200)
  const { toasts } = await g.look()
  g.tell('timeline.send', { room, text: words }, done && taken !== 'back' && !toasts.some((one) => /Not sent/.test(one.text)) ? null : { code: 'gone', message: toasts.map((one) => one.text).join(' ') || 'unsure' })
}
/** Whether the chat shows that a change went through. If not, the app has to say so: then it's no surprise to anyone. */
async function shows(g, command, args, test) {
  const said = () => g.look().then(({ toasts }) => toasts.map((one) => one.text).join(' '))
  let words = ''
  const went = await until(async () => (words ||= await said(), test(await g.messages()) || (words && 'said')), 30_000, 300)
  g.tell(command, args, went === true ? null : { code: 'gone', message: words || 'unsure' })
  if (!went) return { finding: 'silent', words: 'A change to a message neither shows after half a minute, nor does the app say that it failed', seen: { command, ...args } }
}
async function one(g, c, test) {
  const room = await some(g, c)
  if (!room || !(await g.enter(room))) return null
  await wait(400)
  const list = await g.messages()
  c.book.seen(room, list)
  const fitting = list.slice(-12).filter((message) => message.event && !message.quiet && test(message))
  return fitting.length ? { room, ...c.dice.pick(fitting) } : null
}
const inFront = async () => { adb('am', 'start', '-n', `${APP}/.MainActivity`); await wait(1500) }

export const PHONE_MOVES = {
  say: { often: 14, plan: async (g, c) => { const room = await some(g, c); return room && { room, text: text(c, g) } }, async go(g, { room, text }) { await at(g, room); await send(g, room, text) } },
  accept: { often: 30, plan: async (g) => ((await g.look()).invites ? {} : null), async go(g) { await g.home(); await g.page.getByTestId('invite').first().getByRole('button', { name: 'Accept' }).click(); await until(async () => (await g.look()).open, 15_000) } },
  reply: { often: 4, plan: async (g, c) => { const to = await one(g, c, () => true); return to && { room: to.room, event: to.event, text: text(c, g) } }, async go(g, { room, event, text }) { await at(g, room); await g.menu(event, 'Reply'); await send(g, room, text) } },
  edit: {
    often: 3, plan: async (g, c) => { const to = await one(g, c, (message) => message.own && !message.file && TOKEN.test(message.text)); return to && { room: to.room, event: to.event, text: `${words(g.owner.words, c.dice)} (changed ${c.dice.between(1, 99)}) #${TOKEN.exec(to.text)[1]}`.trim() } },
    async go(g, { room, event, text }) { await at(g, room); await g.menu(event, 'Edit'); await g.field.fill(text); await wait(150); await g.button('Save').click(); await g.sendItToo(); await until(async () => !(await g.look()).editing, 8000); return shows(g, 'timeline.edit', { room, event, text }, (all) => all.some((one) => one.event === event && one.text.includes(text.split('\n')[0].trim()))) },
  },
  react: { often: 4, plan: async (g, c) => { const to = await one(g, c, () => true); return to && { room: to.room, event: to.event, key: c.dice.pick(EMOJI) } }, async go(g, { room, event, key }) { await at(g, room); await g.menu(event, `React with ${key}`) } },
  delete: { often: 1.5, plan: async (g, c) => { const to = await one(g, c, (message) => message.own); return to && { room: to.room, event: to.event } }, async go(g, { room, event }) { await at(g, room); await g.menu(event, 'Delete for everyone'); await g.button('Delete').click(); await until(async () => !(await g.look()).dialogs.length, 15_000); return shows(g, 'timeline.delete', { room, event }, (all) => !all.some((one) => one.event === event && one.text.trim() && !one.quiet)) } },
  photo: {
    often: 2, plan: async (g, c) => { const room = await some(g, c); return room && { room, caption: text(c, g).replace(/\n/g, ' ') } },
    async go(g, { room, caption }) {
      await at(g, room)
      await g.page.getByTestId('files').setInputFiles(join(REPO, 'tests/ui/media/pier.jpg'))
      await g.page.getByLabel('Caption').fill(caption)
      await g.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click()
      const done = await until(async () => !(await g.look()).dialogs.length, 40_000)
      // A call or a notification can take the window away before anything went. The files wait with their chat then.
      const taken = done && await until(async () => (await g.messages()).some((one) => one.own && one.text.includes(caption.slice(-8))), 8000, 200)
      g.tell('timeline.send_file', { room, caption, name: 'pier.jpg' }, taken ? null : { code: 'gone', message: 'unsure' })
    },
  },
  voice: { often: 1, plan: async (g, c) => { const room = await some(g, c); return room && { room, ms: c.dice.pick([900, 2500]) } }, async go(g, { room, ms }) { await at(g, room); await g.field.fill(''); await g.button('Record a voice message').click(); await wait(ms); await g.button('Send voice message').click() } },
  draft: {
    often: 1, async plan(g, c) { const all = await chats(g); return all.length > 1 ? { room: all[0].id, other: all[1].id, text: `half a thou ${c.dice.between(100, 999)}` } : null },
    async go(g, { room, other, text }) {
      await at(g, room); await g.field.fill(text); await wait(900); await g.enter(other); await wait(500); await at(g, room); await wait(900)
      const { draft } = await g.look()
      await g.field.fill('')
      if (draft !== text) return { finding: 'draft-lost', words: 'A half-written message is gone after a look into another chat', seen: { draft, text } }
    },
  },
  answer: { often: 40, plan: async (g) => ((await g.look()).incoming ? {} : null), async go(g) { await g.button('Answer').click(); await until(async () => (await g.look()).call, 15_000) } },
  call: { often: 1.5, async plan(g, c) { if ((await g.look()).call) return null; const room = c.dice.pick((await chats(g)).filter((other) => other.people > 1)); return room && { room: room.id, video: c.dice.chance(0.4) } }, async go(g, { room, video }) { await at(g, room); await g.button(video ? 'Video call' : 'Voice call').click(); await until(async () => (await g.look()).call, 15_000) } },
  hangup: { often: 3, plan: async (g) => ((await g.look()).call ? {} : null), async go(g) { await g.button('Leave the call').first().click(); if (!(await until(async () => !(await g.look()).call, 15_000))) throw new Error('the call stays after leaving it') } },
  back: { often: 2, plan: async () => ({}), async go(g) { if ((await g.look()).open || (await g.look()).dialogs.length) await g.back(); await wait(600) } },
  look: { often: 1, plan: async (g, c) => { const room = await some(g, c); return room && { room } }, async go(g, { room }) { await at(g, room); await g.page.evaluate(() => { const view = document.querySelector('.timeline'); view.scrollTop = 0; view.dispatchEvent(new Event('scroll')) }); await wait(1200); await g.toEnd() } },
  closed: {
    often: 0.7, plan: async (g, c) => ({ away: c.dice.pick([500, 5000, 15_000]) }),
    async go(g, { away }) { await g.crash(away); if (!(await until(async () => (await g.look()).heading === 'home', 60_000))) throw new Error(`after being closed the app shows “${(await g.look()).heading}”`) },
  },
  /** Sends, and the system closes the app at that moment. */
  sendandclose: { often: 0.7, plan: async (g, c) => { const room = await some(g, c); return room && { room, text: text(c, g) } }, async go(g, { room, text }) { await at(g, room); await send(g, room, text, async () => { await g.crash(500); await until(async () => (await g.look()).heading === 'home', 60_000); await at(g, room); await wait(1500) }) } },
  otherapp: {
    often: 1, only: 'android', plan: async (g, c) => ({ ms: c.dice.pick([2000, 10_000, 30_000]) }),
    async go(g, { ms }) { adb('input', 'keyevent', 'HOME'); await wait(ms); await inFront(); if (!(await until(async () => ['home'].includes((await g.look()).heading), 20_000))) throw new Error(`back from another app it shows “${(await g.look()).heading}”`) },
  },
  turn: {
    often: 0.6, only: 'android', plan: async (g, c) => ({ to: c.dice.pick(['1', '0']) }),
    async go(g, { to }) {
      const before = (await g.look()).draft
      adb('settings', 'put', 'system', 'accelerometer_rotation', '0'); adb('settings', 'put', 'system', 'user_rotation', to)
      await wait(2500)
      const now = await g.look()
      adb('settings', 'put', 'system', 'user_rotation', '0'); await wait(1500)
      if (now.wide) return { finding: 'too-wide-turned', words: 'The page is wider than the screen when the phone lies on its side', seen: now.size }
      if (before !== now.draft) return { finding: 'draft-lost-turned', words: 'Turning the phone loses what was being written', seen: { before, now: now.draft } }
    },
  },
  sweep: {
    often: 0.3, only: 'android', plan: async (g, c) => ({ ms: c.dice.int(300, 8000) }),
    async go(g, { ms }) { await g.app.reopen(() => wait(ms), g.app.sweep); await g.look_in(); if ((await g.look()).heading !== 'home') throw new Error('swept away, the app doesn’t open again') },
  },
  darker: { often: 0.4, only: 'android', plan: async (g, c) => ({ on: c.dice.chance(0.5) }), async go(g, { on }) { adb('cmd', 'uimode', 'night', on ? 'yes' : 'no'); await wait(1500); if ((await g.look()).heading !== 'home') throw new Error('changing to dark or light breaks the app') } },
  bigletters: { often: 0.3, only: 'android', plan: async (g, c) => ({ scale: c.dice.pick(['1.0', '1.3', '2.0']) }), async go(g, { scale }) { adb('settings', 'put', 'system', 'font_scale', scale); await wait(2500); const now = await g.look(); adb('settings', 'put', 'system', 'font_scale', '1.0'); await wait(1500); if (now.wide) return { finding: 'too-wide-letters', words: `The page is wider than the screen with the phone’s letters at ${scale}`, seen: now.size } } },
}
