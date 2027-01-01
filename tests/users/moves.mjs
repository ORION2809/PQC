// What test users can do. `plan` picks the details by chance and says null when it can't be done now.
// `go` does exactly that, so a written-down round can be played again without any chance in it.
import { copyFileSync, existsSync, mkdirSync, writeFileSync } from 'node:fs'
import { randomBytes } from 'node:crypto'
import { join } from 'node:path'
import { until, wait } from './dice.mjs'
import { EMOJI, GROUPS, words } from './people.mjs'
import { TOKEN } from './book.mjs'
import { REPO } from './stack.mjs'

const chats = async (g) => ((await g.rooms()) ?? []).filter((one) => !one.invited && !one.over)
const some = async (g, c) => { const all = await chats(g); return all.length ? c.dice.pick(all).id : null }
/** The chat that is open, mostly. Now and then another one. */
const here = async (g, c) => { const now = await g.look(); return now.open && !now.blocked && c.dice.chance(0.75) ? now.room : some(g, c) }
const message = (c, g) => `${words(g.owner.words, c.dice)} #${c.book.token(c.dice)}`.trim()
const others = (c, g) => Object.values(c.people).filter((one) => one !== g.owner && one.ready)

/** What a round wants to hear about. */
export const hooks = { strange: () => {}, came: null }
/** Opens the chat and waits until it can be written to. */
async function at(g, room) {
  if (!(await g.enter(room))) throw new Skip('the chat isn’t in the list any more')
  if (!(await until(async () => { const now = await g.look(); return now.draft !== null || now.changed || now.blocked }, 12_000, 80))) throw new Error('the chat has no place to write')
  // A slow phone hears a moment later that someone's identity changed, and takes the box away.
  if (await g.page.evaluate(() => Boolean(window.NacreScreen))) {
    const waits = await g.page.evaluate((room) => window.ear.run('trust.changed', { room }).then(({ people }) => people.length, () => 0), room).catch(() => 0)
    if (waits) await until(async () => (await g.look()).changed, 20_000, 200)
    else await wait(1500)
  }
  const now = await g.look()
  if (now.blocked) throw new Skip(`nothing can be written there: ${(await g.page.locator('.blocked').allTextContents()).join(' ').slice(0, 150)}`)
  const strangers = g.page.getByTestId('strangers')
  if (await strangers.count()) {
    // Everybody here is let in by somebody. So the app doesn't know something that it should.
    hooks.strange(g, room, await strangers.innerText().catch(() => ''))
    await strangers.getByRole('button', { name: /^I asked/ }).click(); await strangers.waitFor({ state: 'detached', timeout: 8000 })
  }
  else if (now.changed) {
    if (g.owner.cautious) throw new Skip('waits for a changed identity')
    // It changed twice, and the first change was never answered.
    const again = g.page.getByRole('button', { name: 'I’ll ask again' })
    if (await again.count()) { await again.click(); await again.waitFor({ state: 'detached', timeout: 8000 }) }
    await g.page.getByRole('button', { name: 'I asked them' }).click()
    if (!(await until(async () => (await g.look()).draft !== null, 8000))) throw new Error('accepting a changed identity leaves the chat blocked')
  }
}
/** A group that wasn't finished is there again, until somebody presses “Close”. */
async function newChat(g) {
  await g.button('New chat').first().click()
  if (!(await until(() => g.page.getByRole('dialog', { name: 'New group' }).count(), 300, 50))) return
  await g.button('Close').last().click()
  await g.button('New chat').first().click()
}
export class Skip extends Error {}
async function write(g, text) {
  await g.field.fill(text)
  await g.button('Send').click()
}
async function own(g, c, test) {
  const room = await here(g, c)
  if (!room || !(await g.enter(room))) return null
  await wait(150)
  const list = await g.messages()
  c.book.seen(room, list)
  const fitting = list.slice(-25).filter((one) => one.event && !one.quiet && test(one))
  return fitting.length ? { room, ...c.dice.pick(fitting) } : null
}
const settings = async (g, page) => {
  await g.home()
  await g.button('Settings').last().click()
  if (!page) return
  await g.page.locator('.settings .row', { hasText: page }).first().click()
  // What stands at the same place on that page doesn't hear a second press right after the first.
  await wait(400)
}
const shut = async (g) => { for (let tries = 0; tries < 4 && (await g.look()).dialogs.length; tries++) { await g.page.keyboard.press('Escape'); await wait(120) } }
async function details(g, room) {
  await at(g, room)
  if (!(await g.look()).details) await g.button('Chat details').click()
  await g.page.locator('.details-head').waitFor()
}
const menuOf = async (g, room, entry) => {
  await g.home()
  const all = (await g.rooms()) ?? []
  const wanted = all.find((one) => one.id === room)
  if (!wanted) throw new Skip('the chat is gone')
  await g.page.getByRole('tab', { name: wanted.archived ? 'Archived' : 'All' }).click()
  const list = all.filter((one) => !one.invited && one.archived === wanted.archived).toSorted((a, b) => Number(b.pinned) - Number(a.pinned))
  await g.page.locator('.chat-list .list-scroll > ul').first().locator('.chat-row').nth(list.findIndex((one) => one.id === room)).click({ button: 'right' })
  await g.page.getByRole('menuitem', { name: entry, exact: true }).click()
}

const FILES = join(REPO, 'tests/ui/media')
export function file(c, kind, token) {
  mkdirSync(join(c.world.dir, 'files'), { recursive: true })
  const names = { photo: `Harbour #${token}.jpg`, video: `clip #${token}.webm`, text: `list #${token}.txt`, big: `backup #${token}.zip`, huge: `film #${token}.bin`, empty: `empty #${token}.txt`, odd: `résumé (final) “v2” రిపోర్ట్ #${token}.pdf`, broken: `broken #${token}.jpg`, nameless: `#${token}`, svg: `logo #${token}.svg` }
  const path = join(c.world.dir, 'files', names[kind])
  if (existsSync(path)) return path
  if (kind === 'photo') copyFileSync(join(FILES, 'pier.jpg'), path)
  else if (kind === 'video') copyFileSync(join(FILES, 'clip.webm'), path)
  else if (kind === 'svg') writeFileSync(path, '<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40"><rect width="40" height="40"/></svg>')
  else writeFileSync(path, { text: 'rope\npaint\n', big: randomBytes(18_000_000), huge: Buffer.alloc(70_000_000, 7), empty: '', odd: randomBytes(4000), broken: 'not a picture', nameless: 'x' }[kind])
  return path
}

