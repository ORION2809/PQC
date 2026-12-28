// Test users who think. Whoever plays one looks at the screen and says what to press.
//
//     node tests/users/live.mjs --out <folder> --people asha,ravi,lena [--offset 300]      keeps running
//     node tests/users/hand.mjs <port> <device> see | tap <name> | type <text> | …         one step
import { mkdirSync } from 'node:fs'
import http from 'node:http'
import { join, resolve } from 'node:path'
import { parseArgs } from 'node:util'
import { cast } from './cast.mjs'
import { wait } from './dice.mjs'

const { values: options } = parseArgs({ options: { out: { type: 'string' }, people: { type: 'string', default: 'asha,ravi,lena' }, offset: { type: 'string', default: '300' }, port: { type: 'string', default: '9300' }, fresh: { type: 'string', default: '' } } })
const out = resolve(options.out)
mkdirSync(join(out, 'shots'), { recursive: true })
const c = await cast(out, { offset: Number(options.offset), seed: 'live' })
for (const id of options.people.split(',').filter(Boolean)) await c.register(id)
// These haven't got an account yet and see the very first screen.
for (const id of options.fresh.split(',').filter(Boolean)) await c.blank(id)
const devices = () => Object.fromEntries(Object.values(c.people).flatMap((one) => one.gadgets).map((g) => [g.name, g]))

let picture = 0
async function see(g) {
  const path = join(out, 'shots', `${String(++picture).padStart(4, '0')}-${g.name}.png`)
  await g.shot(path)
  const { waiting, online } = await g.look()
  const tree = await g.page.locator('body').ariaSnapshot()
  return `picture: ${path}\nconnection: ${g.engine.line.mode}, app says ${online}\n${waiting.length ? `still waiting for: ${waiting.map((one) => `${one.command} ${one.ms} ms`)}\n` : ''}${tree.slice(0, 9000)}`
}
const DO = {
  see,
  /** By its name, whatever it is: a button, a menu entry, a line of a list, a text. `name@2` is the second one. */
  async tap(g, what, button) {
    const [, name, nth] = /^(.*?)(?:@(\d+))?$/.exec(what)
    const { page } = g
    for (const one of [page.getByRole('button', { name, exact: true }), page.getByRole('menuitem', { name, exact: true }), page.getByRole('radio', { name }), page.getByRole('tab', { name }), page.getByRole('switch', { name }), page.getByRole('button', { name }), page.getByLabel(name), page.getByText(name)]) {
      const count = await one.count()
      if (!count) continue
      await (nth ? one.nth(Number(nth) - 1) : count > 1 ? one.last() : one).click({ timeout: 5000, button })
      return `tapped${count > 1 && !nth ? ` (there were ${count}, this was the last)` : ''}`
    }
    return 'nothing here has that name'
  },
  hold: (g, what) => DO.tap(g, what, 'right'),
  async type(g, text) { await g.page.keyboard.type(text, { delay: 15 }); return 'typed' },
  async fill(g, what) { const [name, ...text] = what.split('='); await g.page.getByLabel(name, { exact: true }).first().fill(text.join('=')); return 'filled' },
  async key(g, name) { await g.page.keyboard.press(name); return 'pressed' },
  async file(g, path) { await g.page.locator('input[type=file]').first().setInputFiles(path.split(',')); return 'picked' },
  async wait(g, ms) { await wait(Number(ms)); return 'waited' },
  /** good, cut, slow, lossy, hang, moved */
  async line(g, mode) { g.engine.line.set(mode); return `the connection is ${mode} now` },
  async reopen(g) { await g.crash(500); return 'the app was closed by the system and opened again' },
  /** What someone who runs the server would tell them. */
  async address(g) { return g.engine.line.url },
  async key_of(g) { return g.owner.key ?? 'none' },
}
http.createServer((request, answer) => {
  const parts = []
  request.on('data', (part) => parts.push(part))
  request.on('end', async () => {
    const { who, what, arg } = JSON.parse(Buffer.concat(parts))
    const g = devices()[who]
    const text = !g ? `Devices: ${Object.keys(devices()).join(', ')}` : !DO[what] ? `You can: ${Object.keys(DO).join(', ')}` : await DO[what](g, arg).catch((error) => `It didn’t work: ${error.message.split('\n').slice(0, 6).join(' | ')}`)
    answer.end(text)
  })
}).listen(Number(options.port), '127.0.0.1', () => console.log(`ready: ${Object.keys(devices()).join(', ')}`))
process.on('SIGTERM', async () => { await c.close(); process.exit(0) })
