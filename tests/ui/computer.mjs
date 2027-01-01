// The real app on a Mac: what only the system shows. NACRE_APP is Nacre.app, built with the feature `test-driver`.
import { execFileSync, spawn } from 'node:child_process'
import { existsSync, readdirSync, readFileSync } from 'node:fs'
import { createServer } from 'node:net'
import { homedir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
const wait = (ms) => new Promise((done) => setTimeout(done, ms)), ID = 'io.github.orion2809.nacre'
let app, line, last = 0
const answers = new Map()
const server = createServer((socket) => { line = socket; socket.on('error', () => {}); createInterface({ input: socket }).on('line', (text) => { const { id, ok, error } = JSON.parse(text); answers.get(id)?.(error ? `Error: ${error}` : ok) }) })
await new Promise((done) => server.listen(0, '127.0.0.1', done))
const page = (script) => Promise.race([new Promise((done) => { answers.set(++last, done); line?.write(`${JSON.stringify({ id: last, script })}\n`) }), wait(5000)])
const until = async (look, ms = 40_000) => { for (const end = Date.now() + ms; Date.now() < end; await wait(250)) { const found = await look(); if (found) return found } return null }
const osa = (...lines) => { try { return execFileSync('osascript', lines.flatMap((one) => ['-e', one]), { timeout: 15_000, stdio: ['ignore', 'pipe', 'pipe'] }).toString().trim() } catch (error) { return `! ${String(error.stderr ?? error).trim().slice(0, 200)}` } }
const own = `first process whose bundle identifier is "${ID}"`
const shot = (name) => { try { execFileSync('screencapture', ['-x', '/tmp/shot.png']); execFileSync('sips', ['-Z', '900', '-s', 'format', 'jpeg', '-s', 'formatOptions', '45', '/tmp/shot.png', '--out', '/tmp/shot.jpg']); const all = readFileSync('/tmp/shot.jpg').toString('base64'); console.log(`PICTURE ${name} ${all}`) } catch (error) { console.log(`no picture ${name}: ${String(error).slice(0, 200)}`) } }
const say = (what, seen) => console.log(`${what}: ${JSON.stringify(seen)}`)
const alive = () => app.exitCode === null && app.signalCode === null
async function start() {
  line = null
  const folder = join(process.env.NACRE_APP, 'Contents/MacOS')
  app = spawn(join(folder, readdirSync(folder)[0]), [], { env: { ...process.env, NACRE_TEST_DRIVER: `127.0.0.1:${server.address().port}` }, stdio: 'inherit' })
  say('connects', Boolean(await until(() => line))); say('page', String(await until(async () => await page('document.body.innerText'))).replace(/\s+/g, ' ').slice(0, 120))
}
const shows = () => osa(`tell application "System Events" to tell (${own}) to get {position, size} of windows`), front = () => osa('tell application "System Events" to get bundle identifier of first process whose frontmost is true')
const notify = (title) => page(`window.__TAURI_INTERNALS__.invoke('plugin:notification|notify', { options: { title: ${JSON.stringify(title)}, body: 'Somebody wrote' } }).then(() => 'sent', (error) => String(error))`)
const banners = () => osa('tell application "System Events" to tell process "NotificationCenter" to get {count of windows, name of windows}')
await start(); osa(`tell application id "${ID}" to activate`); await wait(1500)
say('front', front()); say('window', shows()); say('banners before', banners())
say('notify in front', await notify('In front')); await wait(2000); say('banners in front', banners()); shot('front')
await wait(6000)
say('close', osa(`tell application "System Events" to tell (${own}) to click (first button of window 1 whose subrole is "AXCloseButton")`)); await wait(1500); say('window after closing', shows()); say('goes on', alive())
say('notify without a window', await notify('No window')); await wait(2000); say('banners without a window', banners()); shot('hidden')
say('press', osa('tell application "System Events" to tell process "NotificationCenter" to click window 1')); await wait(2500); say('window after the press', shows()); shot('pressed')
say('in a call', await page(`window.__TAURI_INTERNALS__.invoke('in_call', { on: true, holds: true, asked: false }).then(() => 'noted', String)`))
say('quit', osa(`tell application id "${ID}" to quit`)); await wait(1500); say('still there', alive())
await page(`window.__TAURI_INTERNALS__.invoke('in_call', { on: false, holds: false, asked: false })`); say('quit', osa(`tell application id "${ID}" to quit`)); say('ended', Boolean(await until(() => !alive(), 8000)))
const file = join(homedir(), 'Library/Application Support', ID, 'window.json'); say('place', existsSync(file) ? readFileSync(file).toString() : null)
if (alive()) app.kill('SIGKILL'); process.exit(0)
