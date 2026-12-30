// A version that people have and the newest one, side by side: real interfaces, real engines, one server.
//
//     NACRE_BIN=<new nacre-bridge and nacre-call-token> NACRE_UI=<new page> \
//     OLD_BIN=<old nacre-bridge> OLD_UI=<old page> NACRE_SHIM_LIB=shim.so \
//     node tests/ui/versions.mjs <new folder>
//
// Ola has the old version, Nia the new one, and Pia moves from the old to the new one. Days pass for
// everyone at once in between, because some keys are only replaced after a day.
import { mkdirSync, mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { electron } from './electron.mjs'
import { words } from './person.mjs'
import { stack } from '../users/stack.mjs'

const here = dirname(fileURLToPath(import.meta.url))
const out = process.argv[2]
mkdirSync(out, { recursive: true })
const OLD = [process.env.OLD_BIN, process.env.OLD_UI]
const NEW = [process.env.NACRE_BIN, process.env.NACRE_UI ?? join(here, '../../app/ui/dist')]
// Each version is used the way its own tests use it, since a button can get another name.
const before = process.env.OLD_WORDS ? (await import(process.env.OLD_WORDS)).words : words
const PASS = 'a long pass phrase'
const wait = (ms) => new Promise((done) => setTimeout(done, ms))
const start = Date.now()
const say = (text) => console.log(`${((Date.now() - start) / 1000).toFixed(1).padStart(6)} s  ${text}`)
async function until(test, words, ms = 60_000) {
  for (const end = Date.now() + ms; Date.now() < end; await wait(250)) if (await test()) return
  throw new Error(words)
}

const world = await stack(out)
let skew = 0
/** The page goes by the clock of its device, also when days pass at once. */
const shift = (ms) => {
  const Real = (window.RealDate ??= Date)
  window.Date = class extends Real {
    constructor(...rest) { rest.length ? super(...rest) : super(Real.now() + ms) }
    static now() { return Real.now() + ms }
  }
}
async function newcomer(name, version) {
  const engine = await world.device(name, name)
  // It started with the newest version. Nothing of that may stay.
  await engine.kill()
  rmSync(engine.folder, { recursive: true, force: true })
  mkdirSync(engine.folder, { recursive: true })
  engine.becomes(...version)
  const one = { name, engine, async open() {
    await engine.up()
    if (!one.app) Object.assign(one, (version === OLD ? before : words)({ ...(await electron({
      args: ['--no-sandbox', join(here, 'window.cjs')],
      env: { ...process.env, NACRE_WINDOW_DATA: mkdtempSync(join(tmpdir(), 'nacre-window-')), NACRE_WINDOW_SIZE: '1280x820', NACRE_WINDOW_URL: engine.url },
    })), problems: [], server: engine.line.url }))
    else await one.page.reload()
    one.page.setDefaultTimeout(45_000)
    await one.page.evaluate(shift, skew)
  } }
  await one.open()
  await one.keepRecovery(await one.register(name, name[0].toUpperCase() + name.slice(1), PASS))
  return one
}
const pass = async (hours) => {
  skew += hours * 3_600_000
  world.clock(skew / 1000)
  await Promise.all(people.map((one) => one.page.evaluate(shift, skew)))
  await wait(4000)
}
let count = 0
/** Everyone in the open chat says something, and everyone else has to be able to read it. */
async function talk(when, ...some) {
  for (const from of some) {
    const text = `${when}, ${from.name} ${++count}`
    await from.say(text)
    for (const to of some) if (to !== from) await to.sees(text).catch(async () => {
      const last = await to.page.locator('.message').last().innerText().catch(() => 'nothing')
      throw new Error(`${to.name} can’t read what ${from.name} wrote (${when}). The last thing there is: ${last.replace(/\s+/g, ' ')}`)
    })
  }
  say(`${when}: ${some.map((one) => one.name).join(', ')} read each other`)
}
const address = (one) => `@${one.name}:pqc.localhost`
async function chat(from, to) {
  await from.button('New chat').first().click()
  await from.page.getByLabel('Find people').fill(address(to))
  await from.page.locator('.person', { hasText: address(to) }).click()
  await from.say('Hello')
  await to.button('Accept').click()
  await to.sees('Hello')
}
/** By the chat's own name: the line below it can name the same person, for as long as they spoke last there. */
async function shows(one, chat) {
  await one.page.locator('.chat-list .chat-row').filter({ has: one.page.locator('b').getByText(chat, { exact: true }) }).first().click()
  await one.page.locator('.conversation-title', { hasText: chat }).waitFor()
}
async function call(from, ...others) {
  await from.button('Video call').click()
  for (const one of others) await one.button('Answer').click()
  const all = [from, ...others]
  const pictures = (one) => one.page.evaluate(() => [...document.querySelectorAll('.tile video')].filter((video) => video.videoWidth > 0 && video.currentTime > 0.3).length)
  for (const one of all) {
    await until(async () => (await pictures(one)) === all.length, `${one.name} doesn’t see all ${all.length} pictures`)
    await until(async () => (await one.page.getByTestId('call-protected').count()) === 1, `${one.name} hasn’t got every key of the call`)
  }
  for (const one of [...others, from]) await one.button('Leave the call').click()
  for (const one of all) await one.page.getByTestId('call').waitFor({ state: 'detached' })
  say(`A video call that ${from.name} started`)
}

const people = []
let failed = 0
try {
  const [ola, nia, pia] = [await newcomer('ola', OLD), await newcomer('nia', NEW), await newcomer('pia', OLD)]
  people.push(ola, nia, pia)
  say('Three accounts: ola and pia with the old version, nia with the new one')

  await chat(ola, nia)
  await talk('Day 1', ola, nia)
  await call(ola, nia)
  await call(nia, ola)

  // What else goes from one version to the other.
  await nia.page.locator('.bubble', { hasText: 'ola 1' }).last().click({ button: 'right' })
  await nia.page.getByRole('menuitem', { name: 'Reply' }).click()
  await nia.say('An answer to that')
  await ola.page.locator('.message', { hasText: 'An answer to that' }).locator('.quoted', { hasText: 'ola 1' }).waitFor()
  // The answer quotes these words too, so it's the first one.
  await ola.page.locator('.bubble', { hasText: 'ola 1' }).first().click({ button: 'right' })
  await ola.page.getByRole('menuitem', { name: 'Edit' }).click()
  await ola.page.getByRole('textbox', { name: 'Message', exact: true }).fill('Changed by the old version')
  await ola.button('Save').click()
  await nia.sees('Changed by the old version')
  say('An answer and a change go across')

  await nia.button('New chat').first().click()
  await nia.page.locator('.row', { hasText: 'New group' }).click()
  for (const one of [ola, pia]) {
    await nia.page.getByLabel('Find people').fill(address(one))
    await nia.page.locator('.person', { hasText: address(one) }).click()
  }
  await nia.page.getByRole('button', { name: 'Next' }).click()
  await nia.page.getByLabel('Group name').fill('Both versions')
  await nia.button('Create group').click()
  await nia.page.locator('.conversation-title', { hasText: 'Both versions' }).waitFor()
  for (const one of [ola, pia]) await one.button('Accept').click()
  await wait(1500)
  await talk('Day 1 in the group', nia, ola, pia)

  await pass(25)
  await talk('Day 2 in the group', ola, nia, pia)
  for (const one of [ola, nia]) await shows(one, one === ola ? 'Nia' : 'Ola')
  await talk('Day 2', nia, ola)

  // The update: the same folder, opened by the new version.
  await pia.engine.kill()
  pia.engine.becomes(...NEW)
  await pia.open()
  await pia.page.getByRole('heading', { name: 'Chats' }).waitFor()
  await shows(pia, 'Both versions')
  await pia.sees('Day 2 in the group, ola')
  say('pia has the new version now, and her old messages are there')
  for (const one of [ola, nia]) await shows(one, 'Both versions')
  await talk('After the update', pia, ola, nia)
  await pass(26)
  await talk('Day 3 in the group', ola, pia, nia)
  await call(nia, ola, pia)
} catch (error) {
  failed = 1
  console.log(`FAIL ${error.message.replace(/\u001b\[\d+m/g, '').split('\n').slice(0, 12).join(' | ')}`)
  for (const one of people) {
    await one.shot(join(out, `versions-failed-${one.name}.png`)).catch(() => {})
    console.log(`     ${one.name}: ${await one.page.evaluate(() => document.body.innerText.replace(/\s+/g, ' ').slice(-500)).catch(String)}`)
  }
}
await Promise.all(people.map((one) => Promise.race([one.app.close(), wait(5000)]).catch(() => {})))
await Promise.race([world.close(), wait(20_000)])
process.exit(failed)
