// Every known bug as a few steps, to see whether it's still there.
//
//     node tests/users/bugs.mjs --out <folder> [--only B1,B4] [--offset 100]
//
// Each says `there: true` when the bug shows. BUGS.md in the project's folder tells more about each.
import { mkdirSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { parseArgs } from 'node:util'
import { cast } from './cast.mjs'
import { until, wait } from './dice.mjs'
import { file } from './moves.mjs'

const box = async (g) => (await g.look()).draft
const type = async (g, text) => { await g.field.click(); await g.page.keyboard.type(text) }
const texts = async (g) => (await g.messages()).map((one) => one.text)
const settled = (g) => until(async () => (await g.messages()).every((one) => one.state === 'sent' && (one.event || !one.own)), 30_000)

const BUGS = {
  B1: {
    words: 'A half-written message is gone after a look into another chat',
    async run({ ann: g, pair, second }) {
      await g.enter(pair); await wait(500)
      await g.enter(second); await wait(500)
      await g.enter(pair)
      await type(g, 'half a thought')
      await wait(1200)
      await g.enter(second); await wait(800)
      await g.enter(pair); await wait(1500)
      const back = await box(g)
      await g.reload(); await until(async () => (await g.look()).heading === 'home'); await g.enter(pair); await wait(800)
      const later = await box(g)
      await g.field.fill('')
      return { there: back !== 'half a thought', seen: { back, afterStartingAgain: later } }
    },
  },
  B2: {
    words: 'A message that was sent long ago stands in the text box again, ready to be sent a second time',
    async run({ ann: g, pair, second }) {
      await g.enter(pair)
      await type(g, 'See you at nine')
      await wait(1000)
      // The app starts again and finds the draft, as it should.
      await g.reload(); await until(async () => (await g.look()).heading === 'home')
      await g.enter(pair); await until(async () => (await box(g)) === 'See you at nine')
      await g.button('Send').click(); await wait(1500)
      const empty = await box(g)
      await g.enter(second); await wait(500)
      await g.enter(pair); await wait(1200)
      const back = await box(g)
      await g.field.fill('')
      return { there: empty === '' && back === 'See you at nine', seen: { rightAfterSending: empty, afterAnotherChat: back } }
    },
  },
  B3: {
    words: '“Reply” while another message is being changed: the old text stays in the box and goes out as the answer',
    async run({ ann: g, pair }) {
      await g.enter(pair)
      await g.move('say', { room: pair, text: 'My address is 12 Mill Lane' }); await settled(g)
      await type(g, 'half a thought')
      const one = (await g.messages()).findLast((message) => message.text === 'My address is 12 Mill Lane')
      await g.menu(one.event, 'Edit'); await wait(150)
      await g.menu(one.event, 'Reply'); await wait(150)
      const during = await box(g)
      await g.page.keyboard.press('Escape'); await wait(150)
      const left = await box(g)
      await g.field.fill('')
      return { there: during !== 'half a thought', seen: { inTheBoxOfTheAnswer: during, leftAfterwards: left } }
    },
  },
  B4: {
    words: 'Changing one message, then picking “Edit” on another one, throws away what was half written',
    async run({ ann: g, pair }) {
      await g.enter(pair)
      for (const text of ['first line', 'second line']) await g.move('say', { room: pair, text }); await settled(g)
      const list = await g.messages()
      await type(g, 'half a thought')
      await g.menu(list.findLast((one) => one.text === 'first line').event, 'Edit'); await wait(150)
      await g.menu(list.findLast((one) => one.text === 'second line').event, 'Edit'); await wait(150)
      await g.page.keyboard.press('Escape'); await wait(150)
      const left = await box(g)
      await g.field.fill('')
      return { there: left !== 'half a thought', seen: { left } }
    },
  },
  B5: {
    words: 'Enter pressed twice in the window for a photo sends the photo twice',
    async run({ ann: g, pair }, c) {
      await g.enter(pair)
      await g.page.getByTestId('files').setInputFiles(file(c, 'photo', 'twice1'))
      const caption = g.page.getByRole('dialog').getByLabel('Caption')
      await caption.fill('only once please')
      await caption.press('Enter')
      await caption.press('Enter').catch(() => {})
      await wait(6000); await settled(g)
      const times = (await texts(g)).filter((text) => text === 'only once please').length
      return { there: times > 1, seen: { times } }
    },
  },
  B6: {
    words: 'Several files, one too big: the first ones go out, and pressing “Send” again sends them again',
    async run({ ann: g, pair }, c) {
      await g.enter(pair)
      await g.page.getByTestId('files').setInputFiles([file(c, 'text', 'small1'), file(c, 'huge', 'large1')])
      const send = g.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true })
      await send.click()
      await until(async () => (await g.look()).toasts.some((one) => one.error), 40_000)
      const toast = (await g.look()).toasts.map((one) => one.text)
      await wait(500); await send.click()
      await wait(9000); await g.tidy(); await settled(g)
      const times = (await g.messages()).filter((one) => one.file?.includes('small1')).length
      return { there: times > 1, seen: { times, toast } }
    },
  },
  B7: {
    words: 'Opened without a connection, the app asks to make a new recovery key instead of showing the chats',
    async run({ ben: g }) {
      const before = (await g.look()).heading
      g.engine.line.set('cut')
      await wait(1000)
      await g.crash(500)
      await wait(12_000)
      const offline = (await g.look()).heading
      await g.shot(join(out, 'shots', 'B7-offline.png'))
      g.engine.line.set('good')
      await wait(25_000)
      const online = (await g.look()).heading
      await g.reload()
      await until(async () => (await g.look()).heading === 'home')
      return { there: offline !== 'home', seen: { before, offline, connectedAgain: online, openedAgain: (await g.look()).heading } }
    },
  },
}

const { values: options } = parseArgs({ options: { out: { type: 'string' }, only: { type: 'string' }, offset: { type: 'string', default: '0' } } })
const out = resolve(options.out)
mkdirSync(join(out, 'shots'), { recursive: true })
const c = await cast(out, { offset: Number(options.offset), seed: 'bugs' })
const move = (g) => (name, args) => c.move(g, name, args)
const ann = (await c.add('ann', ['desktop'])).gadgets[0]
const ben = (await c.add('ben', ['phone'])).gadgets[0]
const cleo = (await c.add('cleo', ['desktop'])).gadgets[0]
for (const g of [ann, ben, cleo]) g.move = move(g)
const pair = await c.together(ann.owner, [ben.owner])
const second = await c.together(ann.owner, [cleo.owner])
const group = await c.together(ann.owner, [ben.owner, cleo.owner], 'Three of us')
const cast_ = { ann, ben, cleo, pair, second, group }
const results = {}
for (const [id, bug] of Object.entries(BUGS)) {
  if (options.only && !options.only.split(',').includes(id)) continue
  let result
  try { result = await bug.run(cast_, c) } catch (error) { result = { there: null, seen: error.message.split('\n').slice(0, 3).join(' | ') } }
  await ann.shot(join(out, 'shots', `${id}.png`))
  results[id] = { words: bug.words, ...result }
  console.log(`${id} ${result.there === null ? 'couldn’t be tried' : result.there ? 'STILL THERE' : 'not there'}  ${bug.words}\n     ${JSON.stringify(result.seen)}`)
  for (const g of [ann, ben, cleo]) await g.tidy().catch(() => {})
}
writeFileSync(join(out, 'bugs.json'), JSON.stringify(results, null, 1))
await c.close()
process.exit(0)