export const MOVES = {
  // ------------------------------------------------------------- writing
  say: { often: 14, plan: async (g, c) => { const room = await here(g, c); return room && { room, text: message(c, g) } }, async go(g, { room, text }) { await at(g, room); await write(g, text) } },
  burst: {
    often: 1.5, plan: async (g, c) => { const room = await here(g, c); return room && { room, texts: Array.from({ length: c.dice.between(3, 8) }, () => message(c, g)) } },
    async go(g, { room, texts }) { await at(g, room); await g.field.focus(); for (const text of texts) { await g.field.fill(text.replace(/\n/g, ' ')); await g.page.keyboard.press('Enter') } },
  },
  entertwice: {
    often: 0.7, plan: async (g, c) => { const room = await here(g, c); return room && { room, text: message(c, g).replace(/\n/g, ' ') } },
    async go(g, { room, text }) { await at(g, room); await g.field.fill(text); await Promise.all([g.page.keyboard.press('Enter'), g.page.keyboard.press('Enter')]) },
  },
  emoji: {
    often: 1, plan: async (g, c) => { const room = await here(g, c); return room && { room, text: `${message(c, g)}`, at: c.dice.between(0, 40) } },
    async go(g, { room, text, at: nth }) {
      await at(g, room)
      await g.field.fill(text)
      await g.button('Emoji').click()
      await g.page.locator('.emoji-grid button').nth(nth).click()
      await g.page.keyboard.press('Escape')
      await g.button('Send').click()
    },
  },
  reply: { often: 4, plan: async (g, c) => { const to = await own(g, c, () => true); return to && { room: to.room, event: to.event, text: message(c, g) } }, async go(g, { room, event, text }) { await at(g, room); await g.menu(event, 'Reply'); await write(g, text) } },
  edit: {
    often: 3, plan: async (g, c) => { const one = await own(g, c, (one) => one.own && !one.file && TOKEN.test(one.text)); return one && { room: one.room, event: one.event, text: `${words(g.owner.words, c.dice)} (changed ${c.dice.between(1, 99)}) #${TOKEN.exec(one.text)[1]}`.trim() } },
    async go(g, { room, event, text }, c) {
      await at(g, room)
      await g.menu(event, 'Edit')
      await g.field.fill(text)
      c.book.mayChange(room, event, text)
      await g.button('Save').click()
      await g.sendItToo()
    },
  },
  /** Starts to change one message, then picks another, then stops. The half-written new message must still be there. */
  editswitch: {
    often: 0.7,
    async plan(g, c) {
      const one = await own(g, c, (one) => one.own && !one.file && TOKEN.test(one.text))
      if (!one) return null
      const second = c.dice.pick((await g.messages()).slice(-25).filter((other) => other.event && !other.quiet && other.event !== one.event && !other.file && (other.own || c.dice.chance(0.5))))
      return second && { room: one.room, first: one.event, second: second.event, entry: second.own && c.dice.chance(0.6) ? 'Edit' : 'Reply', draft: `half a thought ${c.dice.between(100, 999)}` }
    },
    async go(g, { room, first, second, entry, draft }) {
      await at(g, room)
      // One that broke off on the way left its message in the middle of a change. What's written then is the change.
      await g.page.locator('.editing').getByRole('button', { name: 'Stop' }).click({ timeout: 300 }).catch(() => {})
      await g.field.fill(draft)
      await g.menu(first, 'Edit')
      await wait(100)
      await g.menu(second, entry)
      if (entry === 'Reply') await until(async () => (await g.look()).draft === draft, 2000, 50)
      else await wait(100)
      const during = (await g.look()).draft
      const stop = g.page.locator('.editing').getByRole('button', { name: 'Stop' })
      if (await stop.click({ timeout: 3000 }).then(() => false, () => true)) {
        const { call } = await g.look()
        if (call !== 'small') throw new Error('“Stop” can’t be pressed while a message is being changed')
        await g.field.press('Escape')
        await g.field.fill('')
        return { finding: 'call-covers-stop', words: 'The small window of a call lies over the “Stop” button while someone changes or answers a message', seen: await g.look() }
      }
      await until(async () => (await g.look()).draft === draft, 2000, 50)
      const { draft: left } = await g.look()
      await g.field.fill('')
      if (entry === 'Reply' && during !== draft && !during?.endsWith(`\n${draft}`)) return { finding: 'reply-after-edit', words: 'Picking “Reply” while changing a message leaves the old message’s text in the box, ready to be sent as the answer', seen: { during, draft } }
      // Something that a full disk gave back stands before it.
      if (!(left === draft || left?.endsWith(`\n${draft}`))) return { finding: 'draft-lost-in-edit', words: 'A half-written message is lost when one message is being changed and another one is picked', seen: { left, draft } }
    },
  },
  delete: { often: 2, plan: async (g, c) => { const one = await own(g, c, (one) => one.own); return one && { room: one.room, event: one.event } }, async go(g, { room, event }) { await at(g, room); await g.menu(event, 'Delete for everyone')
    // Its time can be over while the question stands there, and then there's nothing left to delete.
    await g.button('Delete').click().catch(async (error) => { if ((await g.messages()).some((one) => one.event === event)) throw error; throw new Skip('it disappeared by itself') })
    await until(async () => !(await g.look()).dialogs.length, 12_000)
  } },
  react: { often: 4, plan: async (g, c) => { const one = await own(g, c, () => true); return one && { room: one.room, event: one.event, key: c.dice.pick(EMOJI) } }, async go(g, { room, event, key }) { await at(g, room); await g.menu(event, `React with ${key}`) } },
  forward: {
    often: 1.2,
    async plan(g, c) { const one = await own(g, c, (one) => TOKEN.test(one.text) || one.file); const to = await some(g, c); return one && to && { room: one.room, event: one.event, to: (await chats(g)).find((room) => room.id === to)?.name } },
    async go(g, { room, event, to }) {
      await at(g, room)
      await g.menu(event, 'Forward')
      await g.page.getByRole('dialog').locator('.person', { hasText: to }).first().click()
      if (!(await until(async () => !(await g.look()).dialogs.length, 20_000))) await g.page.keyboard.press('Escape')
    },
  },
  copy: { often: 0.5, plan: async (g, c) => { const one = await own(g, c, (one) => one.text); return one && { room: one.room, event: one.event } }, async go(g, { room, event }) { await at(g, room); await g.menu(event, 'Copy text') } },
  mention: {
    often: 1, plan: async (g, c) => { const room = c.dice.pick((await chats(g)).filter((one) => !one.direct && one.people > 1)); return room && { room: room.id, text: message(c, g).replace(/\n/g, ' ') } },
    async go(g, { room, text }) {
      await at(g, room)
      await g.field.fill('')
      await g.field.pressSequentially('@', { delay: 20 })
      if (await until(async () => (await g.page.locator('.suggestions li').count()) > 0, 2500)) await g.page.keyboard.press('Enter')
      await g.field.pressSequentially(`${text}`, { delay: 5 })
      await g.page.keyboard.press('Enter')
    },
  },
  /** Leaves a half-written message, looks elsewhere, and comes back. */
  draft: {
    often: 1, async plan(g, c) { const all = await chats(g); return all.length > 1 ? { room: c.dice.pick(all).id, other: c.dice.pick(all).id, text: `half a thou ${c.dice.between(100, 999)}`, pause: c.dice.between(0, 1200) } : null },
    async go(g, { room, other, text, pause }) {
      if (room === other) return
      await at(g, room)
      await g.field.fill(text)
      // Words that change a message aren't a draft.
      const { editing } = await g.look()
      const mark = (set) => g.page.evaluate((set) => { const box = document.querySelector('.composer textarea'); if (!box) return 'no box'; if (set) box.marked = true; return Boolean(box.marked) }, set).catch(String)
      await mark(true); await wait(pause); const same = await mark(false)
      await g.enter(other)
      await wait(300)
      await at(g, room)
      const kept = await until(async () => (await g.look()).draft === text, 1500)
      const { draft } = await g.look()
      // Whether the engine still has it says on which side it went.
      const late = !kept && (await until(async () => (await g.look()).draft === text, 3000))
      const saved = kept ? undefined : await g.page.evaluate((room) => window.ear.run('timeline.open', { room }).then(({ draft }) => draft, String), room).catch(String)
      await g.field.fill('')
      if (!kept) return { finding: 'draft-lost', words: 'A half-written message is gone after a look into another chat', seen: { draft, text, pause, saved, editing, same, late: Boolean(late) } }
    },
  },
  attach: {
    often: 2,
    async plan(g, c) {
      const room = await here(g, c)
      const kinds = [['photo', 6], ['video', 2], ['text', 3], ['odd', 2], ['big', 0.7], ['huge', 0.25], ['empty', 0.7], ['broken', 0.7], ['nameless', 0.5], ['svg', 0.5]]
      return room && { room, files: Array.from({ length: c.dice.weigh([[1, 6], [2, 2], [4, 1]]) }, () => [c.dice.weigh(kinds), c.book.token(c.dice)]), caption: c.dice.chance(0.5) ? message(c, g).replace(/\n/g, ' ') : '', twice: c.dice.chance(0.2), doubt: c.dice.chance(0.75) }
    },
    async go(g, { room, files, caption, twice, doubt = true }, c) {
      await at(g, room)
      await g.page.getByTestId('files').setInputFiles(files.map(([kind, token]) => file(c, kind, token)))
      const dialog = g.page.getByRole('dialog')
      if (caption) await dialog.getByLabel('Caption').fill(caption)
      if (twice) { await dialog.getByLabel('Caption').focus(); await g.page.keyboard.press('Enter'); await g.page.keyboard.press('Enter') } else await dialog.getByRole('button', { name: 'Send', exact: true }).click()
      // A picture that can't be cleaned goes only after a second word.
      const anyway = g.page.getByRole('button', { name: 'Send anyway' })
      if (await until(async () => !(await g.look()).dialogs.length || (await anyway.count()) > 0, 40_000) && (await anyway.count())) {
        if (!doubt) return void (await g.tidy())
        await anyway.click()
      }
      if (!(await until(async () => !(await g.look()).dialogs.length, 40_000))) { const { toasts } = await g.look(); await g.tidy(); return { note: `the files weren’t sent: ${toasts.map((one) => one.text)}` } }
    },
  },
  voice: { often: 0.8, plan: async (g, c) => { const room = await here(g, c); return room && { room, ms: c.dice.pick([200, 900, 2500]), away: c.dice.chance(0.2) } }, async go(g, { room, ms, away }) { await at(g, room); await g.field.fill(''); await g.button('Record a voice message').click(); await wait(ms); await g.button(away ? 'Throw away' : 'Send voice message').click() } },
  look: {
    often: 1.5, plan: async (g, c) => { const room = await here(g, c); return room && { room } },
    async go(g, { room }) {
      await at(g, room)
      const pictures = g.page.locator('.picture-button')
      if (await pictures.count()) { await pictures.last().click(); await wait(700); await g.page.locator('.viewer').getByRole('button', { name: 'Close' }).click() }
      const sounds = g.page.locator('.sound-play')
      if (await sounds.count()) { await sounds.last().click(); await wait(400) }
      await g.page.locator('.timeline').hover()
      await g.page.mouse.wheel(0, -4000)
      await wait(400)
      await g.toEnd()
    },
  },
  // ---------------------------------------------------------- chats, people
  accept: { often: 40, plan: async (g) => ((await g.look()).invites ? {} : null), async go(g) { await invitation(g, 'Accept'); await until(async () => (await g.look()).open, 8000) } },
  decline: { often: 1, plan: async (g) => ((await g.look()).invites ? {} : null), async go(g) { await invitation(g, 'Decline') } },
  newchat: {
    often: 1, async plan(g, c) { const with_ = c.dice.pick(others(c, g)); return with_ && { who: with_.user } },
    async go(g, { who }) {
      await g.home()
      await newChat(g)
      await g.page.getByLabel('Find people').fill(who)
      await g.page.locator('.dialog .person', { hasText: who }).click()
      if (!(await until(async () => !(await g.look()).dialogs.length, 15_000))) { const { problems } = await g.look(); await shut(g); return { note: `no chat: ${problems}` } }
    },
  },
  /** From a group to one of its people alone. */
  writealone: {
    often: 0.5, async plan(g, c) { const room = c.dice.pick((await chats(g)).filter((one) => !one.direct)); return room && { room: room.id, nth: c.dice.between(0, 7) } },
    async go(g, { room, nth }) {
      await details(g, room)
      const all = g.page.locator('.details .person'), count = await all.count()
      if (!count) throw new Skip('nobody there')
      const who = await all.nth(nth % count).locator('small').first().textContent()
      if (who === g.owner.user) throw new Skip('that’s me')
      await all.nth(nth % count).click(); await wait(400)
      await g.page.getByRole('menuitem', { name: 'Send a message', exact: true }).click()
      const contact = async () => { const { room: now } = await g.look(); return (await g.rooms())?.find((one) => one.id === now)?.contact }
      if (!(await until(async () => (await contact()) === who, 20_000))) return { note: `no chat with ${who}: ${(await g.look()).problems}` }
    },
  },
  newgroup: {
    often: 0.5, async plan(g, c) { const all = others(c, g); const many = c.dice.between(1, Math.min(6, all.length)); return all.length ? { name: `${c.dice.pick(GROUPS)} ${c.dice.between(10, 99)}`, who: all.toSorted(() => c.dice.next() - 0.5).slice(0, many).map((one) => one.user) } : null },
    async go(g, { name, who }) {
      await g.home()
      await newChat(g)
      await g.page.locator('.row', { hasText: 'New group' }).click()
      for (const one of who) { await g.page.getByLabel('Find people').fill(one); await g.page.locator('.people .person', { hasText: one }).first().click() }
      await g.page.getByRole('button', { name: 'Next' }).click()
      await g.page.getByLabel('Group name').fill(name)
      await g.button('Create group').click()
      if (!(await until(async () => !(await g.look()).dialogs.length, 20_000))) { const { problems } = await g.look(); await shut(g); return { note: `no group: ${problems}` } }
    },
  },
  addperson: {
    often: 0.6, async plan(g, c) { const room = c.dice.pick((await chats(g)).filter((one) => !one.direct)); const who = c.dice.pick(others(c, g)); return room && who && { room: room.id, who: who.user } },
    async go(g, { room, who }) {
      await details(g, room)
      const row = g.page.locator('.details .row', { hasText: 'Add people' })
      if (!(await row.count())) throw new Skip('may not invite')
      await row.click()
      await g.page.getByLabel('Find people').fill(who)
      const person = g.page.locator('.dialog .person', { hasText: who })
      if (!(await until(async () => (await person.count()) > 0, 3000))) { await shut(g); throw new Skip('is in the group already') }
      await person.click()
      await until(async () => (await person.filter({ hasText: 'Invited' }).count()) > 0, 12_000)
      await shut(g)
    },
  },
  remove: {
    often: 0.3, async plan(g, c) { const room = c.dice.pick((await chats(g)).filter((one) => !one.direct && one.people > 2)); return room && { room: room.id, nth: c.dice.between(0, 5) } },
    async go(g, { room, nth }) {
      const me = await person(g, room, nth, /^(Remove from group|Take back the invitation)$/)
      if (me) return me
      await g.page.getByRole('dialog').getByRole('button', { name: /^(Remove|Take it back)$/ }).click()
    },
  },
  role: {
    often: 0.3, async plan(g, c) { const room = c.dice.pick((await chats(g)).filter((one) => !one.direct && one.people > 1)); return room && { room: room.id, nth: c.dice.between(0, 5), to: c.dice.pick(['Make admin', 'No longer admin']) } },
    async go(g, { room, nth, to }) {
      await person(g, room, nth, to)
      const question = g.page.getByRole('dialog').getByRole('button', { name: 'Make admin' })
      if (to === 'Make admin' && await until(() => question.count(), 2000)) await question.click()
    },
  },
  rename: {
    often: 0.3, async plan(g, c) { const room = c.dice.pick((await chats(g)).filter((one) => !one.direct)); return room && { room: room.id, name: `${c.dice.pick(GROUPS)} ${c.dice.between(10, 99)}` } },
    async go(g, { room, name }) {
      await details(g, room)
      if (!(await g.button('Rename').count())) throw new Skip('may not rename')
      await g.button('Rename').click()
      await g.page.getByLabel('Group name').fill(name)
      await g.button('Save').click()
      await until(async () => !(await g.look()).dialogs.length, 12_000)
    },
  },
  grouppicture: {
    often: 0.2, async plan(g, c) { const room = c.dice.pick((await chats(g)).filter((one) => !one.direct)); return room && { room: room.id } },
    async go(g, { room }) { await details(g, room); const input = g.page.locator('.details input[type=file]'); if (!(await g.button('Change the picture').count())) throw new Skip('may not'); await input.setInputFiles(join(FILES, 'pier.jpg')); await wait(600) },
  },
  timer: {
    often: 0.4, async plan(g, c) { const room = await some(g, c); return room && { room, to: c.dice.pick(['30 seconds', '30 seconds', '5 minutes', 'Off', 'Off']) } },
    async go(g, { room, to }) {
      await details(g, room)
      const row = g.page.locator('.details button.row', { hasText: 'Disappearing messages' })
      if (!(await row.count())) throw new Skip('may not set the time')
      await row.click()
      await g.page.getByRole('radio', { name: to }).click()
      await until(async () => !(await g.look()).dialogs.length, 12_000)
    },
  },
  /** On a slow line: begins something, doesn't wait for it, and writes in another chat. Nothing may take them away from there. */
  impatient: {
    often: 0.7,
    async plan(g, c) {
      const all = await chats(g), room = c.dice.pick(all), other = c.dice.pick(all.filter((one) => one.id !== room?.id)), who = c.dice.pick(others(c, g))
      const now = await g.look()
      if (!other || now.call) return null
      const what = c.dice.pick(['newchat', 'newchat', 'picture', 'rename', 'timer', 'call', ...(now.invites ? ['accept', 'accept', 'accept'] : []), ...(c.dice.chance(0.3) ? ['leave'] : [])])
      return { what, other: other.id, room: room.id, who: who?.user, text: `half a thought ${c.dice.between(100, 999)}` }
    },
    async go(g, { what, room, other, who, text }) {
      const { page } = g, dialog = page.getByRole('dialog')
      if (what === 'newchat') {
        if (!who) throw new Skip('nobody else')
        await g.home(); await newChat(g); await page.getByLabel('Find people').fill(who)
        await page.locator('.dialog .person', { hasText: who }).waitFor({ timeout: 8000 })
      } else if (what === 'accept') await g.home()
      else await details(g, room)
      if (what === 'rename' && !(await g.button('Rename').count())) throw new Skip('may not rename')
      if (what === 'timer' && !(await page.locator('.details button.row', { hasText: 'Disappearing messages' }).count())) throw new Skip('may not set the time')
      const was = g.engine.line.mode
      if (was === 'good') g.engine.line.set('slow')
      try {
        if (what === 'newchat') await page.locator('.dialog .person', { hasText: who }).click()
        if (what === 'accept') await page.getByTestId('invite').first().getByRole('button', { name: 'Accept' }).click({ timeout: 3000 })
        if (what === 'rename') { await g.button('Rename').click(); await page.getByLabel('Group name').fill(`Later ${text.slice(-3)}`); await g.button('Save').click() }
        if (what === 'timer') { await page.locator('.details button.row', { hasText: 'Disappearing messages' }).click(); await page.getByRole('radio', { name: 'Off' }).click() }
        if (what === 'picture') { await g.button('Close details').click(); if (!(await page.getByTestId('files').count())) throw new Skip('nothing can be written there'); await page.getByTestId('files').setInputFiles(join(FILES, 'pier.jpg')); await dialog.getByRole('button', { name: /^Send/ }).last().click() }
        if (what === 'call') { await g.button('Close details').click(); await g.button('Voice call').first().click(); await wait(300); await page.getByRole('button', { name: 'Leave the call' }).first().click() }
        if (what === 'leave') { await page.locator('.details .row', { hasText: /Leave group|Delete chat/ }).click(); await dialog.getByRole('button', { name: /^(Leave|Delete)$/ }).click() }
        await wait(60)
        if (!(await g.enter(other))) throw new Skip('the other chat is gone')
        if ((await g.look()).draft === null) throw new Skip('nothing can be written there')
        await g.field.fill(''); await g.field.click()
        for (const letter of text) { await page.keyboard.type(letter); await wait(350); if ((await g.look()).incoming) throw new Skip('someone calls') }
        const now = await g.look()
        // The other one left, or a security identity changed: the app says so in the place of the box.
        if (now.room === other && now.draft === null && (await page.locator('.conversation .blocked, .conversation .left, .conversation .changed').count())) throw new Skip('nothing can be written there any more')
        if (now.room !== other || now.draft !== text) return { finding: 'taken-away', words: 'Someone who writes while something else is on its way is taken away from there, or loses letters', seen: { what, other, room: now.room, draft: now.draft, text, dialogs: now.dialogs, call: now.call } }
        await g.field.fill('')
      } finally { if (was === 'good' && g.engine.line.mode === 'slow') g.engine.line.set('good') }
    },
  },
  leave: { often: 0.25, async plan(g, c) { const room = await some(g, c); return room && { room } }, async go(g, { room }) { await details(g, room); await g.page.locator('.details .row', { hasText: /Leave group|Delete chat/ }).click(); await g.page.getByRole('dialog').getByRole('button', { name: /^(Leave|Delete)$/ }).click(); await until(async () => !(await g.look()).dialogs.length, 12_000) } },
  block: {
    often: 0.12, async plan(g, c) { const room = c.dice.pick((await chats(g)).filter((one) => one.direct)); return room && { room: room.id, contact: room.contact, back: c.dice.chance(0.8) } },
    async go(g, { room, contact, back }) {
      await details(g, room)
      await g.page.locator('.details .row', { hasText: 'Block' }).click()
      await g.button('Block').click()
      await until(async () => !(await g.look()).dialogs.length, 12_000)
      if (!back) { g.owner.blocked.add(contact); return }
      await settings(g, 'Blocked people')
      const row = g.page.locator('.settings .person', { hasText: contact })
      if (!(await until(async () => (await row.count()) > 0, 6000))) { await shut(g); return { note: 'the blocked person isn’t in the list yet' } }
      await row.click()
      await wait(500)
      await shut(g)
    },
  },
  unblock: { often: 0.5, plan: async (g) => (g.owner.blocked.size ? { contact: [...g.owner.blocked][0] } : null), async go(g, { contact }) { await settings(g, 'Blocked people'); const row = g.page.locator('.settings .person', { hasText: contact }); if (await until(async () => (await row.count()) > 0, 6000)) await row.click(); g.owner.blocked.delete(contact); await wait(400); await shut(g) } },
  verify: {
    often: 0.25, async plan(g, c) { const room = c.dice.pick((await chats(g)).filter((one) => one.direct)); const other = room && Object.values(c.people).find((one) => one.user === room.contact); return other?.ready ? { room: room.id, who: other.id, match: c.dice.chance(0.75) } : null },
    async go(g, { room, who, match }, c) {
      // The other person looks at the phone, and does nothing else meanwhile.
      const there = c.people[who].gadgets.filter((one) => one.engine.alive() && !one.borrowed)
      if (there.length !== c.people[who].gadgets.length || g.borrowed) throw new Skip('the other person is busy')
      for (const one of there) one.borrowed = true
      try {
        return await compare(g, room, there, match)
      } finally {
        for (const one of there) one.borrowed = false
      }
    },
  },
  pin: { often: 0.4, plan: flag('pinned', 'Pin', 'Unpin'), go: pick },
  mute: { often: 0.4, plan: flag('muted', 'Mute', 'Unmute'), go: pick },
  archive: { often: 0.4, plan: flag('archived', 'Archive', 'Take out of the archive'), go: pick },
  unread: { often: 0.4, plan: async (g, c) => { const room = c.dice.pick(await chats(g)); return room && { room: room.id, entry: room.unread > 0 || room.marked_unread ? 'Mark as read' : 'Mark as unread' } }, async go(g, args) { try { await pick(g, args) } catch (error) { const room = (await chats(g)).find((one) => one.id === args.room); if (room && (room.unread > 0 || Boolean(room.marked_unread)) !== (args.entry === 'Mark as read')) throw new Skip('somebody read it meanwhile'); throw error } } },
  search: {
    often: 0.8,
    async plan(g, c) {
      const mine = [...c.book.notes.values()].filter((one) => one.user === g.owner.user && one.sent && !one.edited && !one.deleted && !one.file && one.at < c.book.now() - 20_000 && c.book.fate(one.room, one.at).kind === 'stays')
      const note = c.dice.pick(mine)
      const word = note && note.text.replace(TOKEN, '').match(/[\p{L}\p{M}]{4,}/u)?.[0]
      return word ? { word, token: note.token, room: note.room, jump: c.dice.chance(0.5) } : null
    },
    async go(g, { word, token, room, jump }, c) {
      await g.home()
      await g.page.getByLabel('Search chats and messages').fill(word)
      const found = await until(async () => (await g.page.locator('.chat-list .list-heading').count()) > 0, 15_000)
      await wait(300)
      const list = await g.page.locator('.chat-list .preview').allTextContents(), stands = await g.page.locator('.chat-list .empty h3, .chat-list input[type=search]').evaluateAll((all) => all.map((one) => one.value ?? one.textContent)).catch(() => null)
      const there = (await g.rooms())?.some((one) => one.id === room && !one.invited)
      if (found && jump) {
        // What was found opens, and the message is shown.
        const nth = await g.page.locator('.chat-list .list-heading + ul .chat-row').count()
        if (nth) await g.page.locator('.chat-list .list-heading + ul .chat-row').first().click({ timeout: 4000 }).catch(() => {})
        await until(async () => (await g.look()).open, 5000)
      }
      const other = await g.look()
      if (other.query) { if (other.open && g.size !== 'desktop') await g.button('Back to chats').click().catch(() => {}); await g.button('Clear search').click().catch(() => {}) }
      // The newest twenty of a chat are shown, so only no result at all is wrong.
      if (there && !found && g.since < Date.now() - 120_000) {
        // What helps to find out why: when it reached the server, what the engine finds, and whether it's found a little later.
        const ask = () => g.page.evaluate((query) => window.ear.run('timeline.search', { query }).then((one) => JSON.stringify(one).slice(0, 300), (one) => one.message), word)
        const event = [...c.book.events].filter(([, key]) => key.endsWith(` ${token}`)).map(([id]) => id)
        const sent = [...(c.book.server?.() ?? new Map()).values()].flat().find((one) => event.includes(one.id))?.at
        const began = Date.now(), engine = [await ask()]; engine.push(`after ${Date.now() - began} ms`); await wait(20_000); engine.push(await ask())
        const own = await g.page.evaluate(([room, token]) => window.ear.run('timeline.open', { room }).then((one) => one.items.filter((item) => item.text?.includes(token)).map(({ event, state, at, expires }) => ({ event, state, at, expires })), (one) => one.message), [room, token]).catch((error) => error.message)
        return { finding: 'search-misses', words: 'Search finds nothing for a word that this person wrote themselves', seen: { word, token, own, stands, list, sent: sent ? c.book.now() - sent : null, engine } }
      }
    },
  },
  // ---------------------------------------------------------------- calls
  call: { often: 0.7, async plan(g, c) { if ((await g.look()).call || c.calls === false) return null; const room = c.dice.pick((await chats(g)).filter((one) => !one.archived && one.people > 1)); return room && { room: room.id, video: c.dice.chance(0.4) } }, async go(g, { room, video }) { await at(g, room); await g.button(video ? 'Video call' : 'Voice call').click(); await until(async () => (await g.look()).call, 8000) } },
  answer: { often: 45, plan: async (g) => ((await g.look()).incoming ? {} : null), async go(g) { await g.button('Answer').click(); await until(async () => (await g.look()).call, 8000) } },
  declinecall: { often: 8, plan: async (g) => ((await g.look()).incoming ? {} : null), async go(g) { await g.page.getByTestId('incoming').getByRole('button', { name: 'Decline' }).click() } },
  joincall: { often: 3, plan: async (g) => { const now = await g.look(); return now.ongoing && !now.call ? {} : null }, async go(g) { await g.page.locator('.ongoing').getByRole('button', { name: 'Join' }).click(); await until(async () => (await g.look()).call, 8000) } },
  incall: {
    often: 6, plan: async (g, c) => ((await g.look()).call ? { what: c.dice.pick(['Mute', 'Unmute', 'Turn the camera on', 'Turn the camera off', 'Make the call small', 'Open the call', 'Show who speaks', 'Show everyone', 'Microphone, camera and speaker']) } : null),
    async go(g, { what }) { const one = what === 'Open the call' ? g.page.locator('.small-call-main') : g.button(what); if (!(await one.count())) throw new Skip('no such button now'); await one.first().click(); if (/speaker/.test(what)) { await wait(400); await g.button('Done').click() } },
  },
  hangup: { often: 3, plan: async (g) => ((await g.look()).call ? {} : null), async go(g) { await g.button('Leave the call').first().click(); if (!(await until(async () => !(await g.look()).call, 8000))) throw new Error('the call stays after leaving it') } },
  // ------------------------------------------------------------- the app
  settings: {
    often: 0.8, plan: async (g, c) => ({ page: c.dice.pick(['Protection', 'Devices', 'App lock', 'Notifications', 'Appearance', 'Blocked people', 'Licences', 'Account']), tap: c.dice.between(0, 5) }),
    async go(g, { page, tap }) {
      await settings(g, page)
      await wait(300)
      if (page === 'Appearance') await g.page.getByRole('radio').nth(tap % 3).click()
      if (page === 'Notifications') { await g.page.getByRole('switch').nth(2).click(); await wait(500); await g.page.getByRole('switch').nth(2).click() }
      if (page === 'Devices') await until(async () => (await g.page.locator('.settings .card').count()) > 0, 8000)
      await g.button('Back to settings').click()
      await shut(g)
    },
  },
  /** Stays in a window for a while, as people do. Whoever calls meanwhile has to reach them. */
  linger: {
    often: 0.8, plan: async (g, c) => ({ where: c.dice.pick(['Account', 'Appearance', 'New chat']), ms: c.dice.between(2000, 9000), answers: c.dice.chance(0.7) }),
    async go(g, { where, ms, answers }) {
      if (where === 'New chat') { await g.home(); await newChat(g) } else await settings(g, where)
      for (const end = Date.now() + ms; Date.now() < end; await wait(400)) {
        if (!(await g.look()).incoming) continue
        await wait(600)
        const card = g.page.getByTestId('incoming').last().getByRole('button', { name: answers ? 'Answer' : 'Decline' })
        const reached = await card.click({ timeout: 4000 }).then(() => true, () => false)
        // It can have ended in that moment.
        if (!reached && (await g.look()).incoming) throw new Error('a call can’t be answered over an open window')
        if (reached && answers) await until(async () => (await g.look()).call, 8000)
        break
      }
      await shut(g)
    },
  },
  textsize: { often: 0.15, plan: async (g, c) => ({ to: c.dice.pick(['0.85', '1', '1.2', '1.4']) }), async go(g, { to }) { await settings(g, 'Appearance'); await g.page.getByLabel('Text size').fill(to); await shut(g); if ((await g.look()).wide) return { finding: 'too-wide', words: `The page is wider than the screen with text size ${to}`, seen: await g.look() } } },
  myname: { often: 0.2, plan: async (g, c) => ({ name: `${g.owner.name}${c.dice.pick(['', ' ', ' 🌙', ' (away)'])}`.trim() }), async go(g, { name }) { await settings(g); await g.page.locator('.profile-row').click(); const box = g.page.getByLabel('Name', { exact: true }); await until(async () => (await box.inputValue()) !== '', 6000); await box.fill(name); const save = g.button('Save'); if (await save.isEnabled()) await save.click(); await wait(500); await shut(g) } },
  mypicture: { often: 0.15, plan: async () => ({}), async go(g) { await settings(g); await g.page.locator('.profile-row').click(); await g.page.locator('.settings input[type=file]').setInputFiles(join(FILES, 'pier.jpg')); await until(async () => (await g.page.locator('.settings .avatar img').count()) > 0, 10_000); await shut(g) } },
  back: { often: 1, plan: async () => ({}), async go(g) { await g.page.evaluate(() => (window.nacreBack ? window.nacreBack() : history.back())); await wait(150) } },
  reload: { often: 0.4, plan: async () => ({}), async go(g) { await g.reload(); /* A call can have come over the settings before the lock was off again. */ if (await until(async () => ['home', 'Locked.'].includes((await g.look()).heading), 25_000) && (await g.look()).heading === 'Locked.') await unlock(g, '271828'); if (!(await until(async () => ['home'].includes((await g.look()).heading), 25_000))) throw new Error(`after a reload the app shows “${(await g.look()).heading}”`) } },
  crash: { often: 0.25, plan: async (g, c) => ({ away: c.dice.pick([300, 2000, 8000]) }), async go(g, { away }) { await g.crash(away); if (!(await until(async () => ['home', 'Locked.'].includes((await g.look()).heading), 40_000))) throw new Error(`after the app was killed it shows “${(await g.look()).heading}”`); if ((await g.look()).heading === 'Locked.') await unlock(g) } },
  /** Sends, and the app is killed at that very moment. */
  sendandcrash: { often: 0.25, plan: async (g, c) => { const room = await here(g, c); return room && { room, texts: [message(c, g), message(c, g)], after: c.dice.between(0, 400) } }, async go(g, { room, texts, after }) { await at(g, room); for (const text of texts) await write(g, text); await wait(after); await g.crash(500); if (!(await until(async () => ['home', 'Locked.'].includes((await g.look()).heading), 40_000))) throw new Error(`after the app was killed it shows “${(await g.look()).heading}”`); if ((await g.look()).heading === 'Locked.') await unlock(g) } },
  lock: {
    often: 0.15, plan: async (g, c) => ({ code: '271828', stay: c.dice.pick([0, 0, 4000, 25_000]) }),
    async go(g, { code, stay = 0 }) {
      await settings(g, 'App lock')
      await wait(200)
      if (await g.page.getByLabel('Again').count()) { await g.page.getByLabel('Passcode', { exact: true }).fill(code); await g.page.getByLabel('Again').fill(code); await g.button('Turn on').click(); if (!(await until(async () => (await g.button('Lock now').count()) > 0, 20_000))) throw new Error('the lock doesn’t turn on') }
      g.owner.code = code
      await g.button('Lock now').click()
      if (!(await until(async () => (await g.look()).heading === 'Locked.', 15_000))) throw new Error('the app doesn’t lock')
      // The others go on writing, and calling, meanwhile.
      await wait(stay)
      const left = await g.page.evaluate(() => document.querySelectorAll('.bubble, .chat-row').length)
      await unlock(g, code)
      if (left) return { finding: 'locked-shows-chats', words: 'Chats can be seen while the app is locked', private: true }
      await settings(g, 'App lock')
      await g.button('Turn app lock off').click()
      await g.page.getByLabel('Your passcode').fill(code)
      await g.button('Turn off').click()
      if (!(await until(async () => (await g.page.getByLabel('Again').count()) > 0, 20_000))) throw new Error('the lock doesn’t turn off')
      await shut(g)
    },
  },
  password: {
    often: 0.03, plan: async (g, c) => ({ next: `the words of day ${c.dice.between(100, 999)}`, others: c.dice.chance(0.25) }),
    async go(g, { next, others: rest }, c) {
      const friends = g.owner.gadgets.filter((one) => one !== g)
      if (friends.some((one) => one.borrowed)) throw new Skip('the other device is busy')
      for (const one of friends) one.borrowed = true
      try {
        await settings(g, 'Account')
        await g.page.getByLabel('Password now').fill(c.password(g.owner))
        await g.page.getByLabel('New password').fill(next)
        await g.page.getByLabel('Again').fill(next)
        if (rest) await g.page.getByRole('switch', { name: /Sign out my other/ }).click()
        const hash = () => c.world.ask(`select password_hash hash from users where name = '${g.owner.user}'`)[0]?.hash, before = hash()
        await g.button('Change password').click()
        // The words are gone after some seconds, and on a slow machine nobody has seen them by then. The boxes are empty only when it worked.
        const said = await until(async () => (await g.page.getByText('Your password is changed').count()) || (await g.page.getByLabel('New password').inputValue().catch(() => next)) === '' ? 'changed' : (await g.page.locator('.settings .field-error, .settings [role=alert]').allTextContents()).join(' ') || null, 60_000)
        // The line broke just then, and the app says that it doesn't know. The server does.
        if (/didn’t say/.test(said ?? '')) { await shut(g); await wait(3000); if (hash() !== before) g.owner.password = next; return { note: `no answer about the password, and it ${hash() === before ? 'is the old one' : 'is changed'}` } }
        if (said !== 'changed') { await shut(g); return g.engine.line.mode === 'good' && !/reached/.test(said) ? { finding: 'password-refused', words: 'A new password isn’t taken', seen: { said } } : { note: `no new password: ${said}` } }
        g.owner.password = next
        await shut(g)
        if (rest) for (const one of friends) await again(one, c)
      } finally { for (const one of friends) one.borrowed = false }
    },
  },
  renamedevice: {
    often: 0.05, plan: async (g, c) => ({ name: `${c.dice.pick(['Old', 'New', 'Work', 'Kitchen'])} ${c.dice.pick(['phone', 'laptop', 'tablet'])}` }),
    async go(g, { name }) {
      await settings(g, 'Devices')
      const own = g.page.locator('.settings .card', { hasText: 'This device' })
      await own.getByRole('button', { name: 'Rename' }).click()
      await g.page.getByLabel('Name', { exact: true }).fill(name)
      await g.button('Save').click()
      if (!(await until(async () => (await own.innerText()).includes(name), 30_000))) throw new Error('the device keeps its old name')
      await shut(g)
    },
  },
  /** A new recovery key, in the settings. Whoever signs in after that uses it. */
  newkey: {
    often: 0.03, plan: async () => ({}),
    async go(g, _, c) {
      await settings(g, 'Account')
      await g.page.locator('.settings .row', { hasText: 'Make a new recovery key' }).click()
      await g.page.getByLabel('Your password').fill(c.password(g.owner))
      await g.button('Go on').click()
      const create = g.button('Create recovery key')
      await until(async () => (await create.count()) || (await g.page.getByTestId('recovery-key').count()), 30_000)
      const shown = g.page.getByTestId('recovery-key')
      // It says so when it didn't work out, and then the person presses again.
      await until(async () => { if (await create.count() && await create.isEnabled()) await create.click({ timeout: 2000 }).catch(() => {}); return shown.count() }, 180_000, 2000)
      await shown.waitFor({ timeout: 5000 })
      const key = (await shown.locator('span').allTextContents()).join(' ')
      if (key === g.owner.key) return { finding: 'key-stays', words: 'The new recovery key is the old one', private: true }
      await c.quiet(g); await g.page.getByRole('button', { name: 'I kept it' }).click()
      await g.page.getByLabel('Last group').fill(key.split(' ').at(-1))
      g.owner.key = key
      await c.quiet(g); await g.button('Done').click()
      await shut(g)
    },
  },
  /** One device signs out another one of the same person, who then signs in there again. */
  kick: {
    often: 0.03, plan: async (g) => { const other = g.owner.gadgets.find((one) => one !== g && !one.borrowed); return other && { name: other.name } },
    async go(g, { name }, c) {
      const other = g.owner.gadgets.find((one) => one.name === name)
      if (!other || other.borrowed) throw new Skip('the other device is busy')
      other.borrowed = true
      try {
        // What it still sends goes with it, as on a phone that somebody else signs out.
        await until(async () => !(await other.look()).waiting.length, 8000); await wait(4000)
        const id = await other.page.evaluate(() => window.ear.run('trust.devices').then((all) => all.devices.find((one) => one.this).id))
        const before = await g.page.evaluate(() => window.ear.run('trust.devices').then((all) => all.devices.map((one) => one.id)))
        if (!before.includes(id)) return { finding: 'device-missing', words: 'The list of devices leaves one out', seen: { id, before } }
        await settings(g, 'Devices')
        await g.page.locator('.settings .card').nth(await g.page.evaluate((id) => window.ear.run('trust.devices').then(({ devices }) => devices.toSorted((a, b) => Number(b.this) - Number(a.this)).findIndex((one) => one.id === id)), id)).getByRole('button', { name: 'Remove' }).click()
        await g.page.getByLabel('Your password').fill(c.password(g.owner))
        ;(g.owner.removals ??= []).push(Date.now())
        await g.button('Remove').last().click()
        const gone = await until(async () => g.page.evaluate((id) => window.ear.run('trust.devices').then((all) => !all.devices.some((one) => one.id === id)), id), 30_000, 1000)
        await shut(g)
        if (!gone) throw new Error('the removed device stays in the list')
        await again(other, c)
      } finally { other.borrowed = false }
    },
  },
  wander: {
    often: 0.5, plan: async (g, c) => ({ steps: Array.from({ length: c.dice.between(3, 9) }, () => [c.dice.next(), c.dice.weigh([['tap', 7], ['escape', 2], ['back', 1]])]) }),
    async go(g, { steps }) {
      // Anything that can be pressed, except what ends the account, calls, or leaves the test.
      for (const [where, what] of steps) {
        if (what === 'escape') { await g.page.keyboard.press('Escape'); continue }
        if (what === 'back') { await g.page.evaluate(() => (window.nacreBack ? window.nacreBack() : history.back())); continue }
        await g.page.evaluate((where) => {
          const top = [...document.querySelectorAll('dialog[open]:not(.incoming)')].at(-1) ?? document.querySelector('.menu') ?? document.body
          const all = [...top.querySelectorAll('button, [role=button], [role=switch], input[type=checkbox]')].filter((one) => one.getClientRects().length && !one.disabled && !/Sign out|Delete|Leave|Remove|Block|call|Answer|Decline|Get new keys|Start over|recovery|Send|Lock now|Turn|Accept|Attach|picture|camera|Don’t send|Save|Create|Forward|Record|Verify|Approve|Install|asked them|person|admin/i.test(`${one.textContent} ${one.getAttribute('aria-label')} ${one.className}`))
          all[Math.floor(where * all.length)]?.click()
        }, where)
        await wait(120)
      }
      await g.tidy()
      const now = await g.look()
      // A call that rings lies on top, and Escape doesn't decline it.
      if (now.incoming) return { note: 'someone calls just now' }
      if (now.dialogs.length || now.menu) return { finding: 'dialog-stays', words: 'A dialog or menu doesn’t go away with Escape', seen: now.dialogs }
    },
  },
  keys: {
    often: 0.3, plan: async (g, c) => { const room = c.dice.pick(await chats(g)); return room && { name: room.name, room: room.id, text: message(c, g).replace(/\n/g, ' ') } },
    async go(g, { name, room, text }) {
      const { page } = g
      await g.home()
      await page.keyboard.press('Control+k')
      await page.keyboard.type([...name].slice(0, 12).join(''))
      await wait(500)
      await page.keyboard.press('ArrowDown')
      if (!(await page.evaluate(() => document.activeElement?.classList.contains('chat-row')))) { await g.home(); return { note: 'the arrow key found no chat' } }
      await page.keyboard.press('Enter')
      if (!(await until(() => page.evaluate(() => document.activeElement?.tagName === 'TEXTAREA'), 5000))) return ((now) => now.blocked || now.recording || (now.changed && now.draft === null))(await g.look()) ? { note: 'nothing can be written there' } : { finding: 'keyboard-no-focus', words: 'After opening a chat with the keyboard, typing goes nowhere', seen: await g.look() }
      if ((await g.look()).room !== room) { await g.home(); return { note: 'two chats with the same name' } }
      await page.keyboard.press('Control+a')
      await page.keyboard.type(text)
      await page.keyboard.press('Enter')
      await g.home()
    },
  },
  // -------------------------------------------------- what people do less often
  /** Presses one chat after another without waiting for any. The last one has to be the one that opens. */
  flick: {
    often: 0.7, plan: async (g, c) => { const all = (await chats(g)).filter((one) => !one.archived); return all.length > 1 ? { rooms: Array.from({ length: c.dice.between(3, 7) }, () => c.dice.pick(all).id), pause: c.dice.pick([0, 40, 150, 400]) } : null },
    async go(g, { rooms, pause }) {
      await g.home()
      await g.page.getByRole('tab', { name: 'All' }).click()
      const pressed = await g.page.evaluate(async ([rooms, pause]) => {
        let last = null
        for (const id of rooms) {
          const shown = window.ear.rooms.filter((one) => !one.invited && !one.archived).toSorted((a, b) => Number(b.pinned) - Number(a.pinned))
          const row = document.querySelector('.chat-list .list-scroll > ul')?.querySelectorAll('.chat-row')[shown.findIndex((one) => one.id === id)]
          // On a small screen the open chat covers the list.
          if (row?.checkVisibility()) { row.click(); last = [id, row.querySelector('b')?.textContent ?? null] }
          await new Promise((next) => setTimeout(next, pause))
        }
        return last
      }, [rooms, pause])
      if (!pressed) throw new Skip('no chat in sight')
      const right = await until(async () => { const now = await g.look(); return now.open && (now.title === pressed[1] || now.title === (await g.rooms())?.find((one) => one.id === pressed[0])?.name) }, 6000)
      if (!right) { const now = await g.look(); return { finding: 'wrong-chat-opens', words: 'After pressing several chats quickly, another one than the last is open', seen: { pressed, title: now.title, open: now.open } } }
    },
  },
  /** Looks at something else while the chat stays open. What comes meanwhile isn't read before this person is back. */
  lookaway: {
    often: 0.8, plan: async (g, c) => { const room = await here(g, c); return room && { room, ms: c.dice.pick([1500, 6000, 15_000, 30_000]), hides: g.size !== 'desktop' || c.dice.chance(0.3) } },
    async go(g, { room, ms, hides }) {
      await at(g, room)
      const turn = (away) => g.page.evaluate(([away, hides]) => {
        document.hasFocus = () => !away
        if (hides) for (const [name, value] of [['visibilityState', away ? 'hidden' : 'visible'], ['hidden', away]]) Object.defineProperty(document, name, { configurable: true, get: () => value })
        if (hides) document.dispatchEvent(new Event('visibilitychange'))
        window.dispatchEvent(new Event(away ? 'blur' : 'focus'))
        if (!away) { delete document.hasFocus; delete document.visibilityState; delete document.hidden }
      }, [away, hides])
      const line = async () => (await g.rooms())?.find((one) => one.id === room)
      await wait(800)
      await turn(true)
      try {
        await wait(400)
        const times = () => g.page.evaluate(() => window.ear.times['timeline.read'] ?? 0)
        const before = await times(), had = (await line())?.unread ?? 0
        await wait(ms)
        const after = await times(), now = (await line())?.unread ?? 0
        if (after > before) return { finding: 'read-unseen', words: 'What came while nobody looked counts as read', seen: { room, asked: after - before, had, now, hides } }
      } finally { await turn(false).catch(() => {}) }
      await wait(500)
      await g.page.locator('.to-end').click({ timeout: 1000 }).catch(() => {})
    },
  },
  /** Sends something big, and writes in another chat while it's on its way. */
  sendandgo: {
    often: 0.6, plan: async (g, c) => {
      const all = (await chats(g)).filter((one) => !one.archived)
      const room = await here(g, c), other = all.length > 1 ? c.dice.pick(all).id : null
      return room && other && room !== other ? { room, other, kind: c.dice.pick(['photo', 'video', 'big']), token: c.book.token(c.dice), text: message(c, g), back: c.dice.chance(0.5) } : null
    },
    async go(g, { room, other, kind, token, text, back }, c) {
      await at(g, room)
      await g.page.getByTestId('files').setInputFiles([file(c, kind, token)])
      await g.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click()
      // The window with the files goes once they are on their way.
      if (!(await until(async () => !(await g.look()).dialogs.length, 40_000))) { const { toasts } = await g.look(); await g.tidy(); return { note: `the file wasn’t sent: ${toasts.map((one) => one.text)}` } }
      await at(g, other)
      await write(g, text)
      if (back) await at(g, room)
    },
  },
  /** Begins something that can't be taken back, is asked, and says no. Nothing happens then. */
  secondthoughts: {
    often: 0.7, plan: async (g, c) => {
      const what = c.dice.pick(['leave', 'delete', 'block'])
      if (what === 'leave') { const room = await some(g, c); return room && { what, room } }
      if (what === 'block') { const one = c.dice.pick((await chats(g)).filter((one) => one.direct)); return one && { what, room: one.id } }
      const one = await own(g, c, (one) => one.own)
      return one && { what, room: one.room, event: one.event }
    },
    async go(g, { what, room, event }) {
      const command = { leave: 'rooms.leave', delete: 'timeline.delete', block: 'people.block' }[what]
      const times = () => g.page.evaluate((command) => window.ear.times[command] ?? 0, command)
      const before = await times()
      if (what === 'delete') { await at(g, room); await g.menu(event, 'Delete for everyone') }
      else { await details(g, room); await g.page.locator('.details .row', { hasText: what === 'leave' ? /Leave group|Delete chat/ : 'Block' }).click() }
      const dialog = g.page.getByRole('dialog').last()
      await dialog.getByRole('button', { name: 'Cancel', exact: true }).click()
      if (!(await until(async () => !(await g.look()).dialogs.length, 4000))) throw new Error('“Cancel” doesn’t close the question')
      await wait(600)
      if ((await times()) > before) return { finding: 'did-it-anyway', words: `“Cancel” was pressed, and it happened all the same: ${what}`, seen: { command, room } }
    },
  },
  /** Presses a quote, and wants to see the message that it is about. */
  quote: {
    often: 1, plan: async (g, c) => { const one = await own(g, c, (one) => one.quote); return one && { room: one.room, event: one.event } },
    async go(g, { room, event }) {
      await at(g, room)
      const quote = g.page.locator(`.message[data-event="${event}"] .quoted`)
      if (!(await quote.count())) throw new Skip('it has no quote')
      await quote.click({ timeout: 4000 })
      await until(() => g.page.evaluate(() => Boolean(document.querySelector('.message.found, .message[data-found=true], .toast'))), 6000)
      await g.toEnd()
    },
  },
  /** A sound from the middle on, and then once more from the start. */
  listen: {
    often: 0.6, plan: async (g, c) => { const room = await here(g, c); return room && { room, part: c.dice.next() } },
    async go(g, { room, part }) {
      await at(g, room)
      const sound = g.page.locator('.sound').last()
      if (!(await sound.count())) throw new Skip('no sound here')
      await sound.scrollIntoViewIfNeeded()
      const { width, height } = await sound.locator('.wave').boundingBox()
      await sound.locator('.wave').click({ position: { x: Math.max(1, width * part), y: height / 2 } })
      await wait(900); await sound.locator('.sound-play').click(); await wait(300)
    },
  },
  /** A picture from another program: pasted, or dropped into the chat. */
  drop: {
    often: 0.5, plan: async (g, c) => { const room = await here(g, c); return room && { room, how: c.dice.pick(['paste', 'drop']), token: c.book.token(c.dice), sends: c.dice.chance(0.8) } },
    async go(g, { room, how, token, sends }) {
      await at(g, room)
      await g.page.evaluate(async ([how, name]) => {
        const canvas = Object.assign(document.createElement('canvas'), { width: 60, height: 40 }); canvas.getContext('2d').fillRect(5, 5, 30, 20)
        const data = new DataTransfer()
        data.items.add(new File([await new Promise((done) => canvas.toBlob(done))], name, { type: 'image/png' }))
        const box = document.querySelector('textarea')
        box.dispatchEvent(how === 'paste' ? new ClipboardEvent('paste', { clipboardData: data, bubbles: true, cancelable: true }) : new DragEvent('drop', { dataTransfer: data, bubbles: true, cancelable: true }))
      }, [how, `Pasted #${token}.png`])
      if (!(await until(async () => (await g.look()).dialogs.length, 6000))) return { finding: 'drop-ignored', words: `A picture that is ${how === 'paste' ? 'pasted' : 'dropped'} into a chat does nothing`, seen: await g.look() }
      await g.page.getByRole('dialog').getByRole('button', { name: sends ? 'Send' : 'Cancel', exact: true }).click()
      if (!(await until(async () => !(await g.look()).dialogs.length, 20_000))) { await g.tidy(); return { note: 'the picture wasn’t sent' } }
    },
  },
  /** The window gets narrow, as beside another one, or a phone is turned. */
  resize: {
    often: 0.4, plan: async (g, c) => ({ sizes: Array.from({ length: c.dice.between(1, 3) }, () => c.dice.pick([[360, 700], [600, 500], [844, 390], [1000, 700], [320, 568]])) }),
    async go(g, { sizes }) {
      const before = await g.page.evaluate(() => [innerWidth, innerHeight])
      try {
        for (const [width, height] of sizes) {
          await g.page.setViewportSize({ width, height }); await wait(500)
          const now = await g.look()
          if (now.wide) return { finding: 'too-wide', words: `The page is wider than the window at ${width} × ${height}`, seen: now }
        }
      } finally { await g.page.setViewportSize({ width: before[0], height: before[1] }) }
    },
  },
  pictureoff: { often: 0.1, plan: async () => ({}), async go(g) { await settings(g); await g.page.locator('.profile-row').click(); const off = g.button('Remove the picture'); if (!(await until(() => off.count(), 2500))) { await shut(g); throw new Skip('there is no picture') } await off.click(); const said = []; const gone = await until(async () => { for (const { text, error } of (await g.look()).toasts) if (error && !said.includes(text)) said.push(text); return !(await off.count()) || said.length }, 40_000); if (said.length) { await shut(g); throw new Skip(`it says why: ${said[0]}`) } if (g.engine.line.mode === 'good' && !gone) { await shut(g); return { finding: 'picture-stays', words: 'The own picture can’t be taken off', seen: (await g.look()).toasts } } await shut(g) } },
  /** “Someone saw my recovery key”. Everyone hears that the identity changed. Only who has one device, as the others would all have to be approved again. */
  newidentity: {
    often: 0.03, plan: async (g) => (g.owner.gadgets.length === 1 ? {} : null),
    async go(g, _, c) {
      if (g.engine.line.mode !== 'good') throw new Skip('not on such a line')
      await settings(g, 'Account')
      await g.page.locator('.settings .row:not([role=switch])', { hasText: 'Someone saw my recovery key' }).click()
      await g.page.getByLabel('Your password').fill(c.password(g.owner))
      await g.button('Get new keys').click()
      const create = g.button('Create recovery key'), shown = g.page.getByTestId('recovery-key')
      // The proof of who it is lasts only some minutes, and ends with the app.
      const said = new Set(), hear = async () => { const { toasts, dialogs } = await g.look(); for (const one of [...toasts, ...dialogs]) said.add(one.text ?? one) }
      if (!await until(async () => { await hear(); if (await g.page.getByLabel('Your password').count()) { said.add('proves'); await c.proves(g) } else if (await create.count() && await create.isEnabled()) await create.click({ timeout: 2000 }).then(() => said.add('pressed'), (error) => said.add(error.message.slice(-300))); await hear(); return shown.count() }, 120_000, 1500)) throw new Error(`no new recovery key after two minutes: ${[...said].join(' | ')}`)
      const old = g.owner.key
      g.owner.key = await c.keep(g)
      if (g.owner.key === old) return { finding: 'key-stays', words: 'The new recovery key is the old one', private: true }
    },
  },
  /** The device is lost: signed out from nothing, signed in on a new one with the recovery key. */
  /** Somebody with one device gets a second one, and uses both from then on. Twice in a round at most, for the computer's sake. */
  seconddevice: {
    often: process.env.NACRE_SOON ? 5 : 0.15,
    plan: async (g, c) => (hooks.came && g.owner.gadgets.length === 1 && !g.kind && g.owner.key && g.since < Date.now() - Number(process.env.NACRE_SOON || 180_000) && (hooks.bought ?? 0) < 2
      ? { size: c.dice.pick(['phone', 'desktop', 'tablet'].filter((one) => one !== g.size)), way: c.dice.pick(['key', 'device']) } : null),
    async go(g, { size, way }, c) {
      hooks.bought = (hooks.bought ?? 0) + 1
      const before = new Set(((await g.rooms()) ?? []).filter((one) => !one.invited && !one.over).map((one) => one.id))
      await g.home()
      const one = await c.another(g.owner, size, `${g.owner.id}-${size}`, way === 'key')
      if (way === 'device') {
        // Both devices are in front of them, and the question comes up on the first.
        await one.button('Use another device').click({ timeout: 20_000 })
        await g.button('Start').click({ timeout: 40_000 })
        const shows = await until(async () => (await one.page.getByTestId('emoji').count()) && (await g.page.getByTestId('emoji').count()), 40_000)
        if (!shows) throw new Error('no pictures to compare on the new device')
        await g.button('They match').click({ timeout: 8000 }); await one.button('They match').click({ timeout: 8000 }).catch(() => {})
        await one.page.getByRole('heading', { name: 'Chats', exact: true }).waitFor({ timeout: 60_000 })
        await g.button('Done').click({ timeout: 4000 }).catch(() => {})
        one.since = Date.now(); one.approved = c.book.now(); one.signedIn = [one.approved]
      }
      g.owner.gadgets.push(one)
      hooks.came(one)
      const all = await until(async () => { const has = new Set(((await one.rooms()) ?? []).map((line) => line.id)); return [...before].every((id) => has.has(id)) }, 30_000, 500)
      if (!all) return { finding: 'second-device-lacks-chats', words: 'A new device doesn’t have all the chats after half a minute', seen: { had: before.size, has: (await one.rooms())?.length ?? null } }
    },
  },
  newphone: { often: 0.02, plan: async (g) => (g.owner.id === 'nils' && g.since < Date.now() - 180_000 ? {} : null), async go(g, _, c) { await c.lose(g) } },
}

