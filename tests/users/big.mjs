// A world that has been in use for a long time: many chats, one of them very long. Says how long
// the things take that people do all day.
//
//     node tests/users/big.mjs --out <folder> [--chats 120] [--messages 3000] [--offset 600]
import { writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { parseArgs } from 'node:util'
import { cast } from './cast.mjs'
import { until, wait } from './dice.mjs'

const { values: options } = parseArgs({ options: { out: { type: 'string' }, chats: { type: 'string', default: '120' }, messages: { type: 'string', default: '3000' }, offset: { type: 'string', default: '0' } } })
const out = resolve(options.out)
const [chats, messages] = [Number(options.chats), Number(options.messages)]
const c = await cast(out, { offset: Number(options.offset), seed: 'big', many: true })
const ann = (await c.add('ann', ['desktop'])).gadgets[0]
const ben = (await c.add('ben', ['phone'])).gadgets[0]
const once = (g, command, args = {}) => g.page.evaluate(([command, args]) => window.ear.run(command, args), [command, args])
/** The server lets nobody make many groups at once. */
const ask = async (g, command, args) => {
  for (let tries = 0; ; tries++) {
    try { return await once(g, command, args) } catch (error) { if (tries > 40 || !/Too many tries/.test(error.message)) throw error }
    await wait(1500)
  }
}
const pair = await c.together(ann.owner, [ben.owner])

const times = {}
const clock = async (name, work) => { const from = Date.now(); const answer = await work(); times[name] = Date.now() - from; console.log(`${name}: ${times[name]} ms`); return answer }

await clock(`making ${chats} groups`, async () => {
  for (let n = 0; n < chats; n += 10) {
    await Promise.all(Array.from({ length: Math.min(10, chats - n) }, async (_, at) => {
      const { room } = await ask(ann, 'rooms.start_group', { name: `Group ${n + at + 1}`, people: [ben.owner.user] })
      await ask(ann, 'timeline.open', { room })
      await ask(ann, 'timeline.send', { room, text: `hello from group ${n + at + 1}`, mentions: [] })
    }))
  }
})
// Nobody has the chat open, so this shows what the engine and the server need.
for (const g of [ann, ben]) if ((await g.look()).heading !== 'home') await g.home()
await clock(`sending ${messages} messages`, async () => {
  await ask(ann, 'timeline.open', { room: pair })
  for (let n = 1; n <= messages; n++) await ask(n % 3 ? ann : ben, 'timeline.send', { room: pair, text: `line ${n} ${'and some more words '.repeat(n % 5)}`, mentions: [] })
  await until(async () => (await ask(ben, 'timeline.open', { room: pair })).items.at(-1)?.text?.startsWith(`line ${messages} `), 180_000, 1000)
})

for (const g of [ann, ben]) {
  const who = g.owner.id
  await clock(`${who}: opening the app until the chats show`, async () => { await g.crash(300); await until(async () => (await g.look()).heading === 'home' && (await g.look()).rows > 0, 120_000, 50) })
  await wait(3000)
  await clock(`${who}: opening the long chat`, async () => { await g.enter(pair); await until(async () => (await g.messages()).length > 10, 60_000, 30) })
  await clock(`${who}: a second time`, async () => { await g.home(); await g.enter(pair) })
  // From the key to the picture on the screen, while typing.
  await g.field.click()
  times[`${who}: a letter shows after, at worst`] = await g.page.evaluate(async () => {
    const field = document.querySelector('.composer textarea')
    let worst = 0
    for (let n = 0; n < 40; n++) {
      const from = performance.now()
      const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set
      set.call(field, field.value + 'x')
      field.dispatchEvent(new Event('input', { bubbles: true }))
      await new Promise((done) => requestAnimationFrame(() => setTimeout(done)))
      worst = Math.max(worst, performance.now() - from)
    }
    return Math.round(worst)
  })
  await g.field.fill('')
  await clock(`${who}: scrolling back through 800 messages`, async () => {
    await until(async () => { await g.page.evaluate(() => { const view = document.querySelector('.timeline'); view.scrollTop = 0; view.dispatchEvent(new Event('scroll')) }); return (await g.page.locator('.message').count()) >= Math.min(800, messages * 0.9) }, 180_000, 60)
  })
  times[`${who}: a letter with 800 messages on the screen, at worst`] = await g.page.evaluate(async () => {
    const field = document.querySelector('.composer textarea')
    let worst = 0
    for (let n = 0; n < 20; n++) {
      const from = performance.now()
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set.call(field, field.value + 'x')
      field.dispatchEvent(new Event('input', { bubbles: true }))
      await new Promise((done) => requestAnimationFrame(() => setTimeout(done)))
      worst = Math.max(worst, performance.now() - from)
    }
    return Math.round(worst)
  })
  await g.field.fill('')
  const other = g === ann ? ben : ann
  const cdp = await g.page.context().newCDPSession(g.page)
  await cdp.send('Performance.enable')
  const busy = async () => Object.fromEntries((await cdp.send('Performance.getMetrics')).metrics.map(({ name, value }) => [name, value])).TaskDuration * 1000
  const from = await busy()
  await ask(other, 'timeline.open', { room: pair })
  for (let n = 1; n <= 20; n++) await ask(other, 'timeline.send', { room: pair, text: `more ${who} ${n}`, mentions: [] })
  await until(async () => (await g.page.locator('.message').last().innerText()).includes(`more ${who} 20`), 60_000, 200)
  times[`${who}: work for each message that arrives, with 800 on the screen`] = Math.round((await busy() - from) / 20)
  await clock(`${who}: sending until it shows`, async () => { await g.field.fill(`now ${who}`); await g.page.keyboard.press('Enter'); await until(async () => (await g.page.locator('.bubble', { hasText: `now ${who}` }).count()) > 0, 20_000, 20) })
  await clock(`${who}: searching a word`, async () => { await g.home(); await g.page.locator('.chat-list input[type=search]').fill('line 77'); await until(async () => (await g.page.locator('.list-heading').count()) > 0, 20_000, 30) })
  await g.page.locator('.chat-list input[type=search]').fill('')
  times[`${who}: memory of the engine, MB`] = (await g.cost?.().catch(() => null))?.engine ?? null
}
console.log(JSON.stringify(times, null, 1))
writeFileSync(join(out, 'times.json'), JSON.stringify(times, null, 1))
await c.close()
process.exit(0)
