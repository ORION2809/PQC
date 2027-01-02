// Gives everyone an account and devices, in a world of their own.
import { join } from 'node:path'
import { Book } from './book.mjs'
import { Dice, until, wait } from './dice.mjs'
import { Gadget } from './gadget.mjs'
import { Phone } from './phone.mjs'
import { MOVES } from './moves.mjs'
import { PASSWORD, PEOPLE } from './people.mjs'
import { DOMAIN, stack } from './stack.mjs'

/**
 * @param out a folder for this world
 * @param heard gets every answer of every engine
 */
export async function cast(out, { seed = 1, offset = 0, skews = {}, heard = () => {}, phone, many } = {}) {
  const world = await stack(join(out, 'world'), { offset, many })
  const book = new Book(world)
  const people = {}
  const context = { world, book, people, lose, signIn, another, quiet, keep, proves, password: (owner) => owner.password ?? PASSWORD }
  const hear = (g, one) => { book.heard(g, one); heard(g, one) }
  async function gadget(owner, size, name) {
    const one = ['android', 'ios', 'linux'].includes(size)
      ? new Phone(owner, size, await world.line(`${seed} ${name}`, 8018), hear)
      : new Gadget(owner, await world.device(name, `${seed} ${name}`), size, hear)
    const { engine } = one
    one.dice = new Dice(`${seed} ${name}`)
    one.context = Object.assign(Object.create(context), { dice: one.dice })
    one.skew = skews[name] ?? 0
    if (one.skew) engine.clock(one.skew)
    await one.open()
    return one
  }
  async function register(id) {
    const { devices, ...habits } = PEOPLE[id]
    const owner = (people[id] = { id, ...habits, user: `@${id}:${DOMAIN}`, gadgets: [], blocked: new Set(), everBlocked: new Set(), ready: false })
    if (phone?.who === id) devices[0] = phone.kind
    const first = await gadget(owner, devices[0], `${id}-${devices[0]}`)
    owner.gadgets.push(first)
    const { page } = first
    await page.getByLabel('Server').fill(first.engine.line.url, { timeout: 45_000 }) // the very first page of a busy machine takes its time
    await page.getByLabel('Your name').fill(owner.name)
    await page.getByLabel('Username').fill(id)
    await page.getByLabel('Password').fill(PASSWORD)
    if (await page.getByLabel('Again').count()) await page.getByLabel('Again').fill(PASSWORD)
    await first.button('Create account').click()
    await first.button('Create recovery key').click({ timeout: 60_000 })
    owner.key = await keep(first)
    first.since = Date.now()
    for (const size of devices.slice(1)) owner.gadgets.push(await another(owner, size, `${id}-${size}`))
    owner.ready = true
  }
  /** Someone who has just installed the app. */
  async function blank(like) {
    const { devices, ...habits } = PEOPLE[like]
    // Another test may have had this person.
    let id = like; for (let n = 2; people[id]; n++) id = `${like}${n}`
    const owner = (people[id] = { id, ...habits, user: `@${id}:${DOMAIN}`, gadgets: [], blocked: new Set(), everBlocked: new Set(), ready: false })
    const one = await gadget(owner, devices[0], `${id}-${devices[0]}`)
    owner.gadgets.push(one)
    // The page can ask its engine something once it shows where to begin.
    await one.button('Create account').waitFor({ timeout: 60_000 })
    return owner
  }
  /** Shows the recovery key, checks it like the app asks, and says it. */
  /** A call can come in at any moment, and stands over everything. */
  async function quiet(g) {
    if ((await g.look()).incoming) await g.page.getByTestId('incoming').last().getByRole('button', { name: 'Decline' }).click({ timeout: 3000 }).catch(() => {})
  }
  /** Making a key again takes the password. */
  async function proves(g) {
    const field = g.page.getByLabel('Your password')
    if (!(await field.count())) return
    await quiet(g); await field.fill(g.owner.password ?? PASSWORD); await g.button('Go on').click(); await wait(1000)
  }
  async function keep(g) {
    await g.page.getByTestId('recovery-key').waitFor({ timeout: 60_000 })
    await quiet(g)
    const key = (await g.page.getByTestId('recovery-key').locator('span').allTextContents()).join(' ')
    await g.page.getByRole('button', { name: 'I kept it' }).click()
    await g.page.getByLabel('Last group').fill(key.split(' ').at(-1))
    await quiet(g)
    await g.button('Done').click()
    await g.page.getByRole('heading', { name: 'Chats', exact: true }).waitFor({ timeout: 30_000 })
    return key
  }
  async function signIn(g, approve = true) {
    const { owner, page } = g
    // The page that asks for a new account has the same fields, and a slow machine shows it late.
    const begun = g.button('I already have an account').or(g.button('Sign in')).or(page.getByRole('heading', { name: 'Approve this device.' }))
    await begun.first().waitFor({ timeout: 60_000 })
    // Halfway through it can be on the next page already.
    if (await g.button('I already have an account').count()) await g.button('I already have an account').click()
    if (!(await page.getByRole('heading', { name: 'Approve this device.' }).count())) {
      await page.getByLabel('Server').fill(g.engine.line.url)
      await page.getByLabel('Username').fill(owner.id)
      await page.getByLabel('Password').fill(owner.password ?? PASSWORD)
      await g.button('Sign in').click()
    }
    const approves = page.getByRole('heading', { name: 'Approve this device.' })
    // The line can break just then, and the person presses once more.
    await until(async () => { if (await approves.count()) return true; if ((await g.button('Sign in').count()) && /can’t be reached/.test(await page.locator('main').first().innerText())) await g.button('Sign in').click({ timeout: 2000 }).catch(() => {}); return false }, 90_000, 1500)
    if (!await approves.count()) throw new Error(`signing in didn't get on: ${(await page.locator('main').first().innerText().catch(() => '')).slice(0, 300)}`)
    if (!approve) return
    await page.getByLabel('Recovery key').fill(owner.key)
    await g.button('Approve with the key').click()
    await page.getByRole('heading', { name: 'Chats', exact: true }).waitFor({ timeout: 60_000 })
    g.since = Date.now()
    g.approved = book.now()
    ;(g.signedIn ??= []).push(g.approved)
  }
  async function another(owner, size, name, approve = true) {
    const one = await gadget(owner, size, name)
    await signIn(one, approve)
    return one
  }
  /** Goes on where someone was interrupted: at the sign-in, or before a new recovery key was kept. */
  async function resume(g) {
    const { state } = await g.look()
    if (['signed_out', 'needs_approval'].includes(state) && g.owner.key) return signIn(g).then(() => 'signed in again')
    if (state !== 'needs_recovery' || !g.owner.key) return null
    const create = g.button('Create recovery key'), shown = g.page.getByTestId('recovery-key'), before = g.owner.key
    // What they were doing when everyone stopped can still end by itself, and it has the new key then.
    const over = async () => g.owner.key !== before && (await g.look()).state === 'ready'
    await until(async () => { if (await over()) return true; await proves(g); if (await create.count() && await create.isEnabled()) await create.click({ timeout: 2000 }).catch(() => {}); return shown.count() }, 60_000, 2000)
    if (await over()) return 'has a new recovery key'
    g.owner.key = await keep(g)
    return 'kept a new recovery key'
  }
  /** Signs out and in again with the recovery key: a lost phone, and a new one. */
  async function lose(g) {
    g.engine.line.set('good')
    await g.home()
    await g.button('Settings').last().click()
    await g.page.locator('.settings .row', { hasText: 'Sign out' }).click()
    // A second press at the same place counts only after a moment.
    await wait(400)
    await g.button('Sign out').last().click()
    await g.button('Sign in').waitFor({ timeout: 30_000 })
    await signIn(g)
  }
  /** Short words for tests that follow steps. */
  const move = (g, name, args = {}) => MOVES[name].go(g, args, g.context)
  /** A person who isn't one of the twelve, or one of them with other devices. */
  const add = async (like, devices) => {
    // Another test may have had this person. The name stays, the address is a new one.
    let id = like; for (let n = 2; people[id]; n++) id = `${like}${n}`
    PEOPLE[id] = { name: like[0].toUpperCase() + like.slice(1), does: '', pace: [0, 0], words: 'plain', ...PEOPLE[like], ...(devices && { devices }) }
    await register(id)
    return people[id]
  }
  /** Starts a chat for two, or a group, and waits until everyone is in it. */
  const together = async (first, others, name) => {
    const [g] = first.gadgets
    // On a wide window the chat before it stays open for a moment.
    const before = (await g.look()).room
    const make = () => move(g, name ? 'newgroup' : 'newchat', name ? { name, who: others.map((one) => one.user) } : { who: others[0].user })
    let said = await make()
    // Many chats in a short time: the server lets a new one start every 20 seconds then.
    for (let tries = 0; tries < 4 && /Too many tries/.test(said?.note); tries++) { await wait(21_000); said = await make() }
    if (said?.note) throw new Error(said.note)
    const room = await until(async () => { const now = await g.look(); return now.open && now.room !== before && now.room }, name ? 15_000 : 6000) || (!name && before)
    if (!room) throw new Error('the new chat didn’t open')
    for (const one of others) {
      const [phone] = one.gadgets
      // Two people have one chat: a test that begins once more finds the one from before.
      const there = async () => (await phone.rooms())?.some((other) => other.id === room && !other.invited)
      if (!(await until(async () => (await phone.look()).invites || (await there()), 20_000))) throw new Error(`${one.id} got no invitation`)
      // Someone else's invitation can wait there as well.
      for (let tries = 0; tries < 5 && !(await there()); tries++) {
        await move(phone, 'accept')
        await until(there, 8000) || await until(async () => (await phone.look()).invites, 15_000)
      }
    }
    return room
  }
  const close = async () => { await Promise.all(Object.values(people).flatMap((one) => one.gadgets).map((g) => g.close())); await world.close() }
  return { world, book, people, context, register, blank, another, signIn, resume, quiet, keep, lose, move, add, together, close }
}