/** A device that was signed out from elsewhere clears itself and says so. Then its owner signs in there again. */
async function again(g, c) {
  g.engine.line.set('good')
  if (!(await until(async () => (await g.button('I already have an account').or(g.button('Sign in')).count()) > 0, 60_000))) throw new Error(`signed out from another device, ${g.name} shows “${(await g.look()).heading}”`)
  await c.signIn(g)
}
async function compare(g, room, there, match) {
  await wait(1500)
  await details(g, room)
  if (!(await g.button('Verify').count())) throw new Skip('verified already')
  // On another of their devices they can have done it just now.
  await g.button('Verify').click().catch(async (error) => { if (/^Verified/.test((await g.look()).status ?? '')) throw new Skip('verified meanwhile'); throw error })
  const other = await until(async () => { for (const one of there) if (await one.button('Start').count()) return one }, 15_000)
  if (!other) { await g.tidy(); return { note: 'the other person saw no request' } }
  await other.button('Start').click()
  const shows = await until(async () => (await g.page.getByTestId('emoji').count()) && (await other.page.getByTestId('emoji').count()), 20_000)
  if (!shows) { await g.tidy(); await other.tidy(); return { note: 'no pictures to compare' } }
  const [a, b] = await Promise.all([g, other].map((one) => one.page.getByTestId('emoji').locator('li').allTextContents()))
  if (a.join() !== b.join()) return { finding: 'verify-differs', words: 'The pictures to compare differ', private: true, seen: { a, b } }
  const press = match ? 'They match' : 'They’re different'
  for (const one of [g, other]) await one.page.getByRole('button', { name: press }).first().click({ timeout: 5000 }).catch(() => {})
  await wait(1500)
  for (const one of [g, other]) { await one.button('Done').click({ timeout: 1500 }).catch(() => {}); await one.tidy() }
  return { note: press }
}
/** An invitation that was answered a moment ago can still be on the screen. */
async function invitation(g, name) {
  await g.home()
  await g.page.getByTestId('invite').first().getByRole('button', { name }).click({ timeout: 4000 }).catch(async (error) => { const now = await g.look(); // On a phone the chat that was accepted before can come up just now, and covers the list.
    if (!now.invites || (now.open && !now.wide) || now.waiting.some((one) => one.command === 'rooms.accept')) throw new Skip('answered already'); throw error })
}
async function unlock(g, code = g.owner.code) {
  await g.page.getByLabel('Passcode').fill(code)
  await g.button('Unlock').click()
  if (!(await until(async () => (await g.look()).heading === 'home', 40_000))) throw new Error(`unlocking ends at “${(await g.look()).heading}”: ${(await g.look()).problems}`)
}
export { settings, unlock }
async function person(g, room, nth, entry) {
  await details(g, room)
  const all = g.page.locator('.details .person')
  const count = await all.count()
  if (!count) throw new Skip('nobody there')
  const one = all.nth(nth % count)
  const who = await one.locator('small').first().textContent()
  await one.click()
  if (who === g.owner.user) return { note: 'that’s me' }
  const item = g.page.getByRole('menuitem', { name: entry, ...(typeof entry === 'string' && { exact: true }) })
  if (!(await item.count())) { await g.page.keyboard.press('Escape'); throw new Skip('may not') }
  await item.click()
  await wait(500)
}
function flag(field, on, off) { return async (g, c) => { const room = c.dice.pick(await chats(g)); return room && { room: room.id, entry: room[field] ? off : on } } }
async function pick(g, { room, entry }) { try { await menuOf(g, room, entry) } catch (error) { await g.tidy(); if (error instanceof Skip) throw error; throw new Error(`“${entry}” can’t be picked: ${error.message.split('\n')[0]}`) } }
