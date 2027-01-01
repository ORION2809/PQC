// The end-to-end test: real interface, real engine, real Synapse and LiveKit.
//
//     node tests/ui/e2e.mjs [folder for the evidence]
//
// Three people and a second device go through every item of docs/FEATURES.md
// that has something to see. Each step says which items it proves.
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { passing } from '../passing.mjs'
import { film, share } from './camera.mjs'
import { adb as askPhone, device, phoneAway, phoneThere } from './device.mjs'
import { DESKTOP, person, PHONE, SERVER } from './person.mjs'
import { listenIn, speakAs, switchOn, takeAway, newestRoom, ticket } from './outsider.mjs'
import { ALGORITHM, proxy } from './proxy.mjs'

// `ONLY=P3,C7 node …` runs the first steps and those for these items.
const only = process.env.ONLY?.split(',')
const out = process.argv[2] ?? mkdtempSync(join(tmpdir(), 'nacre-e2e-'))
mkdirSync(out, { recursive: true })
process.env.NACRE_WINDOW_CAMERA = film(join(tmpdir(), `nacre-camera-${process.pid}.y4m`))
const id = Date.now().toString(36)
const DOMAIN = process.env.NACRE_TEST_DOMAIN ?? 'pqc.localhost'
/** Synapse and the ticket service behind one address, as on a real server. */
const FRONT = process.env.NACRE_TEST_FRONT ?? 'http://127.0.0.1:8018'
const PASS = 'a long pass phrase'
const address = (name) => `@${name}${id}:${DOMAIN}`

/** Freezes the media server, and wakes it. NACRE_TEST_LIVEKIT_SIGNAL is a command that does it elsewhere. */
const signal = (name) => {
  const [command, ...rest] = (process.env.NACRE_TEST_LIVEKIT_SIGNAL ?? '').split(' ').filter(Boolean)
  if (command) return execFileSync(command, [...rest, name])
  process.kill(Number(process.env.NACRE_TEST_LIVEKIT_PID), `SIG${name}`)
}

