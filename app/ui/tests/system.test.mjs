import assert from 'node:assert/strict'
import { registerHooks } from 'node:module'
import { test } from 'node:test'

// The sources name each other without an ending, as the build expects it.
registerHooks({ resolve: (name, from, next) => next(/^\.\.?\/[^.]*$/.test(name) && from.parentURL?.includes('/src/') ? `${name}.ts` : name, from) })

/** The app on another system. Each asks what it is when it starts. */
async function on(userAgent, maxTouchPoints = 0, takes = true, saves = 7) {
  const asked = []
  const define = (name, value) => Object.defineProperty(globalThis, name, { value, configurable: true, writable: true })
  define('window', globalThis)
  define('location', { search: '' })
  define('addEventListener', () => {})
  const copied = []
  define('navigator', { userAgent, maxTouchPoints, clipboard: { writeText: async (text) => void copied.push(text) } })
  define('__TAURI_INTERNALS__', {
    metadata: { currentWindow: { label: 'main' }, currentWebview: { label: 'main', windowLabel: 'main' } },
    transformCallback: () => 1,
    invoke: async (command, args) => {
      if (command !== 'plugin:event|listen') asked.push([command, args])
      return command === 'save_begin' ? saves : command !== 'copy_secret' || takes
    },
  })
  return { asked, copied, commands: () => asked.map(([command]) => command), ...(await import(`../src/system.ts?${encodeURIComponent(userAgent + maxTouchPoints)}`)) }
}
const [WINDOWS, MAC, LINUX, IPHONE] = ['Windows NT 10.0; Win64; x64', 'Macintosh; Intel Mac OS X 10_15_7', 'X11; Linux x86_64', 'iPhone; CPU iPhone OS 18_0 like Mac OS X']

test('The shell asks where a file goes, and gets it in parts', async () => {
  for (const system of [WINDOWS, MAC, LINUX, IPHONE]) {
    const { saveFile, commands, asked } = await on(system)
    assert.ok(await saveFile('notes.exe', new Blob(['M'.repeat(2 ** 20), 'Z'])))
    assert.deepEqual(commands(), ['save_begin', 'save_part', 'save_part', 'save_end'])
    assert.deepEqual([asked[0][1], asked[1][1].length, asked[2][1], asked[3][1]], [{ name: 'notes.exe', secret: false }, 2 ** 20, new Uint8Array([90]), { number: 7 }])
  }
  const { saveFile, commands } = await on(LINUX, 0, true, null)
  assert.equal(await saveFile('notes.txt', new Blob(['hello'])), false)
  assert.deepEqual(commands(), ['save_begin'])
})

test('The system is told not to keep the recovery key, and the key is copied all the same if it can’t be', async () => {
  for (const system of [WINDOWS, MAC, IPHONE, LINUX]) {
    const { copySecret, asked, copied } = await on(system)
    await copySecret('EsTc')
    assert.deepEqual([asked, copied], [[['copy_secret', { text: 'EsTc' }]], []])
  }
  const old = await on(WINDOWS, 0, false)
  await old.copySecret('EsTc')
  assert.deepEqual(old.copied, ['EsTc'])
})

test('Windows and a Mac can be asked to keep the window out of pictures', async () => {
  for (const system of [WINDOWS, MAC]) {
    const { asked, shieldScreenHere } = await on(system)
    shieldScreenHere(true)
    await new Promise((done) => setTimeout(done, 50))
    assert.deepEqual(asked, [['plugin:window|set_content_protected', { label: 'main', value: true }]])
  }
  for (const [system, fingers] of [[LINUX, 0], [IPHONE, 5], [MAC, 5]]) assert.equal((await on(system, fingers)).shieldScreenHere, undefined)
})

test('A copied recovery key goes when somebody comes back, whatever the app shows then', async () => {
  const { clearOnReturn, copied } = await on(LINUX, 1)
  let heard = []
  globalThis.addEventListener = (name, work) => heard.push([name, work])
  globalThis.removeEventListener = (name, work) => { heard = heard.filter((one) => one[0] !== name || one[1] !== work) }
  let here = true
  Object.defineProperty(globalThis, 'document', { value: { hasFocus: () => here }, configurable: true })
  const happens = async (name) => {
    for (const [at, work] of heard) if (at === name) work()
    await new Promise((done) => setTimeout(done))
  }
  clearOnReturn()
  await happens('click')
  assert.deepEqual(copied, [])
  here = false
  await happens('blur')
  here = true
  await happens('focus')
  assert.deepEqual(copied, [''])
  assert.equal(heard.length, 0)
  // The app locked behind another window, so nobody was here when it began.
  here = false
  clearOnReturn()
  here = true
  await happens('focus')
  assert.deepEqual(copied, ['', ''])
})
