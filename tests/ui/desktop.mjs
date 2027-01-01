// What only the app in its own window on Linux does: the number of unread messages in the taskbar, and a key
// storage that doesn't have the key of what is here. Run it with a screen, like `xvfb-run`, and NACRE_APP as
// the app built with the feature `test-driver`, under `dbus-run-session`.
import { execFileSync, spawn, spawnSync } from 'node:child_process'
import { existsSync, mkdtempSync, renameSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'

const home = mkdtempSync(join(tmpdir(), 'nacre-desktop-'))
const secret = join(home, 'secret')
const wait = (ms) => new Promise((done) => setTimeout(done, ms))
let app, line, last = 0
const answers = new Map()
const server = createServer((socket) => {
  line = socket
  socket.on('error', () => {})
  createInterface({ input: socket }).on('line', (text) => {
    const { id, ok, error } = JSON.parse(text)
    answers.get(id)?.(error ? `Error: ${error}` : ok)
  })
})
await new Promise((done) => server.listen(0, '127.0.0.1', done))

async function start(key = { NACRE_TEST_SECRET_FILE: secret }) {
  line = null
  app = spawn(process.env.NACRE_APP, [], { env: { ...process.env, HOME: home, XDG_DATA_HOME: join(home, 'data'), ...key, NACRE_TEST_DRIVER: `127.0.0.1:${server.address().port}` }, stdio: 'inherit' })
  await until(() => line, 'the app connects')
}
async function stop() {
  const over = new Promise((done) => app.once('exit', done))
  app.kill()
  await over
}
const page = (script) => Promise.race([
  new Promise((done) => {
    answers.set(++last, done)
    line.write(`${JSON.stringify({ id: last, script })}\n`)
  }),
  wait(3000),
])
async function until(look, what) {
  for (const end = Date.now() + 40_000; Date.now() < end; await wait(200)) if (await look()) return console.log(`ok   ${what}`)
  console.log(`FAIL ${what}`)
  if (line) console.log(await page('document.body.innerText'))
  app.kill('SIGKILL')
  process.exit(1)
}
const says = (words) => until(async () => String(await page('document.body.innerText')).includes(words), `“${words}”`)
const press = (words) => page(`[...document.querySelectorAll('button')].find((one) => one.textContent.trim() === ${JSON.stringify(words)}).click()`)
const titles = () => execFileSync('sh', ['-c', 'for one in $(xwininfo -root -tree | grep -o "0x[0-9a-f]*" | sort -u); do xprop -id $one _NET_WM_NAME 2> /dev/null; done; true']).toString()

// No key storage: it says so once, and doesn't ask again by itself.
const config = join(home, 'bus.conf')
writeFileSync(config, `<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig><type>session</type><listen>unix:path=${join(home, 'bus')}</listen><policy context="default"><allow send_destination="*" eavesdrop="true"/><allow eavesdrop="true"/><allow own="*"/></policy></busconfig>`)
const bus = spawn('dbus-daemon', ['--nofork', `--config-file=${config}`], { stdio: 'inherit' })
await until(() => existsSync(join(home, 'bus')), 'a bus that knows nobody')
await start({ DBUS_SESSION_BUS_ADDRESS: `unix:path=${join(home, 'bus')}` })
await says('and there is none here')
await page('document.querySelector("main").dataset.same = "yes"')
await wait(6000)
await until(async () => (await page('document.querySelector("main").dataset.same')) === 'yes', 'nothing moves until somebody presses “Try again”')
await stop()
bus.kill()

await start()
await says('I already have an account')
await until(() => existsSync(join(home, 'data/io.github.orion2809.nacre/engine/vault.json')), 'the app keeps something here')
await page(`window.__TAURI_INTERNALS__.invoke('show_unread', { count: 3 })`)
await until(() => titles().includes('"(3) Nacre"'), 'the taskbar shows the number of unread messages')
await page(`window.__TAURI_INTERNALS__.invoke('show_unread', { count: 0 })`)
await until(() => !titles().includes('(3)'), 'and takes it away again')
// A screenshot that was copied. The web view tells the page that something is pasted, and not what.
const dot = join(home, 'dot.png')
writeFileSync(dot, Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==', 'base64'))
const copied = spawn('xclip', ['-selection', 'clipboard', '-t', 'image/png', '-i', dot, '-quiet'], { stdio: 'ignore' })
await wait(500)
await page(`window.pasted = []; const box = document.createElement('textarea'); box.id = 'paste-here'; box.style.cssText = 'position:fixed;inset:0;z-index:99'; document.body.append(box); box.addEventListener('paste', ({ clipboardData }) => window.pasted.push([clipboardData.files.length, clipboardData.getData('text/plain')])); box.focus()`)
execFileSync('xdotool', ['search', '--onlyvisible', '--name', '^Nacre$', 'windowfocus', 'key', 'ctrl+v'])
await until(() => page('window.pasted.length'), 'the page hears that somebody pastes')
console.log(`     what the web view says of it: ${await page('JSON.stringify(window.pasted)')}`)
await until(async () => (await page(`window.__TAURI_INTERNALS__.invoke('pasted_picture').then((bytes) => String.fromCharCode(...new Uint8Array(bytes).slice(1, 4)))`)) === 'PNG', 'the app hands over a picture that was copied')
await page(`document.getElementById('paste-here').remove()`)
copied.kill()
await page('window.stays = 1')
execFileSync('xdotool', ['search', '--onlyvisible', '--name', '^Nacre$', 'windowfocus', 'key', 'F5'])
await wait(1500)
await until(async () => (await page('window.stays')) === 1, 'F5 doesn’t start the page again')
// The system ends the page when the memory runs out.
await wait(1000)
// In its sandbox it's the child of a child.
const all = execFileSync('ps', ['-eo', 'pid=,ppid=,args='], { encoding: 'utf8' }).trim().split('\n').map((line) => line.trim().split(/\s+/))
const family = [String(app.pid)]
for (const id of family) family.push(...all.filter(([, parent]) => parent === id).map(([one]) => one))
const pages = all.filter(([id, , program]) => family.includes(id) && program.endsWith('/WebKitWebProcess')).map(([id]) => Number(id))
if (!pages.length) throw new Error('There’s no process of the page')
const canShut = spawnSync('bwrap', '--ro-bind / / --proc /proc --dev /dev --unshare-pid --unshare-uts --unshare-net true'.split(' ')).status === 0
const isShut = all.every(([id, parent]) => !pages.includes(Number(id)) || parent !== String(app.pid))
if (canShut !== isShut) throw new Error(`The page ${isShut ? 'runs' : 'doesn’t run'} in a sandbox`)
console.log(`ok   the page runs ${isShut ? 'in a sandbox' : 'without a sandbox, because this system has none'}`)
pages.forEach((id) => process.kill(id, 'SIGKILL'))
await until(async () => (await page('String(window.stays) + document.body.innerText'))?.startsWith?.('undefined'), 'a page that is gone comes back by itself')
await says('I already have an account')
await stop()

renameSync(secret, `${secret}.elsewhere`)
await start()
await says('Your chats are still here')
if (existsSync(secret)) throw new Error('It made a new key for what it can’t open')
await press('Try again')
await wait(1000)
await says('Your chats are still here')
renameSync(`${secret}.elsewhere`, secret)
await press('Try again')
await says('I already have an account')
await stop()

// Also with a passcode: the new key can't tell whether it's wrong or the files are damaged.
await start()
await says('I already have an account')
const locked = await page(`window.__TAURI_INTERNALS__.invoke('engine', { command: 'app.set_passcode', args: { passcode: '1234567' } }).then(() => 'set', (error) => JSON.stringify(error))`)
console.log(`     a passcode: ${locked}`)
await stop()

rmSync(secret)
await start()
await says('Your chats are still here')
await press('Clear this device')
await wait(700)
await press('Clear')
// Somebody was signed in here before, so it begins with that.
await says('Welcome back.')
await stop()
rmSync(home, { recursive: true, force: true })
console.log('All of it works')
process.exit(0)