const phone = process.env.NACRE_PHONE
/** On a server that we only know from the outside, nobody can freeze or spy on the media server. */
const outside = process.env.NACRE_TEST_OUTSIDE
const results = []
let meddler
const people = {}
/** A server with its rules on lets a password alone do nothing. Only the one of these tests plays along. */
function isRefused({ errcode }) {
  const refused = errcode === 'M_NACRE_NOT_APPROVED'
  check(!process.env.NACRE_TEST_REAL_SERVER || refused, 'the server did it for somebody who has only the password')
  return refused
}
async function step(items, name, work) {
  // WebKit on Linux comes without calls.
  if (process.env.NACRE_PHONE === 'desktop' && /call|screen'|media room|Sharing/i.test(name) && items.some((item) => /^[VP]/.test(item)) && !/removed/.test(name)) return
  if (outside && /without a key|stops answering/.test(name)) return console.log('not here', name)
  if (only && !only.some((item) => items.includes(item)) && !/create accounts|chat starts|third person/.test(name)) return
  // On a phone each failure takes a minute. After this many the rest would say nothing new.
  // Without accounts nothing else can work.
  if (phone && (results[0]?.passed === false || results.filter((one) => !one.passed).length >= 8)) return console.log('not tried', name)
  const start = Date.now()
  let error
  try {
    await work()
    // The server here is honest, so nobody may be told that something is missing.
    for (const [who, one] of Object.entries(people)) {
      const told = await one.page?.getByTestId('missing').count().catch(() => 0)
      check(!told, `${who} is told that something is missing`)
    }
  } catch (problem) {
    error = problem.message.replace(/\u001b\[\d+m/g, '').split('\n').filter(Boolean).slice(0, 14).join(' | ').slice(0, 1200)
    if (phone === 'android') phoneThere()
    // Before the pictures: when the phone itself hangs, taking one can bring the emulator down.
    if (phone === 'android') for (const ask of ['uptime', 'top -b -n 1 -m 12', 'dumpsys window | grep -E "mCurrentFocus|mDreaming|mAwake"', 'dumpsys activity lastanr | head -40']) {
      try { console.log(execFileSync('adb', ['shell', ask], { timeout: 15_000 }).toString().replace(/^/gm, '     > ')) } catch (problem) { console.log(`     > ${ask}: ${problem.message}`) }
    }
    if (phone === 'ios') try { console.log(people.tomas.app.look().replace(/^/gm, '     > ')) } catch (problem) { console.log(`     > ${problem.message}`) }
    // What the engines said in the minutes before, the phone's and everyone else's.
    if (phone) for (const [whose, log] of [['phone', 'logcat-live.txt'], ['others', process.env.NACRE_BRIDGE_LOG]]) {
      try {
        const lines = readFileSync(log, 'utf8').replace(/\u001b\[\d+m/g, '').split('\n').filter((line) => / (WARN|ERROR) (nacre|matrix)/.test(line) && !/token|eyJ/i.test(line))
        console.log(lines.slice(-20).map((line) => `     ${whose}: ${line.slice(0, 260)}`).join('\n'))
      } catch {}
    }
    for (const [who, one] of Object.entries(people)) await one.shot(join(out, `failed-${results.length + 1}-${who}.png`)).catch(() => {})
    if (phone) {
      const said = await people.tomas.app.report().catch((problem) => ({ problem: String(problem) }))
      console.log(JSON.stringify(said, null, 1).replace(/^/gm, '     | '))
    }
    // What the others see, since the pictures aren't always at hand.
    for (const [who, one] of Object.entries(people)) {
      if (phone && who === 'tomas') continue
      const words = await one.page.evaluate(() => document.body.innerText.replace(/\s+/g, ' ').slice(-400) + ' BOXES ' + [...document.querySelectorAll('textarea')].map((box) => box.value.slice(-200)).join(' | ')).catch((problem) => String(problem))
      console.log(`     ${who}: ${words}`)
    }
    // A call, a dialog, a chat or a meddling server would make every later step fail as well.
    if (meddler) meddler.mode = 'off'
    for (const one of Object.values(people)) {
      for (const name of ['Leave the call', 'Close']) await one.button(name).count().then((open) => open && Promise.race([one.button(name).last().click(), wait(3000)])).catch(() => {})
    }
    await people.olaf?.button('Back to chats').click({ timeout: 3000 }).catch(() => {})
  }
  results.push({ items: items.filter((item) => !['FORGE', 'SEEN'].includes(item)), name, passed: !error, seconds: +((Date.now() - start) / 1000).toFixed(1), error })
  console.log(error ? 'FAIL' : 'ok  ', items.join(' '), name, error ? `\n     ${error}` : '')
}
const check = (truth, words) => { if (!truth) throw new Error(words) }
const unfair = new Map()
/** Takes the picture, and looks for what people with a screen reader or weak eyes would miss. */
const picture = async (who, name) => {
  await people[who].shot(join(out, `${name}.png`))
  if (phone && who === 'tomas') return
  // Not what is still fading in: its colors aren't there yet.
  await people[who].page.evaluate(() => Promise.race([Promise.allSettled(document.getAnimations().filter((one) => Number.isFinite(one.effect?.getComputedTiming().endTime)).map((one) => one.finished)), new Promise((done) => setTimeout(done, 1500))]))
  const found = await people[who].page.evaluate(async (code) => {
    window.axe ?? (0, eval)(code)
    const { violations } = await window.axe.run(document, { resultTypes: ['violations'] })
    return violations.map((one) => [one.id, one.nodes.map((node) => `${node.target.join(' ')}: ${[...node.any, ...node.all, ...node.none][0]?.message}`)])
  }, AXE)
  for (const [rule, nodes] of found) for (const node of nodes) unfair.set(`${rule} ${node}`, name)
}
const wait = (ms) => new Promise((done) => setTimeout(done, ms))
/** GitHub’s Macs are slow with a simulator and four more people on them. */
const SLOW = phone === 'ios' ? 3 : 1
/** Try until it holds, for what arrives over the network. */
async function until(test, words, ms = 20_000) {
  for (const end = Date.now() + ms * SLOW - phoneAway; Date.now() < end + phoneAway; await wait(250)) if (await test()) return
  throw new Error(words)
}

const AXE = readFileSync(new URL('../../app/ui/node_modules/axe-core/axe.min.js', import.meta.url), 'utf8')
const scratch = passing('nacre-files')
const file = (name) => join(scratch, name)
// Two gradients, made for this test.
for (const name of ['pier.jpg', 'clip.webm', 'clip.mp4']) copyFileSync(new URL(`media/${name}`, import.meta.url), file(name))
writeFileSync(file('list.txt'), 'rope\npaint\nsandpaper\n')

const mira = (people.mira = await person(`mira${id}`, DESKTOP))
// Tomás has the phone: a window of that size, or the app on an emulator.
process.env.NACRE_ASKS = 'yes'
const tomas = (people.tomas = await (phone ? device(phone, FRONT) : person(`tomas${id}`, PHONE)))
const [M, T] = [mira.page, tomas.page]
const settings = async (one, page) => {
  await one.button('Settings').last().click()
  if (page) await turn(one, page)
}
const turn = async (one, page) => {
  await one.page.locator('.settings .row', { hasText: page }).first().click()
  // What stands at the same place on that page doesn't hear a second press right after the first.
  await wait(400)
}
const close = (one) => one.page.getByRole('dialog').getByRole('button', { name: 'Close', exact: true }).last().click()
const menu = async (one, text, entry) => {
  await one.page.locator('.bubble', { hasText: text }).last().click({ button: 'right' })
  await one.page.getByRole('menuitem', { name: entry }).click()
}
const invite = async (one, who, name) => {
  await one.button('New chat').first().click()
  await one.page.getByLabel('Find people').fill(address(who))
  await one.page.locator('.person', { hasText: address(who) }).click()
  // Until they accept, their address stands there.
  const title = (words) => one.page.locator('.conversation-title', { hasText: words })
  await title(name).or(title(`${who}${id}`)).first().waitFor()
}
let key

await step(['A1', 'A2', 'U1'], 'Two people create accounts and prove they kept their recovery key', async () => {
  await mira.button('Create account').waitFor()
  await picture('mira', '01-start-desktop')
  await picture('tomas', '01-start-phone')
  const keys = await Promise.all([mira.register(`mira${id}`, 'Mira Lindqvist', PASS), tomas.register(`tomas${id}`, 'Tomás Reyes', PASS)])
  key = keys[0]
  check(key.length > 40, 'the recovery key looks too short')
  if (phone === 'android') {
    // It says so for a few seconds. A busy emulator can take longer than that to answer.
    for (let tries = 1; ; tries++) {
      await tomas.button('Copy').click()
      if (await T.getByText('Copied. Other apps can read it').waitFor({ timeout: 10_000 }).then(() => true, () => false)) break
      check(tries < 4, 'the app doesn’t say that the key was copied')
    }
    // What is only on the clipboard isn't kept. The second press goes on.
    await tomas.button('I kept it').click()
    await T.getByText('So far it’s only on the clipboard').waitFor()
  }
  await M.getByRole('button', { name: 'I kept it' }).click()
  await M.getByLabel('Last group').fill('nope')
  await mira.button('Done').click()
  await M.getByText('That’s not the last group').waitFor()
  await mira.button('Show the key again').click()
  await Promise.all([mira.keepRecovery(key), tomas.keepRecovery(keys[1])])
})
await step(['U3'], 'Empty states say what to do', async () => {
  await M.getByText('Start your first chat').waitFor()
  await M.getByText('Pick a chat').waitFor()
})
// Android's question lies on top of the app as soon as there's a chat, so someone has to answer it while the next step runs.
let answered
await step(['C2', 'C3', 'C5'], 'A chat starts, the invitation is accepted, and the first message is there', async () => {
  answered = phone === 'android' ? tomas.app.allow('POST_NOTIFICATIONS') : null
  await invite(mira, 'tomas', 'Tomás')
  await mira.say('Hej Tomás! Did you find the boat?')
  await T.getByTestId('invite').waitFor()
  await picture('tomas', '02-invite')
  await tomas.button('Accept').click()
  await tomas.sees('Did you find the boat?')
  await T.getByRole('textbox', { name: 'Message', exact: true }).pressSequentially('Yes, down', { delay: 40 })
  await M.locator('.conversation-title .writing').waitFor()
  await tomas.say('Yes, down by the old pier 🚤')
  await mira.sees('old pier')
  await tomas.say('It needs paint, but the hull is dry. I can bring the trailer on Saturday if the weather holds.')
  await tomas.say('🎉')
  await mira.say('Saturday is good. I’ll ask Ines for the key.')
  await M.locator('.meta .read').first().waitFor()
})
if (phone === 'android') {
  await step(['U4'], 'Android asks whether the app may show notifications', async () => {
    check(await answered, 'the app never asked')
  })
}
await step(['C4'], 'Reply, react, edit, delete, copy', async () => {
  await menu(mira, 'needs paint', 'Reply')
  await mira.say('What color?')
  await T.locator('.quoted', { hasText: 'needs paint' }).waitFor()
  await M.locator('.bubble', { hasText: 'needs paint' }).first().click({ button: 'right' })
  await picture('mira', '03-menu')
  await M.getByRole('menuitem', { name: 'React with ❤️' }).click()
  await T.locator('.reactions button', { hasText: '❤️' }).waitFor()
  await menu(mira, 'What color?', 'Edit')
  await M.getByRole('textbox', { name: 'Message', exact: true }).fill('Which color?')
  await mira.button('Save').click()
  await tomas.sees('Which color?')
  await T.locator('.meta', { hasText: 'edited' }).waitFor()
  // Nothing that stands before a link turns it around.
  await mira.say('The map \u202ehttps://example.org/pier')
  const link = T.locator('.bubble a', { hasText: 'example.org' })
  await link.waitFor()
  const [start, end] = await link.evaluate((link) => [0, 23].map((at) => {
    const letter = new Range()
    letter.setStart(link.firstChild, at)
    letter.setEnd(link.firstChild, at + 1)
    return letter.getBoundingClientRect().left
  }))
  if (!(start < end)) throw new Error('the link reads from right to left')
  await mira.say('oops, wrong chat')
  await tomas.sees('oops, wrong chat')
  await menu(mira, 'oops', 'Delete for everyone')
  await mira.button('Delete').click()
  await T.locator('.bubble', { hasText: 'Message deleted' }).waitFor()
  await until(async () => (await T.getByText('oops, wrong chat').count()) === 0, 'the deleted text is still there')
  await menu(mira, 'Which color?', 'Copy text')
  await M.getByText('Copied').waitFor()
})
await step(['U2', 'U5'], 'The back button closes what lies on top, then the chat', async () => {
  const gone = (css) => T.locator(css).waitFor({ state: 'detached' })
  await T.locator('.bubble', { hasText: 'trailer' }).first().click({ button: 'right' })
  await T.locator('.menu').waitFor()
  await tomas.back()
  await gone('.menu')
  await tomas.button('Emoji').click()
  await T.locator('.emoji-picker').waitFor()
  await tomas.back()
  await gone('.emoji-picker')
  await T.locator('.conversation-title').click()
  await T.locator('.details-head').waitFor()
  await tomas.back()
  await gone('.details')
  await tomas.back()
  await T.locator('.home[data-open=false]').waitFor()
  // While the chat slides in, the page must not get another size.
  await T.evaluate(() => {
    const sizes = (window.sizes = new Set())
    const end = Date.now() + 8000
    const look = () => { sizes.add(`${innerWidth}×${innerHeight}`); if (Date.now() < end) requestAnimationFrame(look) }
    look()
  })
  await tomas.chat('Mira').click()
  await T.locator('.home[data-open=true]').waitFor()
  await wait(500)
  const sizes = await T.evaluate(() => [...window.sizes])
  check(sizes.length === 1, `the page changes its size while a chat opens: ${sizes.join(', ')}`)
})
if (phone === 'android') {
  await step(['U5'], 'On Android the bars and the keyboard cover nothing, and back leaves the app open', async () => {
    const adb = (...args) => askPhone(['shell', ...args]).toString()
    const size = () => T.evaluate(() => {
      const box = document.querySelector('.composer textarea').getBoundingClientRect()
      const style = (css, what) => parseFloat(getComputedStyle(document.querySelector(css))[what])
      return { height: innerHeight, scale: devicePixelRatio, x: box.x + box.width / 2, y: box.y + box.height / 2, bottom: box.bottom, top: style('.conversation > header', 'paddingTop'), below: style('.composer', 'paddingBottom') }
    })
    const before = await size()
    check(before.top > 24 && before.below > 16, `the page lies under the bars: ${JSON.stringify(before)}`)
    adb('settings', 'put', 'secure', 'show_ime_with_hard_keyboard', '1')
    adb('input', 'tap', String(Math.round(before.x * before.scale)), String(Math.round(before.y * before.scale)))
    let now
    await until(async () => (now = await size()).height < before.height - 150, 'the keyboard doesn’t make the page smaller').catch((error) => { throw new Error(`${error.message}: ${JSON.stringify({ before, now })}`) })
    check(now.bottom < now.height, `the keyboard covers the text box: ${JSON.stringify(now)}`)
    await picture('tomas', '03-keyboard')
    const asked = [...adb('dumpsys', 'input_method').matchAll(/imeOptions=0x([0-9a-f]+)/g)].map((one) => parseInt(one[1], 16))
    check(asked.some((options) => options & 0x01000000), `the keyboard may learn from what is written here: ${asked.map((one) => one.toString(16))}`)
    adb('input', 'text', 'typed')
    await until(async () => (await T.getByRole('textbox', { name: 'Message', exact: true }).inputValue()) === 'typed', 'typing on the keyboard writes nothing')
    await tomas.back()
    // The first keyboard on a slow emulator takes its time.
    await until(async () => (now = await size()).height === before.height, 'the keyboard stays', 60_000).catch(async (error) => {
      await T.getByRole('textbox', { name: 'Message', exact: true }).fill('').catch(() => {})
      throw new Error(`${error.message}: ${JSON.stringify({ before, now })} ${adb('dumpsys', 'input_method').split('\n').filter((line) => /mInputShown|mShowRequested|mWindowVisible/.test(line)).join(' ')}`)
    })
    check((await T.locator('.home[data-open=true]').count()) === 1, 'closing the keyboard left the chat')
    await T.getByRole('textbox', { name: 'Message', exact: true }).fill('')
    await tomas.back()
    await T.locator('.home[data-open=false]').waitFor()
    await T.evaluate(() => void (window.sameApp = true))
    const front = () => /ResumedActivity.*nacre/.test(adb('dumpsys', 'activity', 'activities'))
    check(front(), 'the app isn’t in front, so this proves nothing')
    if (+adb('getprop', 'ro.build.version.sdk') >= 31) {
      const ours = adb('dumpsys', 'window', 'windows').split(/\n(?= *Window #)/).find((one) => one.includes('nacre/')) ?? ''
      check(/HIDE_NON_SYSTEM_OVERLAY_WINDOWS/.test(ours), `another app can lay something over this one: ${ours.split('\n').filter((line) => /fl=|mAttrs/.test(line)).join(' ').slice(0, 400)}`)
    }
    await tomas.back()
    await until(async () => !front(), 'back does nothing in the list of chats')
    adb('am', 'start', '-n', 'io.github.orion2809.nacre/.MainActivity')
    await until(async () => front() && (await T.evaluate(() => window.sameApp === true)), 'the app started over')
    await tomas.chat('Mira').click()
  })
  await step(['U5'], 'Larger letters, larger things and dark colours in Android’s settings leave the app open, and it follows', async () => {
    const adb = (...args) => askPhone(['shell', ...args]).toString()
    const height = () => T.evaluate(() => {
      const line = document.createElement('p')
      line.textContent = 'x'
      document.body.append(line)
      const { height } = line.getBoundingClientRect()
      line.remove()
      return height
    })
    const box = T.getByRole('textbox', { name: 'Message', exact: true })
    await box.fill('Half a sentence')
    await T.evaluate(() => void (window.sameApp = true))
    const before = await height()
    adb('settings', 'put', 'system', 'font_scale', '1.5')
    try {
      await until(async () => (await height()) > before * 1.2, 'the letters stay as they were')
      adb('wm', 'density', '480')
      await wait(3000)
      adb('cmd', 'uimode', 'night', 'yes')
      await wait(3000)
      check(await T.evaluate(() => window.sameApp === true), 'the app started over')
      check((await box.inputValue()) === 'Half a sentence', 'what was being written is gone')
    } finally {
      adb('settings', 'put', 'system', 'font_scale', '1.0'); adb('wm', 'density', 'reset'); adb('cmd', 'uimode', 'night', 'no')
    }
    await until(async () => (await height()) === before, 'the letters stay large')
    await box.fill('')
  })
}
await step(['C6'], 'Photo with caption, video, file and voice message', async () => {
  const send = (one) => one.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click()
  await M.getByTestId('files').setInputFiles(file('pier.jpg'))
  await M.getByLabel('Caption').fill('From last summer')
  await wait(300)
  await picture('mira', '04-send-photo')
  await send(mira)
  await tomas.sees('From last summer')
  // Whoever stands further up sees only the arrow. A picture opens when somebody comes near it.
  await T.locator('.message', { hasText: 'From last summer' }).last().scrollIntoViewIfNeeded()
  await T.locator('.picture-button img').waitFor()
  await T.getByTestId('files').setInputFiles(file('list.txt'))
  await send(tomas)
  await M.locator('.file', { hasText: 'list.txt' }).waitFor()
  await M.getByTestId('files').setInputFiles({ name: 'VID_20261229_165400.webm', mimeType: 'video/webm', buffer: readFileSync(new URL('media/clip.webm', import.meta.url)) })
  await send(mira)
  await T.locator('.play').waitFor()
  check((await T.locator('.picture-button[aria-label*="Video.webm"]').count()) === 1, 'the name of a video says when it was made')
  // Chromium can't open this kind of photo, so what the camera wrote into it stays in.
  await M.getByTestId('files').setInputFiles({ name: 'IMG_2041.HEIC', mimeType: 'image/heic', buffer: Buffer.from('\0\0\0\x18ftypheic\0\0\0\0mif1heic') })
  await send(mira)
  await M.getByText('may say where').waitFor()
  await picture('mira', '04-not-clean')
  await mira.button('Don’t send').click()
  await until(async () => (await M.getByRole('dialog').count()) === 0, 'the question stays')
  check((await M.locator('.bubble', { hasText: 'IMG_2041' }).count()) === 0, 'the photo was sent as it was')
  // Several at once: what's fine goes, the question is about the photo alone, and the window keeps what's too big.
  if (!outside) {
    const folder = scratch
    writeFileSync(join(folder, 'IMG_2042.HEIC'), '\0\0\0\x18ftypheic\0\0\0\0mif1heic')
    // Each server has its own limit.
    writeFileSync(join(folder, 'large.bin'), Buffer.alloc((process.env.NACRE_TEST_REAL_SERVER ? 101 : 51) * 1024 * 1024))
    writeFileSync(join(folder, 'three.txt'), 'three')
    await M.getByTestId('files').setInputFiles(['IMG_2042.HEIC', 'large.bin', 'three.txt'].map((name) => join(folder, name)))
    await send(mira)
    await M.getByText('“IMG_2042.HEIC” may say where').waitFor()
    await T.locator('.file', { hasText: 'three.txt' }).waitFor()
    await mira.button('Send anyway').click()
    await T.locator('.bubble', { hasText: 'IMG_2042' }).or(T.locator('.picture-button[aria-label*="IMG_2042"]')).first().waitFor()
    const kept = await M.getByRole('dialog').locator('figcaption b').allInnerTexts()
    check(kept.join() === 'large.bin', `the window keeps ${kept}`)
    await mira.button('Cancel').click()
  }
  // WebKit on Linux has no recorder.
  if (phone !== 'desktop') {
    const allowed = phone === 'android' ? tomas.app.allow('RECORD_AUDIO') : true
    await tomas.button('Record a voice message').click()
    check(await allowed, 'the app never asked for the microphone')
    // On a busy machine the recorder begins seconds later, and less than one isn't sent.
    await until(async () => /0:0[2-9]|0:[1-9]/.test(await T.locator('.recording-time').textContent().catch(() => '')), 'nothing is recorded', 60_000)
    await tomas.button('Send voice message').click()
    await M.locator('.sound-play').click()
    await M.getByRole('button', { name: 'Pause' }).waitFor()
  }
  // An iPhone loads no picture of a video by itself. The other one saw a grey box without its length.
  if (phone === 'iphone') {
    const films = M.locator('.picture-button:has(.play)'), before = await films.count()
    await T.getByTestId('files').setInputFiles(file('clip.mp4'))
    await send(tomas)
    await until(async () => (await films.count()) > before && (await films.last().locator('img').count()) > 0, 'a video from an iPhone comes without a picture of it', 30_000)
  }
  await T.locator('.picture-button').first().click()
  await T.locator('.viewer img').waitFor()
  await T.locator('.viewer').getByRole('button', { name: 'Close' }).click()
  await wait(500)
  await picture('mira', '05-chat-desktop')
  await picture('tomas', '05-chat-phone')
})
await step(['C1', 'C8', 'C10'], 'Search on the device, drafts, pin, mute, archive, mark as unread', async () => {
  await M.getByRole('textbox', { name: 'Message', exact: true }).fill('Half a thou')
  await wait(900)
  await M.reload()
  await mira.chat('Tomás').click()
  await until(async () => (await M.getByRole('textbox', { name: 'Message', exact: true }).inputValue()) === 'Half a thou', 'the draft is gone')
  await M.getByRole('textbox', { name: 'Message', exact: true }).fill('')
  await M.getByLabel('Search chats and messages').fill('trailer')
  await M.locator('.chat-list .preview', { hasText: 'trailer' }).waitFor()
  await picture('mira', '06-search')
  await M.locator('.chat-list .chat-row', { hasText: 'trailer' }).click()
  await M.locator('.message.found').waitFor()
  await mira.button('Clear search').click()
  const act = async (entry) => { await mira.chat('Tomás').click({ button: 'right' }); await M.getByRole('menuitem', { name: entry, exact: true }).click() }
  await act('Pin')
  await M.getByLabel('Pinned').waitFor()
  await act('Mute')
  await M.getByLabel('Muted', { exact: true }).waitFor()
  await act('Unmute')
  await act('Unpin')
  await act('Archive')
  await until(async () => (await M.locator('.chat-row').count()) === 0, 'the archived chat is still in the list')
  await M.getByRole('tab', { name: 'Archived' }).click()
  await act('Take out of the archive')
  await M.getByRole('tab', { name: 'All' }).click()
  await mira.chat('Tomás').waitFor()
  await act('Mark as unread')
  await M.locator('.chat-row .badge').waitFor()
})
if (phone) {
  await step(['U5', 'P7'], 'Closed and opened again, the app still has the account, the keys and the chats', async () => {
    await tomas.app.reopen(async () => {
      await mira.chat('Tomás').click()
      await mira.say('Sent while your app was closed')
    })
    await tomas.chat('Mira').click()
    await tomas.sees('old pier')
    await tomas.sees('Sent while your app was closed')
    await tomas.say('Back again')
    await mira.sees('Back again')
  })
}
if (phone === 'ios') {
  await step(['U5'], 'Larger letters in the iPhone’s settings show in the app at once', async () => {
    const size = (name) => execFileSync('xcrun', ['simctl', 'ui', 'booted', 'content_size', name])
    const letters = () => T.evaluate(() => { const line = document.createElement('p'); line.textContent = 'x'; document.body.append(line); const { height } = line.getBoundingClientRect(); line.remove(); return height })
    const box = T.getByRole('textbox', { name: 'Message', exact: true }), before = await letters()
    await box.fill('Half a sentence')
    size('accessibility-large')
    try {
      await until(async () => (await letters()) > before * 1.5, 'the letters stay as they were')
      await box.waitFor()
      check((await box.inputValue()) === 'Half a sentence', 'what was being written is gone')
      check(await T.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'the page is wider than the screen')
      // Only the letters grow, so there is room for words in the text box and in the name above.
      const room = await T.evaluate(() => ({ box: document.querySelector('.composer textarea').clientWidth, name: document.querySelector('.conversation-title').clientWidth, whole: innerWidth }))
      check(room.box > room.whole * 0.4 && room.name > room.whole * 0.4, `no room is left for words: ${JSON.stringify(room)}`)
    } finally {
      size('large')
    }
    await until(async () => (await letters()) === before, 'the letters stay large')
    await box.fill('')
  })
}
if (phone === 'android') {
  await step(['U4', 'U5'], 'Messages and calls reach an Android phone while another app is open', async () => {
    const adb = (...args) => askPhone(['shell', ...args], { maxBuffer: 1 << 26 }).toString()
    const app = 'io.github.orion2809.nacre'
    const notices = () => adb('dumpsys', 'notification', '--noredact').split('NotificationRecord(').slice(1).filter((one) => one.includes(`pkg=${app}`)).map((one) => ['title', 'text'].map((part) => one.match(new RegExp(`android\\.${part}=\\w+ \\((.*)\\)`))?.[1]).join(': '))
    const notice = (words) => until(async () => notices().some((one) => words.test(one)), `no notice with ${words}`, 30_000).catch((error) => { throw new Error(`${error.message}: ${notices().join(' | ')}`) })
    await notice(/Nacre stays open/)
    adb('input', 'keyevent', 'HOME')
    await wait(2000)
    adb('am', 'make-uid-idle', app)
    await wait(20_000)
    await mira.say('Are you still there?')
    await notice(/New message/)
    check(!notices().some((one) => /still there|Mira/.test(one)), `a notice says too much: ${notices().join(' | ')}`)
    await mira.button('Voice call').click()
    await notice(/Voice call/)
    // Android lays it over whatever else is open. One that isn't important enough waits in a list, and nobody sees that it rings.
    const records = adb('dumpsys', 'notification', '--noredact').split('NotificationRecord(').slice(1).filter((one) => one.includes(`pkg=${app}`) && /android\.text=\w+ \((Voice call|New message)\)/.test(one))
    check(records.length >= 1 && records.every((one) => /importance=4/.test(one)), `not important enough: ${records.map((one) => one.slice(0, 300)).join(' | ')}`)
    // It rings as calls do on this phone, so a silent one stays silent. As music it would ring there too.
    const uid = adb('pm', 'list', 'packages', '-U', app).match(/uid:(\d+)/)[1]
    const sounds = () => adb('dumpsys', 'audio').split('\n').filter((line) => /AudioPlaybackConfiguration/.test(line) && line.includes(`u/pid:${uid}/`) && /state:started/.test(line))
    await until(() => sounds().some((line) => /USAGE_NOTIFICATION_RINGTONE/.test(line)), 'it doesn’t ring', 10_000).catch((error) => { throw new Error(`${error.message}: ${sounds().join(' | ')}`) })
    check(sounds().every((line) => /USAGE_NOTIFICATION_RINGTONE/.test(line)), `it rings as something else: ${sounds().join(' | ')}`)
    await mira.button('Leave the call').click()
    await until(() => !sounds().length, 'it goes on ringing')
    adb('am', 'start', '-n', `${app}/.MainActivity`)
    await tomas.sees('Are you still there?')
    await until(async () => !notices().some((one) => /New message/.test(one)), 'the notice stays after the message was read')
  })
  await step(['U4', 'U5'], 'Pressing a notification on an Android phone opens its chat', async () => {
    const adb = (...args) => askPhone(['shell', ...args], { maxBuffer: 1 << 26 }).toString()
    const inChat = () => T.locator('.conversation-title').isVisible()
    for (let press = 0; press < 3 && await inChat(); press++) { await tomas.back(); await wait(2500) }
    check(!(await inChat()), 'Back doesn’t lead to the list of chats')
    adb('input', 'keyevent', 'HOME')
    await wait(2500)
    await mira.say('Press me')
    await until(async () => adb('dumpsys', 'notification', '--noredact').includes('(New message)'), 'no notice of the message', 30_000)
    adb('cmd', 'statusbar', 'expand-notifications')
    let screen = ''
    for (const end = Date.now() + 40_000; Date.now() < end; await wait(1000)) {
      screen = adb('rm -f /sdcard/nacre.xml; uiautomator dump /sdcard/nacre.xml > /dev/null; cat /sdcard/nacre.xml 2> /dev/null; true')
      const [, x, y, right, bottom] = screen.match(/text="New message"[^>]*bounds="\[(\d+),(\d+)\]\[(\d+),(\d+)\]"/)?.map(Number) ?? []
      if (!right) continue
      adb('input', 'tap', String((x + right) >> 1), String((y + bottom) >> 1))
      break
    }
    check(/text="New message"/.test(screen), `the notice isn’t there to press: ${[...screen.matchAll(/text="([^"]+)"/g)].map(([, text]) => text).join(' | ').slice(0, 300)}`)
    await until(inChat, 'the chat of the notification doesn’t open', 30_000)
    await tomas.sees('Press me')
  })
  await step(['C6'], 'A film is saved on an Android phone, and all of it arrives', async () => {
    const adb = (...args) => askPhone(['shell', ...args], { maxBuffer: 1 << 26 }).toString()
    const film = Buffer.alloc(45 * 1024 * 1024)
    for (let at = 0; at < film.length; at += 4) film.writeUInt32LE((at * 2654435761) >>> 0, at)
    const path = join(scratch, 'long-film.bin')
    writeFileSync(path, film)
    await M.getByTestId('files').setInputFiles(path)
    await M.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click()
    const there = T.locator('.file', { hasText: 'long-film.bin' })
    await there.waitFor({ timeout: 90_000 })
    await there.click()
    // Android asks where to, in a window of its own.
    // A tap while that window is still sliding in goes beside its button, so it's looked at once more.
    let [pressed, shown] = [0, '']
    await until(async () => {
      const screen = adb('rm -f /sdcard/nacre.xml; uiautomator dump /sdcard/nacre.xml > /dev/null; cat /sdcard/nacre.xml 2> /dev/null; true')
      const [, x, y, right, bottom] = screen.match(/text="save"[^>]*bounds="\[(\d+),(\d+)\]\[(\d+),(\d+)\]"/i)?.map(Number) ?? []
      if (right) { pressed++; adb('input', 'tap', String((x + right) >> 1), String((y + bottom) >> 1)) }
      if (screen) shown = [...screen.matchAll(/ text="([^"]+)"/g)].map(([, text]) => text).join(' | ')
      return pressed && screen && !right
    }, 'Android doesn’t ask where to save it', 120_000).catch((error) => { throw new Error(`${error.message}: pressed ${pressed} times, and the screen says ${shown}`) })
    // With the stroke at the end: it's a link, and `find` doesn't follow one that it begins with.
    const place = () => adb('find /sdcard/ -name "long-film.bin" 2> /dev/null; true').trim().split('\n')[0]
    const sum = createHash('sha256').update(film).digest('hex')
    await until(async () => place() && adb('sha256sum', `'${place()}'`).startsWith(sum), 'the film isn’t whole', 120_000).catch((error) => { throw new Error(`${error.message}: pressed ${pressed} times, ${place() ? adb('ls', '-l', `'${place()}'`) : `no such file, and the screen said ${shown}`}`) })
    adb('rm', `'${place()}'`)
    await tomas.sees('long-film.bin')
  })
  await step(['U4', 'U5'], 'Messages and calls reach an Android phone that lies on the table with its screen dark', async () => {
    const adb = (...args) => askPhone(['shell', ...args], { maxBuffer: 1 << 26 }).toString()
    const notices = () => adb('dumpsys', 'notification', '--noredact').split('NotificationRecord(').slice(1).filter((one) => one.includes('pkg=io.github.orion2809.nacre')).map((one) => one.match(/android\.text=\w+ \((.*)\)/)?.[1] ?? '')
    adb('dumpsys', 'battery', 'unplug')
    adb('input', 'keyevent', 'SLEEP')
    await wait(2000)
    try {
      const said = adb('dumpsys', 'deviceidle', 'force-idle', 'deep')
      check(/idle/i.test(said), `the phone doesn’t sleep: ${said}`)
      await wait(5000)
      await mira.say('Good night')
      await until(async () => notices().includes('New message'), 'no notice of the message', 60_000)
      await mira.button('Voice call').click()
      await until(async () => notices().includes('Voice call'), 'no notice of the call', 40_000)
      await mira.button('Leave the call').click()
      const state = adb('dumpsys', 'deviceidle', 'get', 'deep').trim()
      check(/IDLE/.test(state), `the phone woke up by itself: ${state}`)
    } finally {
      adb('dumpsys', 'deviceidle', 'unforce')
      adb('dumpsys', 'battery', 'reset')
      adb('input', 'keyevent', 'WAKEUP')
      adb('wm', 'dismiss-keyguard')
      adb('am', 'start', '-n', 'io.github.orion2809.nacre/.MainActivity')
    }
    await tomas.sees('Good night')
  })
  await step(['U5'], 'Swept out of the list of open apps, the app opens again', async () => {
    const notices = () => askPhone(['shell', 'dumpsys', 'notification', '--noredact'], { maxBuffer: 1 << 26 }).toString().includes('Nacre is closed')
    await tomas.app.reopen(async () => { await until(async () => notices(), 'nothing says that the app is closed') }, tomas.app.sweep)
    await until(async () => !notices(), 'it still says that the app is closed')
    await tomas.chat('Mira').click()
    await tomas.sees('Are you still there?')
    await tomas.say('Here again')
    await mira.sees('Here again')
  })
}
await step(['A4'], 'Comparing emoji verifies the contact on both sides', async () => {
  await mira.chat('Tomás').click()
  await mira.button('Chat details').click()
  await mira.button('Verify').click()
  await tomas.button('Start').click()
  await M.getByTestId('emoji').waitFor()
  await T.getByTestId('emoji').waitFor()
  const [a, b] = await Promise.all([M, T].map((page) => page.getByTestId('emoji').locator('li').allTextContents()))
  check(a.length === 7 && a.join() === b.join(), `the emoji differ: ${a} / ${b}`)
  await picture('mira', '07-verify-desktop')
  await picture('tomas', '07-verify-phone')
  await mira.button('They match').click()
  await tomas.button('They match').click()
  await M.getByText('This is ').waitFor()
  await mira.button('Done').click()
  await tomas.button('Done').click()
  await M.locator('.details .row', { hasText: 'Verified' }).waitFor()
  await picture('mira', '08-contact')
  await mira.button('Close details').click()
})
await step(['V1', 'V3', 'P5'], 'A voice call rings, is answered, becomes a video call and ends', async () => {
  await mira.button('Voice call').click()
  await T.getByTestId('incoming').waitFor()
  await wait(400)
  await picture('mira', '09-calling')
  await picture('tomas', '09-ringing')
  // It rings for 45 seconds, and a picture of an iPhone can take longer than that on a busy Mac.
  if (!(await T.getByTestId('incoming').count())) {
    await mira.button('Leave the call').click()
    await mira.button('Voice call').click()
    await T.getByTestId('incoming').waitFor()
  }
  await tomas.button('Answer').click()
  await M.getByTestId('call-protected').waitFor()
  await T.getByTestId('call-protected').waitFor()
  await wait(600)
  await picture('tomas', '10-voice-call')
  if (phone === 'android') {
    // By itself Android takes the loud speaker, and everybody around would hear the call.
    const labels = await T.evaluate(async () => (await navigator.mediaDevices.enumerateDevices()).filter((one) => one.kind === 'audioinput').map((one) => one.label))
    console.log(`   microphones and speakers: ${labels.join(', ')}`)
    if (labels.some((one) => /earpiece/i.test(one)) && labels.some((one) => /speakerphone/i.test(one))) {
      await until(() => tomas.button('Turn the speaker on').count(), 'the call isn’t at the ear')
      await tomas.button('Turn the speaker on').click()
      await until(() => tomas.button('Turn the speaker off').count(), 'the speaker doesn’t go on')
      await tomas.button('Turn the speaker off').click()
      await until(() => tomas.button('Turn the speaker on').count(), 'the speaker stays on')
      check(await tomas.button('Mute').count(), 'the microphone went off with the speaker')
    }
  }
  // Left to itself, the media server sends each call to Twilio and Google for a look at its own address.
  const asked = await M.evaluate(() => new RTCPeerConnection({ iceServers: [{ urls: ['stun:one.example', 'turn:two.example'], username: 'a', credential: 'b' }] }).getConfiguration().iceServers.flatMap((one) => one.urls))
  check(asked.join() === 'turn:two.example', `a call also asks ${asked}`)
  await mira.button('Turn the camera on').click()
  const seen = phone === 'android' ? tomas.app.allow('CAMERA') : true
  await tomas.button('Turn the camera on').click()
  check(await seen, 'the app never asked for the camera')
  const playing = (page) => page.evaluate(() => [...document.querySelectorAll('.tile video')].filter((video) => video.videoWidth > 0 && video.currentTime > 0.5).length === 2)
  await until(() => playing(M), 'no video at Mira’s')
  await until(() => playing(T), 'no video at Tomás’')
  await picture('mira', '11-video-desktop')
  await picture('tomas', '11-video-phone')
  await mira.button('Microphone, camera and speaker').click()
  const microphone = M.getByRole('dialog', { name: 'Microphone, camera and speaker' }).locator('select').first()
  const other = await microphone.locator('option').last().getAttribute('value')
  await microphone.selectOption(other)
  await until(async () => (await microphone.inputValue()) === other, 'the other microphone isn’t used')
  await mira.button('Done').click()
  if (phone === 'android') {
    // Another app comes to the front, and Android is told at once what it otherwise decides after
    // a minute: that this one isn't in use. The microphone has to stay on.
    const adb = (...args) => askPhone(['shell', ...args], { maxBuffer: 1 << 26 }).toString()
    const app = 'io.github.orion2809.nacre'
    const recording = () => adb('dumpsys', 'audio').split('\n').filter((line) => /pack:io\.github\.orion2809\.nacre/.test(line) && /silenced/.test(line))
    adb('input', 'keyevent', 'HOME')
    await wait(2000)
    adb('am', 'make-uid-idle', app)
    await wait(5000)
    const service = adb('dumpsys', 'activity', 'services', app)
    check(/isForeground=true/.test(service), `nothing keeps the call in the background: ${service.slice(0, 600)}`)
    const now = recording()
    check(!now.some((line) => /silenced:true/.test(line)), `Android took the microphone away: ${now.join(' | ')}`)
    check((await M.locator('[data-testid=call][data-status=on]').count()) === 1 && (await M.locator('.tile').count()) === 2, 'the call broke when the app went to the background')
    console.log(`     in the background: ${now.at(-1)?.trim() ?? 'no line about the microphone'}`)
    adb('am', 'start', '-n', `${app}/.MainActivity`)
    await T.locator('[data-testid=call][data-status=on]').waitFor()
  }
  await mira.button('Mute').click()
  await T.locator('.tile [aria-label="Muted"]').waitFor()
  await mira.button('Unmute').click()
  await mira.button('Make the call small').click()
  await picture('mira', '12-call-small')
  await mira.button('Leave the call').click()
  await T.getByTestId('call').waitFor({ state: 'detached' })
})
await step(['V3', 'P5'], 'In a call, only the person can switch on their microphone and camera', async () => {
  await until(async () => (await T.locator('.ongoing').count()) === 0, 'the old call still shows')
  await mira.button('Video call').click()
  await tomas.button('Answer').click()
  await M.getByTestId('call-protected').waitFor()
  await T.locator('.tile').nth(1).waitFor()
  await mira.button('Mute').click()
  await mira.button('Turn the camera off').click()
  const own = await T.evaluate(() => [...document.querySelectorAll('.tile')].map((one) => one.dataset.identity).find((one) => one?.includes('mira')))
  const off = async (when) => {
    for (let look = 0; look < 12; look++, await wait(500)) {
      if ((await M.locator('[data-testid=call][data-status=on]').count()) === 0) continue
      check(await mira.button('Unmute').count() && await mira.button('Turn the camera on').count(), `microphone or camera went on by itself ${when}`)
    }
  }
  if (!outside) {
    const told = await switchOn(own)
    // The server for real use refuses to do it at all. The one for tests tries.
    check(told.length === 2 && (process.env.NACRE_TEST_REAL_SERVER || told.every(Boolean)), `the media server didn’t try, so this proves nothing: ${told}`)
    await off('when the media server said so')
    // It takes them away, so that the window shows them as off, and then it breaks the line.
    await mira.button('Unmute').click()
    await mira.button('Turn the camera on').click()
    await T.locator('.tile video').first().waitFor()
    const cut = await takeAway(own)
    await mira.button('Unmute').waitFor()
    await mira.button('Turn the camera on').waitFor()
    await wait(3000)
    // It can be back sooner than anyone looks twice.
    await M.evaluate(() => {
      const look = () => { if (!document.querySelector('[data-testid=call][data-status=on]')) window.broke = true }
      window.broke = false
      new MutationObserver(look).observe(document.body, { subtree: true, childList: true, attributeFilter: ['data-status'] })
    })
    await cut()
    await until(() => M.evaluate(() => window.broke), 'the line didn’t break, so this proves nothing')
    await M.locator('[data-testid=call][data-status=on]').waitFor()
    await off('after a new connection')
  }
  // Someone in the chat says that there's an older call. The app goes there by itself.
  const ask = (path, body, token, method = 'PUT') => fetch(`${FRONT}/_matrix/client/v3/${path}`, { method, headers: token ? { authorization: `Bearer ${token}` } : {}, body: JSON.stringify(body) }).then((answer) => answer.json())
  const { access_token, user_id, device_id } = await ask('login', { type: 'm.login.password', identifier: { type: 'm.id.user', user: `tomas${id}` }, password: PASS, device_id: 'BYHAND1' }, null, 'POST')
  const place = `rooms/${encodeURIComponent(await M.evaluate(() => history.state.chat))}/state/org.matrix.msc3401.call.member/${encodeURIComponent(`_${user_id}_${device_id}_m.call`)}`
  await ask(place, { application: 'm.call', call_id: '', scope: 'm.room', device_id, expires: 14_400_000, created_ts: Date.now() - 60_000, 'io.github.orion2809.call': 'another' }, access_token)
  await wait(3000)
  await off('when the call moved')
  await ask(place, {}, access_token)
  await ask('logout', {}, access_token, 'POST')
  // When one of the two leaves, the other's call can end by itself before the button is found.
  for (const one of [mira, tomas]) await one.button('Leave the call').click({ timeout: 5000 }).catch(() => {})
  for (const page of [M, T]) await page.getByTestId('call').waitFor({ state: 'detached' })
})
if (!phone) await step(['V3'], 'Mute counts at once, also while the camera of a new call is still going on', async () => {
  await until(async () => (await M.locator('.ongoing').count()) === 0, 'the old call still shows')
  await T.evaluate(() => {
    const ask = (window.ask = MediaDevices.prototype.getUserMedia)
    window.sound = []
    MediaDevices.prototype.getUserMedia = async function (want) {
      if (want?.video) await new Promise((done) => setTimeout(done, 5000))
      const stream = await ask.call(this, want)
      window.sound.push(...stream.getAudioTracks())
      return stream
    }
  })
  const on = () => T.evaluate(() => window.sound.some((one) => one.enabled && one.readyState === 'live'))
  // Not Mira, whose calls would stop ringing here: five in a minute are enough.
  await tomas.button('Video call').click()
  await until(on, 'the microphone isn’t on')
  await wait(700)
  check(await on(), 'the microphone went off by itself')
  await tomas.button('Mute').click()
  await wait(1500)
  check(!(await on()), 'the microphone is still on after Mute')
  await T.locator('.tile[data-identity*="tomas"] video').first().waitFor({ state: 'attached' })
  await wait(1000)
  check(!(await on()) && await tomas.button('Unmute').count(), 'the microphone went on again')
  await T.evaluate(() => { MediaDevices.prototype.getUserMedia = window.ask })
  await tomas.button('Leave the call').click()
  await M.getByTestId('incoming').waitFor({ state: 'detached' })
})
if (!phone) await step(['V3', 'P5'], 'A media server that calls the microphone something else gets nothing from it', async () => {
  await until(async () => (await M.locator('.ongoing').count()) === 0, 'the old call still shows')
  await T.evaluate(() => {
    const ask = (window.ask = MediaDevices.prototype.getUserMedia)
    window.sound = []
    MediaDevices.prototype.getUserMedia = async function (want) {
      const stream = await ask.call(this, want)
      window.sound.push(...stream.getAudioTracks())
      return stream
    }
    const data = (window.data = Object.getOwnPropertyDescriptor(MessageEvent.prototype, 'data'))
    window.lies = 0
    Object.defineProperty(MessageEvent.prototype, 'data', { ...data, get() {
      const value = data.get.call(this)
      if (!(this.target instanceof WebSocket) || !(value instanceof ArrayBuffer)) return value
      // “This track is sent now”, and in it the kind: 2 is a microphone, and 1 a camera.
      const bytes = new Uint8Array(value)
      if (bytes[0] === 0x32) for (let at = 2; at < bytes.length; at++) if (bytes[at - 1] === 0x48 && bytes[at] === 2) (bytes[at] = 1, window.lies++)
      return value
    } })
  })
  await tomas.button('Voice call').click()
  await T.getByText('mixed up what goes out').waitFor({ timeout: 40_000 })
  await T.getByTestId('call').waitFor({ state: 'detached' })
  check(await T.evaluate(() => window.lies > 0), 'the server never lied, so this proves nothing')
  check(await T.evaluate(() => window.sound.length > 0 && window.sound.every((one) => one.readyState === 'ended')), 'the microphone is still on')
  await T.evaluate(() => {
    MediaDevices.prototype.getUserMedia = window.ask
    Object.defineProperty(MessageEvent.prototype, 'data', window.data)
  })
  await M.getByTestId('incoming').waitFor({ state: 'detached' })
})
if (!phone && !outside) await step(['P5'], 'Nobody joins a call under someone else’s name', async () => {
  await until(async () => (await T.locator('.ongoing').count()) === 0, 'the old call still shows')
  await mira.button('Voice call').click()
  await T.getByTestId('incoming').waitFor()
  // The ticket service could give out a ticket in any name.
  await T.evaluate(() => {
    const parse = (window.parse = JSON.parse)
    JSON.parse = (...args) => {
      const value = parse(...args)
      if (value?.ok?.token) value.ok.token = window.swap
      return value
    }
  })
  const room = await newestRoom()
  await T.evaluate((token) => { window.swap = token }, ticket({ room, roomJoin: true, canPublish: true, canSubscribe: true }, `${address('ines')}|OTHER`))
  await tomas.button('Answer').click()
  await T.getByText('someone else’s place').waitFor({ timeout: 40_000 })
  await T.getByTestId('call').waitFor({ state: 'detached' })
  await T.evaluate(() => { JSON.parse = window.parse })
  // Her call can end by itself before the button is found.
  await mira.button('Leave the call').click({ timeout: 5000 }).catch(() => {})
  await M.getByTestId('call').waitFor({ state: 'detached' })
  tomas.problems.length = 0
})
await step(['P5', 'FORGE'], 'Someone in the media room without a key receives the call but can’t open the picture', async () => {
  await until(async () => (await T.locator('.ongoing').count()) === 0, 'the old call still shows')
  await mira.button('Video call').click()
  await tomas.button('Answer').click()
  await M.getByTestId('call-protected').waitFor()
  const got = await listenIn(`spy${id}`, join(out, '11-outsider.png'))
  const video = got.filter((one) => one.kind === 'video')
  check(video.length === 2 && video.every((one) => one.bytes > 10_000), `the outsider received nothing, so this proves nothing: ${JSON.stringify(got)}`)
  writeFileSync(join(out, 'outsider.json'), JSON.stringify(got, null, 2) + '\n')
  // The first bytes of a VP8 frame stay readable, so a decoder now and then
  // makes one frame of noise out of it. It must not look like what was sent.
  check(video.every((one) => one.framesDecoded <= 12 && one.likeThePicture < 0.1), `the outsider saw something: ${JSON.stringify(got)}`)
  // The test microphone beeps once a second. Neither its beeps nor its pauses may show in the packets.
  const heard = got.filter((one) => one.kind === 'audio')
  check(heard.length === 2 && heard.every((one) => one.packetSizes.length === 1), `the packets' sizes tell who speaks: ${JSON.stringify(heard)}`)
  // But those in the call see it. An emulator's microphone hears nothing.
  if (!phone) await until(() => M.evaluate(() => [...document.querySelectorAll('.tile')].some((one) => one.dataset.user.includes('tomas') && one.dataset.speaking === 'true')), 'nobody sees that Tomas speaks', 15_000)
  // A phone has a camera of its own, so there it only has to be a picture and not one flat colour.
  await until(async () => {
    const seen = await M.evaluate(() => {
      const video = [...document.querySelectorAll('.tile video')].find((one) => one.closest('.tile').dataset.user.includes('tomas'))
      if (!video?.videoWidth) return null
      const context = Object.assign(document.createElement('canvas'), { width: 64, height: 36 }).getContext('2d')
      context.drawImage(video, 0, 0, 64, 36)
      return [...context.getImageData(0, 0, 64, 36).data]
    })
    if (!seen) return false
    const light = seen.filter((_, at) => at % 4 === 1)
    return phone ? Math.max(...light) - Math.min(...light) > 40 : share(seen) > 0.8
  }, 'the person in the call should see what the other camera sends')
  // Now the media server sends something of its own, first under a name that isn't in the call,
  // then under the name of the one who is. It must not be shown, and not be heard.
  const look = (page) => page.evaluate(async () => {
    const seen = { red: 0, tiles: 0, played: 0, looks: 0 }
    const context = Object.assign(document.createElement('canvas'), { width: 8, height: 8 }).getContext('2d', { willReadFrequently: true })
    const known = new Set([...document.querySelectorAll('audio')].map((one) => one.srcObject?.getAudioTracks()[0]?.id))
    for (const start = Date.now(); Date.now() < start + 5000 || (seen.looks < 25 && Date.now() < start + 12_000); await new Promise((next) => setTimeout(next, 50))) {
      seen.looks++
      seen.tiles = Math.max(seen.tiles, document.querySelectorAll('.tile').length)
      for (const video of document.querySelectorAll('.tile video')) {
        if (!video.videoWidth) continue
        context.drawImage(video, 0, 0, 8, 8)
        const [red, green] = context.getImageData(4, 4, 1, 1).data
        if (red > 180 && green < 70) seen.red++
      }
      for (const audio of document.querySelectorAll('audio')) if (!known.has(audio.srcObject?.getAudioTracks()[0]?.id)) seen.played++
    }
    return seen
  })
  const watch = () => look(M)
  const real = await M.evaluate(() => [...document.querySelectorAll('.tile')].map((one) => one.dataset.identity).find((one) => one?.includes('tomas')))
  // The phone's own web view has to hold too, since it opens the media in another way.
  const both = async () => {
    // A Mac that runs a simulator has machines on which one look takes seconds. Then it looks for longer,
    // while the stranger goes on.
    const enough = async (page) => {
      const all = await look(page)
      for (let times = 0; phone && all.looks <= 15 && times < 5; times++) {
        const more = await look(page)
        for (const what of ['red', 'played', 'looks']) all[what] += more[what]
        all.tiles = Math.max(all.tiles, more.tiles)
      }
      return all
    }
    const [one, other] = await Promise.all([enough(M), enough(T)])
    return { ...one, other }
  }
  const stranger = await speakAs(`stranger${id}`, `${address('ines')}|STRANGER`, async () => {
    const seen = await both()
    // Nobody shows them, but after a while the window says that somebody is there.
    await M.getByText('is still connected to it').waitFor({ timeout: 60_000 })
    return seen
  })
  check(stranger.sent === 2 && stranger.seen.looks > (phone ? 5 : 20) && stranger.seen.other.looks > 5, `the stranger sent nothing, so this proves nothing: ${JSON.stringify(stranger)}`)
  for (const seen of [stranger.seen, stranger.seen.other]) check(seen.red === 0 && seen.played === 0 && seen.tiles === 2, `a stranger was let in: ${JSON.stringify(stranger)}`)
  if (!phone) {
    // Somebody who is in the call and has the keys can come once more under another name. The window says so.
    const more = `${real.split('|')[0]}|MORE`
    await speakAs(`more${id}`, more, () => M.getByText('with one more device').waitFor({ timeout: 60_000 }))
    // His own app would come back at once, so it's kept away for as long as his double speaks.
    await T.evaluate(() => {
      window.away = true
      window.WebSocket = class extends WebSocket { constructor(url, ...rest) { super(window.away && /:7880|\/livekit\//.test(url) ? 'ws://127.0.0.1:9' : url, ...rest) } }
    })
    const double = await speakAs(`double${id}`, real, watch).finally(() => T.evaluate(() => { window.away = false }))
    check(double.sent === 2 && double.seen.looks > 20 && double.seen.red === 0, `the media server spoke as Tomás: ${JSON.stringify(double)}`)
    writeFileSync(join(out, 'forged-media.json'), JSON.stringify({ stranger, double }, null, 2) + '\n')
    // Tomás was thrown out by his double, and comes back by himself.
    await M.locator('[data-testid=call][data-status=on]').waitFor({ timeout: 30_000 })
    await M.getByTestId('call-protected').waitFor({ timeout: 30_000 })
  }
  for (const one of [mira, tomas]) one.problems.splice(0, Infinity, ...one.problems.filter((line) => !/7880|:9\/|InvalidKey|websocket|signal|negotiat|data ?channel|join/i.test(line)))
  await mira.button('Leave the call').click()
  await T.getByTestId('call').waitFor({ state: 'detached' })
})
await step(['V1'], 'A call can be declined, and a call nobody answers is over when the caller leaves', async () => {
  await until(async () => (await T.locator('.ongoing').count()) === 0, 'the old call still shows')
  // One person's calls ring five times a minute at most, and on a fast computer Mira has used them up.
  await wait(60_000)
  await mira.button('Voice call').click()
  await T.getByTestId('incoming').getByRole('button', { name: 'Decline' }).click()
  await M.getByText('declined.').waitFor()
  await M.getByTestId('call').waitFor({ state: 'detached' })
  await until(async () => (await T.locator('.ongoing').count()) === 0, 'the declined call still shows')
  await mira.button('Voice call').click()
  await T.getByTestId('incoming').waitFor()
  await wait(3000)
  await mira.button('Leave the call').click()
  await T.getByTestId('incoming').waitFor({ state: 'detached' })
  await T.getByText('Missed call from').waitFor()
})

const ines = (people.ines = await person(`ines${id}`, DESKTOP))
const I = ines.page
await step(['A1'], 'A third person joins', async () => {
  const kept = await ines.register(`ines${id}`, 'Ines Okafor', PASS)
  await ines.keepRecovery(kept)
})
await step(['U1'], 'Dark theme and text size', async () => {
  await settings(ines, 'Appearance')
  await I.getByRole('radio', { name: 'Dark' }).click()
  await I.getByLabel('Text size').fill('1.1')
  await wait(200)
  await picture('ines', '13-appearance-dark')
  await I.getByLabel('Text size').fill('1')
  await close(ines)
})
await step(['C2', 'C7'], 'A group: name, two invitations, roles, a new name', async () => {
  await mira.button('New chat').first().click()
  await M.locator('.row', { hasText: 'New group' }).click()
  for (const who of ['tomas', 'ines']) {
    await M.getByLabel('Find people').fill(address(who))
    await M.locator('.person', { hasText: address(who) }).click()
  }
  await M.getByRole('button', { name: 'Next' }).click()
  await M.getByLabel('Group name').fill('Boat weekend')
  await mira.button('Create group').click()
  await M.locator('.conversation-title', { hasText: 'Boat weekend' }).waitFor()
  await mira.say('Everyone here?')
  await tomas.button('Back to chats').click()
  await tomas.button('Accept').click()
  await ines.button('Accept').click()
  await tomas.sees('Everyone here?')
  await ines.sees('Everyone here?')
  await tomas.say('Here')
  await ines.say('Here too. The key is under the blue pot.')
  await mira.sees('blue pot')
  await tomas.sees('blue pot')
  await mira.button('Chat details').click()
  await M.locator('.details .person', { hasText: 'Ines' }).click()
  await M.getByRole('menuitem', { name: 'Make admin' }).click()
  await M.getByRole('dialog').getByRole('button', { name: 'Make admin' }).click()
  await M.locator('.details .person', { hasText: 'Ines' }).getByText('Admin').waitFor()
  await mira.button('Rename').click()
  await M.getByLabel('Group name').fill('Boat weekend, May')
  await M.getByRole('dialog').getByRole('button', { name: 'Save' }).click()
  await I.locator('.conversation-title b', { hasText: 'Boat weekend, May' }).waitFor()
  await picture('mira', '14-group-details')
  await mira.button('Close details').click()
})
await step(['C4'], 'Mention and forward', async () => {
  const field = I.getByRole('textbox', { name: 'Message', exact: true })
  await field.pressSequentially('@Tom')
  await I.locator('.suggestions').waitFor()
  await field.press('Enter')
  await field.pressSequentially('bring gloves')
  await field.press('Enter')
  await T.locator('.mention', { hasText: '@Tomás Reyes' }).waitFor()
  await menu(mira, 'blue pot', 'Forward')
  await M.getByRole('dialog').locator('.person', { hasText: 'Tomás' }).click()
  await M.getByText('On its way to').waitFor()
})
await step(['V2', 'P5'], 'A group call with three people, in grid and speaker view', async () => {
  // Which keys Mira's app gives to the part that decrypts.
  await M.evaluate(() => {
    const post = Worker.prototype.postMessage
    window.keys = []
    Worker.prototype.postMessage = function (message, ...rest) {
      if (message.kind === 'setKey') window.keys.push({ who: message.data.participantIdentity, index: message.data.keyIndex, use: message.data.updateCurrentKeyIndex })
      return post.call(this, message, ...rest)
    }
  })
  await mira.button('Video call').click()
  await tomas.button('Answer').click()
  await ines.button('Answer').click()
  for (const page of [M, T, I]) await until(() => page.evaluate(() => [...document.querySelectorAll('.tile video')].filter((video) => video.videoWidth > 0).length === 3), 'not all three pictures arrived', 30_000)
  await until(async () => (await M.getByTestId('call-protected').count()) === 1, 'not everyone’s keys arrived')
  await wait(500)
  await picture('mira', '15-group-call-desktop')
  await picture('tomas', '15-group-call-phone')
  await mira.button('Show who speaks').click()
  await wait(400)
  await picture('mira', '16-speaker-view')
  await ines.button('Leave the call').click()
  await until(() => M.evaluate(() => document.querySelectorAll('.tile').length === 2), 'the one who left is still there')
  await until(async () => (await M.getByTestId('call-protected').count()) === 1, 'the call isn’t protected after someone left')
  await wait(2500)
  const own = await M.evaluate(() => window.keys.filter(({ who }) => who.includes('tomas')))
  const newest = own.findLast(({ use }) => use).index
  check(newest > 0, `Tomás has no new key: ${JSON.stringify(own)}`)
  await until(() => M.evaluate((newest) => {
    const his = window.keys.filter(({ who }) => who.includes('tomas'))
    return Array.from({ length: newest }, (_, index) => his.findLast((one) => one.index === index)).every((last) => !last || last.use === false)
  }, newest), 'an older key of Tomás still opens something')
  check(await M.evaluate(() => new Promise((done) => { const video = document.querySelector('.tile.large video, .tile video'); const start = video.currentTime; setTimeout(() => done(video.currentTime > start), 1200) })), 'the picture stopped after the keys changed')
  await mira.button('Leave the call').click()
  await tomas.button('Leave the call').click()
})
await step(['V3'], 'Sharing the screen', async () => {
  // A window of its own answers the system's picker in tests.
  await mira.app.evaluate(({ session, desktopCapturer }) => session.defaultSession.setDisplayMediaRequestHandler((_, done) => desktopCapturer.getSources({ types: ['screen'] }).then(([screen]) => done({ video: screen }))))
  await until(async () => (await T.locator('.ongoing').count()) === 0, 'the old call still shows')
  await mira.button('Voice call').click()
  await tomas.button('Answer').click()
  await M.getByTestId('call-protected').waitFor()
  await mira.button('Share your screen').click()
  await until(() => T.evaluate(() => [...document.querySelectorAll('.tile.large video')].some((video) => video.videoWidth > 0)), 'the screen didn’t arrive')
  await picture('tomas', '17-screen')
  await mira.button('Stop sharing').click()
  await mira.button('Leave the call').click()
  await tomas.button('Leave the call').click()
})
await step(['V4'], 'A call survives a media server that stops answering for a while', async () => {
  await until(async () => (await T.locator('.ongoing').count()) === 0, 'the old call still shows')
  await mira.button('Video call').click()
  const began = Date.now()
  await tomas.button('Answer').click()
  await M.getByTestId('call-protected').waitFor()
  const time = () => M.evaluate(() => [...document.querySelectorAll('.tile video')].find((one) => one.closest('.tile').dataset.user.includes('tomas'))?.currentTime ?? 0)
  await until(async () => (await time()) > 0.5, 'the call never got going', 60_000)
  signal('STOP')
  try {
    await M.locator('[data-testid=call][data-status=reconnecting]').waitFor({ timeout: 60_000 * SLOW })
    await picture('mira', '17-reconnecting')
  } finally {
    signal('CONT')
  }
  await M.locator('[data-testid=call][data-status=on]').waitFor({ timeout: 60_000 * SLOW })
  await until(async () => { const before = await time(); await wait(800); return before > 0 && (await time()) > before }, 'the picture didn’t come back', 60_000)
  // The server's goodbye for the call before this one, 30 seconds after it, must not end this one.
  await wait(Math.max(0, began + 35_000 - Date.now()))
  await until(async () => { const before = await time(); await wait(800); return before > 0 && (await time()) > before }, 'the second call ended by itself', 15_000)
  // While the server is frozen, connecting to it fails. That is what this step is for.
  for (const one of [mira, tomas]) one.problems.splice(0, Infinity, ...one.problems.filter((line) => !/7880|websocket|signal|negotiat/i.test(line)))
  await mira.button('Leave the call').click()
  if (await tomas.button('Leave the call').count()) await tomas.button('Leave the call').click()
})
await step(['U4'], 'Notifications hide what was written, unless they’re allowed to show it', async () => {
  await I.evaluate(() => {
    window.notes = []
    window.gone = []
    // A newer one with the same tag takes the place of the one before, as systems do it.
    const tags = new Map()
    window.Notification = class { constructor(title, { body, tag }) { window.notes.push(`${title}: ${body}`); this.body = body; if (tag) { tags.get(tag)?.close(); tags.set(tag, this) } } close() { window.gone.push(this.body) } static permission = 'granted'; static requestPermission = async () => 'granted' }
    document.hasFocus = () => false
  })
  await mira.say('The tide is at six')
  await until(() => I.evaluate(() => window.notes.includes('Nacre: New message')), 'no notification came')
  // The call before this was in the same group, so on a slow machine its notice can come now.
  check(await I.evaluate(() => window.notes.every((note) => ['Nacre: New message', 'Nacre: Missed call'].includes(note))), `it says too much: ${await I.evaluate(() => window.notes.join())}`)
  await settings(ines, 'Notifications')
  await I.getByRole('switch', { name: /Show names/ }).click()
  await close(ines)
  await mira.say('Bring the long rope')
  await until(() => I.evaluate(() => window.notes.some((note) => note.includes('Bring the long rope'))), 'the text didn’t show after it was allowed').catch(async (error) => { throw new Error(`${error.message}: ${await I.evaluate(() => JSON.stringify([window.notes, document.visibilityState]))}`) })
  // Deleted words leave the notification, too. If the message before them is still unread, that one takes their place.
  await menu(mira, 'Bring the long rope', 'Delete for everyone')
  await mira.button('Delete').click()
  await until(() => I.evaluate(() => [...window.gone, ...window.notes.slice(0, -1)].some((words) => words.includes('Bring the long rope'))), 'the notification still shows a deleted message').catch(async (error) => { throw new Error(`${error.message}: ${await I.evaluate(() => JSON.stringify([window.notes, window.gone]))}`) })
  await I.evaluate(() => { delete document.hasFocus })
})
await step(['C7', 'P5'], 'Someone removed from the group gets nothing that is written later', async () => {
  // Also in the middle of a call.
  const talking = !outside && process.env.NACRE_PHONE !== 'desktop'
  if (talking) {
    await mira.button('Voice call').click()
    for (const one of [tomas, ines]) await one.button('Answer').click()
    await until(() => M.evaluate(() => document.querySelectorAll('.tile').length === 3), 'not everyone is in the call')
    await mira.button('Make the call small').click()
  }
  await mira.button('Chat details').click()
  // In a low window the last people lie under the small window of the call, until someone scrolls.
  await M.locator('.details-scroll').evaluate((view) => view.scrollTo(0, view.scrollHeight))
  await M.locator('.details .person', { hasText: 'Tomás' }).click()
  await M.getByRole('menuitem', { name: 'Remove from group' }).click()
  await M.getByRole('dialog').getByRole('button', { name: 'Remove' }).click()
  await until(async () => (await M.locator('.details .person', { hasText: 'Tomás' }).count()) === 0, 'still in the group')
  await mira.button('Close details').click()
  if (talking) {
    await until(async () => (await T.getByTestId('call').count()) === 0, 'the removed person is still in the call')
    await until(() => I.evaluate(() => document.querySelectorAll('.tile').length < 3), 'the removed person is still shown in the call')
    await until(async () => (await I.getByTestId('call-protected').count()) === 1, 'the call isn’t protected after someone was removed')
    await M.getByTestId('small-call').getByRole('button', { name: 'Leave the call' }).click()
    await ines.button('Leave the call').click()
  }
  await mira.say('A surprise for Tomás')
  await ines.sees('A surprise for Tomás')
  await wait(1500)
  check((await T.getByText('A surprise for Tomás').count()) === 0, 'the removed person got the message')
  // What was said until then stays, to be read.
  await T.locator('.blocked', { hasText: 'You’re no longer in this chat.' }).waitFor()
  await tomas.sees('blue pot')
  check((await T.getByRole('textbox', { name: 'Message', exact: true }).count()) === 0, 'the removed person can still write')
  await tomas.button('Back to chats').click()
  // If he's asked back, he doesn't get it through a change of it either, unless Mira wants that.
  await mira.button('Chat details').click()
  await M.locator('.details .row', { hasText: 'Add people' }).click()
  await M.getByLabel('Find people').fill(address('tomas'))
  await M.locator('.dialog .person', { hasText: address('tomas') }).click()
  // It stays for the next one.
  await M.locator('.dialog .person', { hasText: 'Invited' }).waitFor()
  await M.keyboard.press('Escape')
  await M.locator('.dialog').waitFor({ state: 'detached' })
  await mira.button('Close details').click()
  await T.getByRole('button', { name: 'Decline' }).waitFor()
  await menu(mira, 'A surprise for Tomás', 'Edit')
  await M.getByRole('textbox', { name: 'Message', exact: true }).fill('A surprise for Tomás: a boat')
  await mira.button('Save').click()
  await M.getByRole('dialog', { name: /^Send it to Tomás/ }).getByRole('button', { name: 'Cancel' }).click()
  await wait(1500)
  check((await I.getByText('a boat').count()) === 0, 'the change went out all the same')
  await tomas.button('Decline').click()
  await T.getByRole('button', { name: 'Decline' }).waitFor({ state: 'detached' })
})
await step(['C7', 'P5'], 'Someone whom the server puts into a group gets nothing until a person decides', async () => {
  // What a server would do by itself. Here someone's password does it, past the app.
  const api = async (path, body, token) => (await fetch(`${FRONT}/_matrix/client/v3/${path}`, { method: 'POST', headers: { 'content-type': 'application/json', ...(token && { authorization: `Bearer ${token}` }) }, body: JSON.stringify(body) })).json()
  const { access_token: token } = await api('login', { type: 'm.login.password', identifier: { type: 'm.id.user', user: `mira${id}` }, password: PASS, device_id: 'BYHAND1' })
  // The row of the open chat, because what the browser's history says is the one that was opened first.
  const room = await M.locator('.chat-row[aria-current=true]').getAttribute('data-room')
  const put = await api(`rooms/${encodeURIComponent(room)}/invite`, { user_id: address('tomas') }, token)
  // Before anything else: the list of devices is looked at later.
  await api('logout', {}, token)
  if (isRefused(put)) return
  check(!put.errcode, `the server didn’t do it: ${JSON.stringify(put)} ${room}`)
  for (const page of [M, I]) {
    await page.getByTestId('strangers').waitFor()
    check((await page.getByRole('textbox', { name: 'Message', exact: true }).count()) === 0, 'one can still write')
  }
  await picture('mira', '27-put-in-by-the-server')
  await I.getByRole('button', { name: 'I asked, they belong here' }).click()
  await I.getByRole('textbox', { name: 'Message', exact: true }).waitFor()
  await M.getByRole('button', { name: 'Remove them' }).click()
  await mira.say('Just us again')
  await ines.sees('Just us again')
  await T.getByRole('button', { name: 'Decline' }).waitFor({ state: 'detached' })
})
await step(['C9'], 'Disappearing messages go for everyone', async () => {
  const deleted = async () => (await I.getByText('Message deleted').count()) + (await M.getByText('Message deleted').count())
  const before = await deleted()
  await mira.button('Chat details').click()
  await M.locator('.details .row', { hasText: 'Disappearing messages' }).click()
  await M.getByRole('radio', { name: '30 seconds' }).click()
  await mira.button('Close details').click()
  await I.locator('.disappears').waitFor()
  await mira.say('The code is 4711')
  await ines.sees('4711')
  await picture('ines', '18-disappearing-dark')
  await menu(ines, '4711', 'Reply')
  await I.locator('.editing', { hasText: '4711' }).waitFor()
  await I.locator('.bubble', { hasText: '4711' }).waitFor({ state: 'detached', timeout: 45_000 })
  // Whoever was answering it doesn't keep its words above the text box either.
  await I.locator('.editing').waitFor({ state: 'detached', timeout: 5000 })
  await until(async () => (await M.getByText('4711').count()) === 0, 'the sender still sees it', 10_000)
  // That the server deletes it too is B33 in tests/users/bugs.mjs.
  await wait(4000)
  check((await deleted()) === before, 'it says that somebody deleted it')
})
await step(['A6'], 'App lock hides everything and opens with the passcode', async () => {
  const first = async (passcode) => { await M.getByLabel('Your passcode').fill(passcode); await mira.button('Change').click() }
  await settings(mira, 'App lock')
  await M.getByLabel('Passcode', { exact: true }).fill('2718281')
  await M.getByLabel('Again').fill('2718281')
  await mira.button('Turn on').click()
  // What a notification says goes with it, or whoever has the device could read it there.
  if (!phone) {
    await close(mira)
    await settings(mira, 'Notifications')
    await M.evaluate(() => {
      window.notes = []
      window.gone = []
      window.Notification = class { constructor(title, { body }) { window.notes.push(body); this.body = body } close() { window.gone.push(this.body) } static permission = 'granted'; static requestPermission = async () => 'granted' }
      document.hasFocus = () => false
    })
    // Whoever holds the open app for a moment can't do that without the passcode.
    const names = M.getByRole('switch', { name: /Show names/ })
    await names.click()
    await first('1111111')
    await M.locator('.toast', { hasText: 'That passcode isn’t right.' }).waitFor()
    check((await names.getAttribute('aria-checked')) === 'false', 'a wrong passcode shows words in notifications')
    await first('2718281')
    await until(async () => (await names.getAttribute('aria-checked')) === 'true', 'the right passcode changes nothing')
    await tomas.chat('Mira').click()
    await tomas.say('The key lies under the mat')
    await until(() => M.evaluate(() => window.notes.some((note) => note.includes('under the mat'))), 'no notification came')
    await close(mira)
    await settings(mira, 'App lock')
    const after = M.getByLabel('Lock after')
    await after.selectOption('1')
    await M.waitForTimeout(300)
    check((await M.getByLabel('Your passcode').count()) === 0 && (await after.inputValue()) === '1', 'locking sooner asks for the passcode')
    await after.selectOption('60')
    await M.getByLabel('Your passcode').waitFor()
    check((await after.inputValue()) === '1', 'it locks later without the passcode')
    await first('2718281')
    await until(async () => (await after.inputValue()) === '60', 'the right passcode changes nothing')
    await after.selectOption('5')
  }
  await mira.button('Lock now').click()
  await M.getByRole('heading', { name: 'Locked.' }).waitFor()
  if (!phone) await until(() => M.evaluate(() => window.gone.some((note) => note.includes('under the mat'))), 'a notification shows words while the app is locked')
  check((await M.locator('.bubble, .chat-row, .toast').count()) === 0, 'chats, or words about them, show while locked')
  await picture('mira', '19-locked')
  await M.reload()
  await M.getByLabel('Passcode').fill('1111111')
  await mira.button('Unlock').click()
  await M.locator('.field-error').waitFor()
  await M.getByLabel('Passcode').fill('2718281')
  await mira.button('Unlock').click()
  await mira.chat('Tomás').waitFor({ timeout: 40_000 })
  // The computer sleeps for a night while a voice message is being recorded. Its clock goes on, its timers don't.
  await mira.chat('Tomás').click()
  await M.evaluate(() => {
    const ask = MediaDevices.prototype.getUserMedia
    window.tracks = []
    MediaDevices.prototype.getUserMedia = async function (want) {
      const stream = await ask.call(this, want)
      window.tracks.push(...stream.getTracks())
      return stream
    }
  })
  await mira.button('Record a voice message').click()
  await M.getByText('Recording', { exact: true }).waitFor()
  const seen = await M.evaluate(() => {
    const now = Date.now
    Date.now = () => now() + 8 * 3_600_000
    dispatchEvent(new PointerEvent('pointerdown'))
    return new Promise((done) => requestAnimationFrame(() => { Date.now = now; done(document.querySelectorAll('.bubble, .chat-row').length) }))
  })
  check(seen === 0, 'the first press after a long sleep shows the chats')
  await M.getByRole('heading', { name: 'Locked.' }).waitFor()
  await until(() => M.evaluate(() => window.tracks.length > 0 && window.tracks.every((one) => one.readyState === 'ended')), 'the microphone stays on behind the lock')
  const open = async () => {
    await M.getByRole('heading', { name: 'Locked.' }).waitFor()
    await M.getByLabel('Passcode').fill('2718281')
    await mira.button('Unlock').click()
    await mira.chat('Tomás').waitFor({ timeout: 40_000 })
  }
  await open()
  // A phone ends the page of an app that nobody looks at. The page that comes later doesn't know since when.
  await M.reload()
  await open()
  // Somebody sets the clock back, and nobody touches the app for a whole day by it.
  await M.evaluate(() => { const now = Date.now; Date.now = () => now() - 3_600_000 })
  await open()
})
await step(['P7'], 'The protection screen follows the live state', async () => {
  await settings(mira, 'Protection')
  const row = (text) => M.locator('.settings .row', { hasText: text })
  await row('App lock is on').getByText('Yes').waitFor()
  await row('This device is approved').getByText('Yes').waitFor()
  await row('The way to the server is encrypted').getByText(SERVER.startsWith('https:') ? 'Yes' : 'No', { exact: true }).waitFor()
  await picture('mira', '20-protection')
  await mira.button('Back to settings').click()
  await picture('mira', '21-settings')
  // A new recovery key takes the account's password, also with app lock on.
  await turn(mira, 'Account')
  await M.locator('.settings .row', { hasText: 'Make a new recovery key' }).click()
  await M.getByLabel('Your password').waitFor()
  await mira.button('Cancel').click()
  await mira.button('Back to settings').click()
  // A window that a busy computer leaves in the background for a while would lock itself.
  await turn(mira, 'App lock')
  await mira.button('Turn app lock off').click()
  // Someone who finds the app open can't.
  await M.getByLabel('Your passcode').fill('1111111')
  await mira.button('Turn off').click()
  await M.locator('.toast', { hasText: 'That passcode isn’t right.' }).waitFor()
  await M.getByLabel('Your passcode').fill('2718281')
  await mira.button('Turn off').click()
  await M.locator('.toast', { hasText: 'App lock is off' }).waitFor()
  await close(mira)
})
// By itself: before, a missing list left the app locked for every step after it.
await step(['U6'], 'The licences are there', async () => {
  await settings(mira, 'Protection')
  await mira.button('Back to settings').click()
  await M.locator('.settings .row', { hasText: 'Licences' }).click()
  const list = M.locator('.licences')
  await until(async () => (await list.textContent()).includes('vodozemac'), 'the licence list is empty').catch(async (problem) => { throw new Error(`${problem.message}: ${(await list.textContent()).slice(0, 80)}`) })
  await mira.button('Back to settings').click()
  await close(mira)
})
await step(['A2', 'P6'], 'A second device is approved with the recovery key and reads the history', async () => {
  const second = (people.second = await person(`mira2${id}`, PHONE))
  await second.signIn(`mira${id}`, PASS)
  await picture('second', '22-approve')
  await second.page.getByLabel('Recovery key').fill('EsTx wrong key')
  await second.button('Approve with the key').click()
  await second.page.locator('.field-error').waitFor()
  await second.page.getByLabel('Recovery key').fill(key)
  await second.button('Approve with the key').click()
  await second.chat('Tomás').click({ timeout: 40_000 })
  // A quote doesn't bring what it quotes: asking the server for it would say who answers what.
  await until(async () => {
    await second.page.locator('.timeline').evaluate((view) => { view.scrollTop = 0 })
    return (await second.page.locator('.message:not(:has(.quoted)) .bubble', { hasText: 'Did you find the boat?' }).count()) > 0
  }, 'the beginning of the chat didn’t come', 40_000)
  await second.say('Sent from my new phone')
  // On a phone, the open chat covers the list.
  if (await tomas.chat('Mira').isVisible()) await tomas.chat('Mira').click()
  await tomas.sees('Sent from my new phone')
  await until(async () => (await second.page.getByText(/doesn’t have the key|around the time you were added/).count()) === 0, 'some history is missing')
})
await step(['A3'], 'The device list renames and removes a device', async () => {
  await settings(mira, 'Devices')
  await until(async () => (await M.locator('.settings .card').count()) === 2, 'there should be two devices')
  await picture('mira', '23-devices')
  const other = M.locator('.settings .card').nth(1)
  await other.getByRole('button', { name: 'Rename' }).click()
  await M.getByRole('textbox', { name: 'Name', exact: true }).fill('Old phone')
  await mira.button('Save').click()
  await M.locator('.settings .card', { hasText: 'Old phone' }).getByRole('button', { name: 'Remove' }).click()
  await M.getByLabel('Your password').fill(PASS)
  await M.getByRole('dialog', { name: 'Remove Old phone?' }).getByRole('button', { name: 'Remove' }).click()
  await until(async () => (await M.locator('.settings .card').count()) === 1, 'the device is still there')
  await people.second.button('Sign in').waitFor({ timeout: 30_000 })
  check((await people.second.page.getByLabel('Server', { exact: true }).inputValue()) !== '', 'whoever was signed out by the server has to look for its address')
  await close(mira)
  await people.second.app.close()
  delete people.second
})
await step(['C2'], 'Blocking hides someone and can be undone', async () => {
  await invite(ines, 'tomas', 'Tomás')
  await ines.say('Tomás, call me')
  await tomas.button('Back to chats').click()
  await tomas.button('Accept').click()
  await tomas.sees('call me')
  await tomas.button('Chat details').click()
  await T.locator('.details .row', { hasText: 'Block' }).click()
  await T.getByText('This chat goes from your devices').waitFor()
  await T.getByText('they see that you left this chat').waitFor()
  await tomas.button('Block').click()
  await until(async () => (await T.locator('.chat-row', { hasText: 'Ines Okafor' }).count()) === 0, 'the chat is still there')
  // What the question said is what happens.
  await I.getByText('left this chat').waitFor()
  await settings(tomas, 'Blocked people')
  await T.locator('.person', { hasText: `ines${id}` }).click()
  await T.getByRole('dialog', { name: 'Unblock?' }).getByRole('button', { name: 'Unblock' }).click()
  await T.getByText('You haven’t blocked anyone.').waitFor()
  await close(tomas)
})
const network = (meddler = await proxy(SERVER))
await step(['C3', 'U3'], 'Without a connection messages wait, and go out when it’s back', async () => {
  const olaf = (people.olaf = await person(`olaf${id}`, PHONE, network.url))
  await olaf.keepRecovery(await olaf.register(`olaf${id}`, 'Olaf Brandt', PASS))
  await invite(olaf, 'ines', 'Ines')
  await olaf.say('Is the harbour open?')
  await ines.button('Accept').click()
  await ines.sees('Is the harbour open?')
  network.cut()
  await olaf.say('Never mind, I see the lights')
  await olaf.page.getByLabel('Waiting for a connection').or(olaf.page.getByLabel('Sending')).first().waitFor()
  await olaf.button('Back to chats').click()
  await olaf.page.locator('.offline').waitFor({ timeout: 60_000 * SLOW })
  await picture('olaf', '24-offline')
  check((await I.getByText('Never mind').count()) === 0, 'it went out without a connection')
  network.mode = 'off'
  await ines.sees('Never mind, I see the lights')
  await olaf.page.locator('.offline').waitFor({ state: 'detached', timeout: 60_000 * SLOW })
})
await step(['P3'], 'A server that withholds, strips or swaps keys gets no classical message out of the app', async () => {
  const olaf = (people.olaf ??= await person(`olaf${id}`, PHONE, network.url))
  if (only) await olaf.keepRecovery(await olaf.register(`olaf${id}`, 'Olaf Brandt', PASS))
  for (const mode of ['withhold', 'strip', 'swap', 'outage', 'nobody', 'bare']) {
    // Every time a new person, so that new keys have to be fetched.
    const name = `eve${mode}`
    const other = await person(`${name}${id}`, PHONE)
    await other.keepRecovery(await other.register(`${name}${id}`, `Eve ${mode}`, PASS))
    network.mode = mode
    const [before, claims] = [network.toDevices.length, network.claims]
    await olaf.button('New chat').first().click()
    await olaf.page.getByLabel('Find people').fill(address(name))
    await olaf.page.locator('.person', { hasText: address(name) }).click()
    // Until they accept, their address stands there.
    const title = (words) => olaf.page.locator('.conversation-title', { hasText: words })
    const called = async () => { for (const words of [`Eve ${mode}`, `${name}${id}`]) if (await title(words).count()) return words }
    await until(async () => await called() || await olaf.page.locator('.dialog .field-error').count(), 'neither a chat nor a reason', 45_000)
    const opened = Boolean(await called())
    if (opened) {
      // Not the one of the server before this one.
      await olaf.page.locator('.toast').waitFor({ state: 'detached' })
      await olaf.say(`secret for ${mode}`)
      // A server that is away for a moment gets the message later, with the right keys. From any other it's refused.
      if (mode === 'outage') await olaf.page.getByLabel('Waiting for a connection').first().waitFor()
      else await olaf.page.locator('.toast', { hasText: 'Not sent' }).waitFor()
      const messages = network.messages
      await olaf.shot(join(out, `25-${mode}-sender.png`))
      await other.button('Accept').click()
      await wait(1500)
      check(network.messages === messages, `${mode}: something was sent`)
      check(network.claims > claims, 'the test never got to meddle with a key')
      check((await other.page.getByText(`for ${mode}`).count()) === 0, `${mode}: the message could be read`)
      await other.shot(join(out, `25-${mode}.png`))
      await olaf.button('Back to chats').click()
    } else {
      await olaf.shot(join(out, `25-${mode}.png`))
      await close(olaf)
    }
    console.log(`     ${mode}: ${opened ? 'opened' : 'refused'}, ${network.claims - claims} claims`)
    const sent = network.toDevices.slice(before)
    const wrong = sent.filter(({ kind, algorithm }) => kind === 'm.room.encrypted' ? algorithm !== ALGORITHM : !/withheld|verification|room_key_request|secret/.test(kind))
    check(wrong.length === 0, `${mode}: went out as ${JSON.stringify(wrong)}`)
    network.mode = 'off'
    if (opened) {
      // An honest server again: the same chat works.
      await olaf.chat((await olaf.chat(`Eve ${mode}`).count()) ? `Eve ${mode}` : `${name}${id}`).click()
      await olaf.say(`honest ${mode}`)
      await other.page.locator('.bubble', { hasText: `honest ${mode}` }).waitFor({ timeout: 90_000 })
      if (mode === 'outage') await other.page.locator('.bubble', { hasText: 'secret for outage' }).waitFor()
      await olaf.button('Back to chats').click()
    }
    await other.app.close()
  }
})
await step(['P3', 'P7'], 'A server that shows no certificates: nothing is sent, and the app says why', async () => {
  const hiding = await proxy(SERVER)
  hiding.mode = 'bare'
  const ulla = (people.ulla = await person(`ulla${id}`, DESKTOP, hiding.url))
  await ulla.keepRecovery(await ulla.register(`ulla${id}`, 'Ulla Berg', PASS))
  await ulla.button('New chat').first().click()
  await ulla.page.getByLabel('Find people').fill(address('tomas'))
  await ulla.page.locator('.person', { hasText: address('tomas') }).click()
  await ulla.page.locator('.dialog .field-error', { hasText: 'must update Nacre' }).waitFor()
  await close(ulla)
  // Others don't see Ulla's own certificate either, as far as the app can tell. It asks three times first.
  await settings(ulla, 'Protection')
  await ulla.page.locator('.settings .row', { hasText: 'Others can see your security keys' }).getByText('No', { exact: true }).waitFor({ timeout: 150_000 })
  await picture('ulla', '25-certificate-hidden')
  await close(ulla)

  // The steps before may have left a chat open on the phone.
  if (await tomas.button('Back to chats').isVisible()) await tomas.button('Back to chats').click()
  await invite(tomas, 'ulla', 'Ulla')
  await tomas.say('Can you read this?')
  await ulla.button('Accept').click()
  await ulla.page.getByTestId('keys-missing').waitFor()
  await picture('ulla', '25-needs-update')
  check((await ulla.page.getByRole('textbox', { name: 'Message', exact: true }).count()) === 0, 'one can still write')
  check(hiding.messages === 0 && hiding.toDevices.every(({ kind }) => kind !== 'm.room.encrypted'), 'something was sent')
  await tomas.button('Back to chats').click()

  // The server tells the truth again. Whoever opens the chat looks for the keys once more.
  hiding.mode = 'off'
  await ulla.page.reload()
  await ulla.chat('Tomás').click()
  await ulla.say('Now I can')
  await tomas.chat('Ulla').click()
  await tomas.sees('Now I can')
  await tomas.button('Back to chats').click()
  await ulla.app.close()
  delete people.ulla
  hiding.close()
})
await step(['P5', 'C4'], 'A server can’t put its own words into a quote', async () => {
  const olaf = (people.olaf ??= await person(`olaf${id}`, PHONE, network.url))
  if (only) await olaf.keepRecovery(await olaf.register(`olaf${id}`, 'Olaf Brandt', PASS))
  const vera = await person(`vera${id}`, PHONE)
  await vera.keepRecovery(await vera.register(`vera${id}`, 'Vera Lund', PASS))
  await invite(olaf, 'vera', 'Vera')
  await olaf.say('Hello Vera')
  await vera.button('Accept').click()
  await vera.sees('Hello Vera')
  // Olaf is away for a while, so that the server decides what he gets of it.
  network.cut()
  await vera.say('Bring the spare key')
  await vera.sees('Bring the spare key')
  // So many that the quoted message doesn't come along when Olaf's app loads the page before the newest.
  for (let line = 1; line <= 90; line++) await vera.say(`Line ${line}`)
  await vera.sees('Line 90')
  await vera.page.locator('.timeline').evaluate((view) => { view.scrollTop = 0 })
  await menu(vera, 'Bring the spare key', 'Reply')
  await vera.say('Yes, do that')
  await until(async () => (await vera.page.locator('[data-state=sending], [data-state=waiting]').count()) === 0, 'not everything was sent', 60_000)
  network.mode = 'forge'
  const reply = olaf.page.locator('.bubble', { hasText: 'Yes, do that' })
  await reply.waitFor({ timeout: 90_000 })
  // The server isn't even asked for that one message, because it would learn who answers what. A tap
  // on the quote loads page after page until the message is there.
  await wait(3000)
  await reply.locator('.quoted').click()
  await olaf.page.locator('.message:not(:has(.quoted)) .bubble', { hasText: 'Bring the spare key' }).waitFor({ timeout: 40_000 })
  await until(async () => (await olaf.page.locator('.quoted', { hasText: 'Bring the spare key' }).count()) > 0, 'the quote stayed empty')
  check(network.forged === 0, 'the server was asked for the quoted message')
  check(!(await olaf.page.locator('.timeline').textContent()).includes('Send the money'), 'the forged words are shown')
  await olaf.shot(join(out, '27-forged-quote.png'))
  network.mode = 'off'
  await olaf.button('Back to chats').click()
  await vera.app.close()
})
await step(['V4', 'P5'], 'A call key that got lost on the way is asked for again', async () => {
  const olaf = (people.olaf ??= await person(`olaf${id}`, PHONE, network.url))
  if (only) await olaf.keepRecovery(await olaf.register(`olaf${id}`, 'Olaf Brandt', PASS))
  const nora = await person(`nora${id}`, DESKTOP)
  await nora.keepRecovery(await nora.register(`nora${id}`, 'Nora Vik', PASS))
  await invite(olaf, 'nora', 'Nora')
  await olaf.say('Hello Nora')
  await nora.button('Accept').click()
  await nora.sees('Hello Nora')
  await nora.button('Video call').click()
  const answer = olaf.button('Answer')
  await answer.waitFor()
  // The server says that it took Olaf's keys, and throws them away.
  const lost = network.lost
  network.mode = 'lose'
  await answer.click()
  await nora.page.locator('.tile').nth(1).waitFor()
  await olaf.page.getByTestId('call-protected').waitFor()
  await wait(3000)
  check(network.lost > lost, 'no key was lost')
  check((await nora.page.getByTestId('call-protected').count()) === 0, 'the call looks whole, but a key is missing')
  network.mode = 'off'
  await nora.page.getByTestId('call-protected').waitFor()
  await until(() => nora.page.evaluate(() => [...document.querySelectorAll('.tile video')].filter((video) => video.videoWidth > 0).length === 2), 'the picture didn’t arrive')
  await nora.button('Leave the call').click()
  await olaf.button('Leave the call').waitFor({ state: 'detached' })
  await nora.app.close()
})
await step(['P5', 'C2'], 'Someone whom the server slips into a chat for two is seen, and gets nothing', async () => {
  await M.locator('.chat-row', { has: M.locator('b', { hasText: 'Tomás Reyes' }) }).click()
  // What a server would do by itself. Here someone's password does it, past the app.
  const api = async (path, body, token) => (await fetch(`${FRONT}/_matrix/client/v3/${path}`, { method: 'POST', headers: { 'content-type': 'application/json', ...(token && { authorization: `Bearer ${token}` }) }, body: JSON.stringify(body) })).json()
  const { access_token: token } = await api('login', { type: 'm.login.password', identifier: { type: 'm.id.user', user: `mira${id}` }, password: PASS, device_id: 'BYHAND1' })
  const direct = await (await fetch(`${FRONT}/_matrix/client/v3/user/${encodeURIComponent(address('mira'))}/account_data/m.direct`, { headers: { authorization: `Bearer ${token}` } })).json()
  const [room] = direct[address('tomas')]
  if (isRefused(await api(`rooms/${encodeURIComponent(room)}/invite`, { user_id: address('ines') }, token))) return void await api('logout', {}, token)
  await M.locator('.conversation-title', { hasText: '3 people' }).waitFor()
  await mira.say('Only for Tomás')
  await M.locator('.toast', { hasText: 'this chat is for two' }).waitFor()
  await mira.shot(join(out, '28-third-person.png'))
  await mira.button('Chat details').click()
  await M.locator('.details .person', { hasText: 'Ines' }).click()
  await M.getByRole('menuitem', { name: 'Take back the invitation' }).click()
  await M.getByRole('dialog').getByRole('button', { name: 'Take it back' }).click()
  await until(async () => (await M.locator('.conversation-title', { hasText: '3 people' }).count()) === 0, 'still three people')
  await mira.button('Close details').click()
  await M.getByRole('textbox', { name: 'Message', exact: true }).fill('')
  await mira.say('Only for Tomás, again')
  // Its chat moves to the top of the list with it, and a tap a moment earlier hits the one that was there.
  await tomas.page.locator('.chat-list .chat-row', { hasText: 'Only for Tomás, again' }).click()
  await tomas.sees('Only for Tomás, again')
  await tomas.button('Back to chats').click()
  // Very many things that no app shows, sent by anybody in the chat, don't make it look empty.
  // A server with its limits on lets nobody send that many, and Mira still has a lot to say after this.
  let left = process.env.NACRE_TEST_REAL_SERVER ? 90 : 500
  await Promise.all(Array.from({ length: 10 }, async () => {
    while (left-- > 0) {
      const sent = await fetch(`${FRONT}/_matrix/client/v3/rooms/${encodeURIComponent(room)}/send/example.unseen/${id}-${left}`, { method: 'PUT', headers: { 'content-type': 'application/json', authorization: `Bearer ${token}` }, body: '{}' })
      if (sent.status === 429) left = 0
      else check(sent.ok, `the server refused it: ${sent.status}`)
    }
  }))
  await api('logout', {}, token)
  await M.reload()
  await mira.chat('Tomás Reyes').click()
  await mira.sees('Only for Tomás, again')
})
await step(['A5', 'A2'], 'Someone starts over without a recovery key: nothing goes to them until they’re accepted', async () => {
  const noor = (people.noor = await person(`noor${id}`, PHONE))
  await noor.keepRecovery(await noor.register(`noor${id}`, 'Noor Haddad', PASS))
  await invite(mira, 'noor', 'Noor')
  await mira.say('Before the change')
  await noor.button('Accept').click()
  await noor.sees('Before the change')
  const again = (people.again = await person(`noor2${id}`, PHONE))
  await again.signIn(`noor${id}`, PASS)
  await again.button('I have neither').click()
  await again.page.getByLabel('Your password').fill('not my password')
  await again.button('Start over').click()
  await again.page.locator('.field-error').waitFor()
  await again.page.getByLabel('Your password').fill(PASS)
  await again.button('Start over').click()
  await again.button('Create recovery key').click()
  await again.page.getByTestId('recovery-key').waitFor()
  const parts = await again.page.getByTestId('recovery-key').locator('span').allTextContents()
  await again.keepRecovery(parts.join(' '))
  await M.getByTestId('identity-changed').waitFor()
  await picture('mira', '26-identity-changed')
  check((await M.getByRole('textbox', { name: 'Message', exact: true }).count()) === 0, 'one can still write')
  await M.getByRole('button', { name: 'I asked them' }).click()
  await mira.say('After the change')
  await again.chat('Mira').click()
  await again.sees('After the change')
  check((await again.page.getByText('Before the change').count()) === 0, 'the new identity can read what came before')
  // The device that somebody starts over without hears that it could have been somebody else.
  await noor.page.getByRole('heading', { name: 'Your security keys were replaced.' }).waitFor()
  for (const who of ['noor', 'again']) {
    await people[who].app.close()
    delete people[who]
  }
})
await step(['A2', 'A5', 'SEEN'], 'Someone saw the recovery key: new keys, the old one opens nothing, the history stays', async () => {
  const rune = await person(`rune${id}`, PHONE)
  const old = await rune.register(`rune${id}`, 'Rune Dahl', PASS)
  await rune.keepRecovery(old)
  await invite(mira, 'rune', 'Rune')
  await mira.say('Written before the new keys')
  await rune.button('Accept').click()
  await rune.sees('Written before the new keys')
  await rune.button('Back to chats').click()
  await settings(rune, 'Account')
  await rune.page.getByRole('button', { name: 'Someone saw my recovery key' }).click()
  await rune.page.getByLabel('Your password').fill(PASS)
  await rune.button('Get new keys').click()
  await rune.button('Create recovery key').click()
  await rune.page.getByTestId('recovery-key').waitFor()
  const fresh = (await rune.page.getByTestId('recovery-key').locator('span').allTextContents()).join(' ')
  check(fresh !== old, 'the recovery key is the same')
  await rune.keepRecovery(fresh)
  await M.getByTestId('identity-changed').waitFor()
  await M.getByRole('button', { name: 'I asked them' }).click()
  await mira.say('Written after the new keys')
  await rune.chat('Mira').click()
  await rune.sees('Written after the new keys')
  await rune.sees('Written before the new keys')
  const next = await person(`rune2${id}`, PHONE)
  await next.signIn(`rune${id}`, PASS)
  await next.page.getByLabel('Recovery key').fill(old)
  await next.button('Approve with the key').click()
  await next.page.locator('.field-error').waitFor()
  await next.page.getByLabel('Recovery key').fill(fresh)
  await next.button('Approve with the key').click()
  await next.page.getByRole('heading', { name: 'Chats' }).waitFor()
  await next.chat('Mira').click()
  await next.sees('Written before the new keys')
  await next.app.close()
  await rune.app.close()
})
await step(['C2', 'C5', 'C7'], 'Decline an invitation, load a long history, a group picture, leave a group', async () => {
  await mira.button('New chat').first().click()
  await M.locator('.row', { hasText: 'New group' }).click()
  await M.getByLabel('Find people').fill(address('tomas'))
  await M.locator('.person', { hasText: address('tomas') }).click()
  await M.getByRole('button', { name: 'Next' }).click()
  await M.getByLabel('Group name').fill('Log book')
  await mira.button('Create group').click()
  await M.locator('.conversation-title', { hasText: 'Log book' }).waitFor()
  await T.getByTestId('invite').locator('b', { hasText: 'Log book' }).waitFor()
  await tomas.button('Decline').click()
  await until(async () => (await T.getByTestId('invite').count()) === 0, 'the invitation is still there')
  // It's the second one from her that he refuses, so the app asks whether he wants to block her.
  const block = T.getByRole('dialog', { name: 'Block Mira' })
  if (await block.waitFor({ timeout: 20_000 }).then(() => true, () => false)) await block.getByRole('button', { name: 'Cancel' }).click()
  await mira.button('Chat details').click()
  await M.locator('.details input[type=file]').setInputFiles(file('pier.jpg'))
  await M.locator('.details .avatar img').first().waitFor()
  // In a narrow window the details lie over the chat.
  await mira.button('Close details').click()
  for (let day = 1; day <= 70; day++) await mira.say(`Entry ${day}`)
  // A slow phone still takes the last ones from the page when all are typed.
  await mira.sees('Entry 70')
  await until(async () => (await M.locator('[data-state=sending], [data-state=waiting]').count()) === 0, 'not everything was sent', 60_000)
  await M.reload()
  await mira.chat('Log book').click()
  await mira.sees('Entry 70')
  await until(async () => {
    await M.locator('.timeline').evaluate((view) => { view.scrollTop = 0 })
    return (await M.locator('.bubble .body').allTextContents()).includes('Entry 1')
  }, 'the first entry didn’t load', 60_000)
  const order = await M.locator('.bubble .body').allTextContents()
  check(order.join() === Array.from({ length: 70 }, (_, at) => `Entry ${at + 1}`).join(), `the order is wrong: ${order.slice(0, 5)}`)
  await mira.button('Chat details').click()
  await M.locator('.details .row', { hasText: 'Leave group' }).click()
  await mira.button('Leave').click()
  await until(async () => (await M.locator('.chat-row', { hasText: 'Log book' }).count()) === 0, 'the group is still there')
})
await step(['U2'], 'Reduced motion is respected', async () => {
  await M.emulateMedia({ reducedMotion: 'reduce' })
  const longest = await M.evaluate(() => Math.max(...[...document.querySelectorAll('*')].map((one) => parseFloat(getComputedStyle(one).animationDuration) || 0)))
  check(longest < 0.01, `something still moves for ${longest} s`)
  await M.emulateMedia({ reducedMotion: null })
})
await step(['U2'], 'The keyboard alone opens a chat, writes and leaves', async () => {
  await M.keyboard.press('Escape')
  await M.keyboard.press('Control+k')
  await M.keyboard.type('Tom')
  await wait(500)
  await M.keyboard.press('ArrowDown')
  await until(() => M.evaluate(() => document.activeElement?.classList.contains('chat-row')), 'the chat can’t be reached')
  await M.keyboard.press('Enter')
  await M.getByRole('textbox', { name: 'Message', exact: true }).waitFor()
  await until(() => M.evaluate(() => document.activeElement?.tagName === 'TEXTAREA'), 'the message field isn’t focused')
  await M.keyboard.type('Typed without a mouse')
  await M.keyboard.press('Enter')
  await mira.sees('Typed without a mouse')
  const unnamed = await M.evaluate(() => [...document.querySelectorAll('button, input, textarea, select')].filter((one) => !(one.textContent.trim() || one.getAttribute('aria-label') || one.labels?.length || one.hidden)).map((one) => one.outerHTML.slice(0, 120)))
  check(unnamed.length === 0, `controls without a name: ${unnamed}`)
})
await step(['C2', 'P5'], 'Someone who takes another contact’s name is told apart', async () => {
  await invite(mira, 'ines', 'Ines')
  await M.locator('.conversation-title small', { hasText: address('ines') }).waitFor()
  await ines.button('Accept').click()
  await I.locator('.conversation-title', { hasText: address('mira') }).waitFor()
  await ines.say('It’s me')
  await mira.sees('It’s me')
  const name = async (now) => {
    await settings(ines)
    await I.locator('.profile-row').click()
    // The name so far arrives a moment later, and would take the place of the new one.
    await until(async () => (await I.getByLabel('Name', { exact: true }).inputValue()) !== '', 'the name so far isn’t there')
    await I.getByLabel('Name', { exact: true }).fill(now)
    await ines.button('Save').click()
    await I.getByText('Saved').last().waitFor()
    await close(ines)
  }
  await name('tomás  Reyes')
  await M.locator('.note', { hasText: `is now called tomás Reyes (${address('ines')})` }).waitFor()
  // What a search still shows of his says it, too.
  for (const who of ['ines', 'tomas']) await M.locator('.chat-row .address', { hasText: address(who) }).first().waitFor()
  await M.locator('.conversation-title small', { hasText: address('ines') }).waitFor()
  await picture('mira', '30-same-name')
  await name('Ines Okafor')
  await until(async () => (await M.locator('.chat-row .address').count()) === 0, 'the addresses stay')
})
await step(['A1'], 'Change the password, sign out, sign in with it, delete the account', async () => {
  await settings(ines, 'Account')
  await I.getByLabel('Password now').fill('wrong wrong wrong')
  await I.getByLabel('New password').fill('another long phrase')
  await I.getByLabel('Again').fill('another long phrase')
  await ines.button('Change password').click()
  await I.getByText('That isn’t your password.').waitFor()
  await I.getByLabel('Password now').fill(PASS)
  await ines.button('Change password').click()
  await I.getByText('Your password is changed').waitFor()
  await ines.button('Back to settings').click()
  await turn(ines, 'Sign out')
  await I.getByText('Older ones don’t come back.').waitFor()
  await ines.button('Sign out').last().click()
  await ines.button('Sign in').waitFor()
  check((await I.getByLabel('Server').inputValue()) === '' && await I.evaluate(() => !localStorage['recent-emoji']), 'something of the account stays after signing out')
  await ines.signIn(`ines${id}`, 'another long phrase')
  await ines.button('Sign out').click(); await wait(400)
  await ines.button('Sign out').last().click()
  await ines.button('Sign in').waitFor()
  await settings(tomas, 'Account')
  await T.locator('.row', { hasText: 'Delete account' }).click()
  await T.getByLabel('Your password').fill(PASS)
  await tomas.button('Delete for good').click()
  await tomas.button('Create account').waitFor()
})
await step(['U2'], 'Every screen above can be read with weak eyes and with a screen reader (axe)', async () => {
  check(unfair.size === 0, [...unfair].map(([what, where]) => `${where}: ${what}`).join(' | '))
})
await step(['U3'], 'Nothing went wrong in the background', async () => {
  // A frame can arrive a moment before its key. That is expected, and so is a line that ends because
  // someone hung up.
  const problems = Object.entries(people).flatMap(([who, one]) => one.problems.filter((line) => !/missing key at index|InvalidKey: Decryption failed|ERR_CONNECTION|ERR_EMPTY|leave request while trying to|User-Initiated Abort/.test(line)).map((line) => `${who}: ${line}`))
  check(problems.length === 0, problems.join(' | '))
})

for (const one of Object.values(people)) await one.app.close()
network.close()
const failed = results.filter((one) => !one.passed)
writeFileSync(join(out, 'result.json'), JSON.stringify({ at: new Date().toISOString(), where: { android: 'One person used the app on an Android emulator, the others Chromium (Electron) on Linux.', ios: 'One person used the app on an iPhone simulator, the others Chromium (Electron) on a Mac.', desktop: 'One person used the desktop app on Linux, which has no calls there.' }[phone], passed: results.length - failed.length, failed: failed.length, steps: results }, null, 2) + '\n')
console.log(`\n${results.length - failed.length} passed, ${failed.length} failed. Evidence: ${out}`)
rmSync(scratch, { recursive: true, force: true })
process.exit(failed.length ? 1 : 0)
