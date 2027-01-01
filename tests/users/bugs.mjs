// Every bug that was found, as a few steps. The fixed ones have to stay away: with any of them there
// this ends with an error.
//
//     node tests/users/bugs.mjs --out <folder> [--only B1,B4] [--offset 100]
//
// Each says `there: true` when the bug shows. BUGS.md in the project's folder tells more about each.
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { parseArgs } from 'node:util'
import { cast } from './cast.mjs'
import { until, wait } from './dice.mjs'
import { file, settings, unlock } from './moves.mjs'
import { PASSWORD } from './people.mjs'

const box = async (g) => (await g.look()).draft
const type = async (g, text) => { await g.field.click(); await g.page.keyboard.type(text) }
const texts = async (g) => (await g.messages()).map((one) => one.text)
const settled = (g) => until(async () => (await g.messages()).every((one) => one.state === 'sent' && (one.event || !one.own)), 30_000)

/** Writes, and waits until the server has it. */
const post = async (g, room, text) => { await g.move('say', { room, text }); await until(async () => (await g.messages()).findLast((one) => one.text === text)?.event, 30_000) }

/** Many short messages, straight from the engine. */
const many = (g, room, count, word) => g.page.evaluate(async ([room, count, word]) => {
  await window.ear.run('timeline.open', { room })
  for (let n = 1; n <= count; n++) await window.ear.run('timeline.send', { room, text: `${word} ${n}`, mentions: [] })
}, [room, count, word])

/**
 * Answers for a while in the engine's place, on this device's page: `error` and `ok` instead of doing it, `with` changes what
 * the engine says, `wait` lets it begin later, and `hold` keeps the answer back until `honest`, also one of the test's own. `say` is something that the engine would say by itself.
 */
const tamper = async (g, rules) => {
  await g.page.evaluate((rules) => {
    // `lines` can have put its own in this place.
    const { prototype } = WebSocket.real ?? WebSocket, { send } = prototype, held = []
    window.tampered = { held, back: () => { prototype.send = send; for (const go of held.splice(0)) go() } }
    prototype.send = function (text) {
      const { id, command, args } = typeof text === 'string' && text.startsWith('{"id"') ? JSON.parse(text) : {}, rule = rules[command]
      // What the test itself asks has numbers of its own.
      if (!rule || id >= 1e9) return send.call(this, text)
      if (rule.wait) return void setTimeout(() => send.call(this, text), rule.wait)
      const answer = (said) => this.dispatchEvent(new MessageEvent('message', { data: JSON.stringify({ id, ...said }) }))
      if (rule.hold) {
        const said = rule.error || rule.ok ? Promise.resolve(rule.error ? { error: rule.error } : { ok: rule.ok }) : window.ear.run(command, args).then((ok) => ({ ok }), ({ message }) => ({ error: { code: 'unknown', message } }))
        return held.push(() => said.then(answer))
      }
      if (rule.with) window.ear.run(command, args).then((ok) => answer({ ok: { ...ok, ...rule.with } }), ({ message }) => answer({ error: { code: 'unknown', message } }))
      else setTimeout(() => answer(rule.error ? { error: rule.error } : { ok: rule.ok }), 50)
    }
  }, rules)
  return {
    held: () => g.page.evaluate(() => window.tampered.held.length),
    honest: () => g.page.evaluate(() => window.tampered.back()),
    say: (event, data) => g.page.evaluate(([event, data]) => window.ear.say(event, data), [event, data]),
  }
}
const ask = async (g, command, args = {}) => {
  const once = (command, args) => g.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => ({ error: error.message, code: error.code })), [command, args])
  const said = await once(command, args)
  // Nobody has looked into the chat on this device since the app started.
  if (said.code !== 'not_found' || command !== 'timeline.send') return said
  await once('timeline.open', { room: args.room })
  return once(command, args)
}
/** Keeps what the page would notify of in `notes`. The switch in the open settings is on afterwards. */
const listens = async (g) => {
  await g.page.evaluate(() => { window.notes = []
    window.Notification = class { static permission = 'granted'; static requestPermission = async () => 'granted'; constructor(title, { body, tag, silent }) { for (const one of window.notes) if (tag && one.tag === tag) one.closed = true; Object.assign(this, { body, tag, silent: Boolean(silent), closed: false }); window.notes.push(this) } close() { this.closed = true } } })
  await wait(500); const one = g.page.getByRole('switch').first(); if (await one.getAttribute('aria-checked') !== 'true') { await one.click(); await wait(800) }
}
/** The browser makes up one camera only. This is another one, until it's `window.gone`, or `window.taken` by another program. */
const secondCamera = (g) => g.page.evaluate(() => {
  const media = navigator.mediaDevices, open = media.getUserMedia.bind(media), list = media.enumerateDevices.bind(media); window.opened = []
  media.enumerateDevices = async () => [...await list(), ...(window.gone ? [] : [{ deviceId: 'second', groupId: 'second', kind: 'videoinput', label: 'Camera on a cable' }])]
  media.getUserMedia = async (wish) => {
    const id = (one) => one?.deviceId?.exact ?? one?.deviceId, all = [id(wish.audio), id(wish.video)]
    if (window.taken && all.includes(window.taken)) throw new DOMException('Could not start the source', 'NotReadableError')
    if (window.gone && all.includes('second')) throw Object.assign(new Error('gone'), { name: 'OverconstrainedError' })
    const stream = await open(id(wish.video) === 'second' ? { ...wish, video: { ...wish.video, deviceId: undefined } } : wish); window.opened.push(...stream.getTracks()); return stream
  }
})
/** Where the last messages of a chat are, for each of these devices. */
const lastOf = (room, ...all) => Promise.all(all.map(async (g) => [g.name, ...((await ask(g, 'timeline.open', { room })).items ?? []).slice(-4).map((one) => [one.kind, one.text?.slice(0, 24), one.state, one.problem].filter(Boolean).join(' '))]))
/** Says many things one after the other, without waiting for each. */
const sayMany = async (g, room, word, many, more = '') => {
  await ask(g, 'timeline.open', { room })
  for (let n = 1; n <= many; n += 10) await Promise.all(Array.from({ length: Math.min(10, many - n + 1) }, (_, at) => ask(g, 'timeline.send', { room, text: `${word} ${more} ${n + at}`.replace('  ', ' '), mentions: [] })))
}
/** All messages of a chat that isn't on the screen there. The window closes it again at once, and the next look begins with the newest 20. */
const wholeChat = async (g, room) => { await ask(g, 'timeline.open', { room }); await ask(g, 'timeline.older', { room, far: true }); return (await ask(g, 'timeline.open', { room })).items ?? [] }
/** A chat with so many messages from somebody, all of them read here. The first one can be a special one. */
const longChat = async (c, reader, writer, name, many, first = 'Hello', more = '') => {
  const room = await c.together(writer.owner, [reader.owner], `${name} ${Date.now() % 1000}`)
  await ask(writer, 'timeline.open', { room }); await ask(writer, 'timeline.send', { room, text: first, mentions: [] }); await sayMany(writer, room, 'Idea', many, more)
  const began = Date.now()
  // The last ten go out at once, in any order. The chat can be open here, and then nothing counts as unread.
  const last = async () => Number((await reader.rooms())?.find((one) => one.id === room)?.preview?.content.text?.match(/^Idea.* (\d+)$/)?.[1] ?? 0)
  if (!await until(async () => await last() > many - 10, 100_000)) console.log(`     only ${await last()} of ${many} came`)
  if (many > 300) console.log(`     ${many} messages in ${Math.round((Date.now() - began) / 1000)} s`)
  await reader.enter(room); await wait(800); if (await reader.page.locator('.to-end').count()) await reader.page.locator('.to-end').click().catch(() => {})
  await until(async () => !(await reader.rooms())?.find((one) => one.id === room)?.unread, 15_000); await reader.home()
  return room
}
/** The first message that is wholly on the screen, and how far down. */
const reading = (g) => g.page.evaluate(() => {
  const view = document.querySelector('.timeline'), top = view.getBoundingClientRect().top
  const row = [...view.querySelectorAll('.message')].find((one) => one.getBoundingClientRect().top >= top)
  return { text: row?.querySelector('.bubble')?.innerText.replace(/\s+/g, ' ').replace(/ \d+:\d+.*/, '').slice(0, 200), at: Math.round((row?.getBoundingClientRect().top ?? 0) - top) }
})
const pressing = (one, name, ms) => until(async () => (await one.button(name).count()) && one.button(name).first().click({ timeout: 2000 }).then(() => true, () => false), ms)
/** Someone and their contact compare pictures. Says whether they count as checked then. */
const compared = async (first, other, room) => {
  await first.enter(room); await wait(800); await first.page.locator('.conversation-title').click(); await first.button('Verify').click(); const started = await pressing(other, 'Start', 20_000)
  const shown = await until(async () => (await first.page.getByTestId('emoji').count()) && (await other.page.getByTestId('emoji').count()), 30_000)
  // “Start” was at the same place, and a second press there right after the first doesn't count.
  await wait(700)
  const pressed = await Promise.all([pressing(first, 'They match', 5000), pressing(other, 'They match', 5000)])
  const good = await until(async () => (await ask(first, 'trust.contact', { user: other.owner.user })).verified, 30_000)
  if (!good) console.log('     not compared', JSON.stringify({ started, shown, pressed, looks: await Promise.all([first, other].map(async (g) => { const { dialogs, toasts, status } = await g.look(), shows = (await g.page.locator('[role=dialog]').last().innerText().catch(() => '')).slice(0, 300); return { dialogs, toasts, status, shows } })) }))
  for (const g of [first, other]) await pressing(g, 'Done', 10_000)
  return Boolean(good)
}
const startsOver = async (g) => {
  await ask(g, 'trust.start_over', { password: 'correct horse battery 42' })
  g.owner.key = (await ask(g, 'trust.create_recovery')).recovery_key; await ask(g, 'trust.recovery_kept', { recovery_key: g.owner.key })
}
/** A second device of someone who made a new identity on the first one. What it wrote before waits there. */
/** Somebody with a phone and a computer, and a chat with someone else. */
const samTwice = async (c) => {
  const sam = await c.add('sam', ['phone', 'desktop']), [phone, desk] = sam.gadgets, uma = (await c.add('uma', ['phone'])).gadgets[0], room = await c.together(sam, [uma.owner])
  if (!await until(async () => (await desk.rooms())?.some((one) => one.id === room && !one.invited), 20_000)) throw new Error('the chat isn’t on the second device')
  await wait(2500)
  return { sam, phone, desk, uma, room }
}
const approvedAgain = async (c, how) => {
  const tess = await c.add('tess', ['phone', 'desktop']), [phone, desk] = tess.gadgets, hal = await c.add('hal', ['phone']), seen = {}
  const room = await c.together(tess, [hal])
  if (!await until(async () => (await desk.rooms())?.some((one) => one.id === room), 20_000)) return { there: null, seen: 'the chat isn’t on the second device' }
  if (!await compared(desk, hal.gadgets[0], room)) return { there: null, seen: 'they aren’t verified' }
  await desk.home(); await ask(desk, 'timeline.open', { room }); desk.engine.line.set('cut'); await wait(500)
  await ask(desk, 'timeline.send', { room, text: 'written before', mentions: [] }); await startsOver(phone); desk.engine.line.set('good')
  if (!await until(async () => (await ask(desk, 'app.state')).phase === 'needs_approval' || (await ask(desk, 'app.state')).protection?.device_approved === false, 60_000)) return { there: null, seen: { step: 'it doesn’t hear of the new identity', state: await ask(desk, 'app.state') } }
  await wait(4000)
  if (how === 'key') seen.unlocked = (await ask(desk, 'trust.unlock_recovery', { recovery_key: tess.key })).error ?? true
  else {
    await pressing(desk, 'Use another device', 20_000); await pressing(phone, 'Start', 40_000)
    await until(async () => (await desk.page.getByTestId('emoji').count()) && (await phone.page.getByTestId('emoji').count()), 40_000)
    await pressing(phone, 'They match', 5000); await pressing(desk, 'They match', 5000)
  }
  if (!await until(async () => (await ask(desk, 'app.state')).protection?.device_approved, 40_000)) return { there: null, seen: { ...seen, step: 'not approved', text: (await desk.page.locator('body').innerText()).slice(-500) } }
  // Hal has to look at the new identity before it opens there. It counts that it went.
  seen.came = Boolean(await until(async () => (await ask(desk, 'timeline.open', { room })).items?.some((one) => one.text === 'written before' && one.state === 'sent'), 40_000))
  seen.changed = (await ask(desk, 'trust.changed', { room })).people?.length
  if (!seen.came) seen.items = (await ask(desk, 'timeline.open', { room })).items?.slice(-2).map((one) => [one.text, one.state, one.problem])
  return { there: !seen.came || seen.changed !== 0, seen }
}
/** One person with two devices, of which one is away now and then. */
const twoDevices = async (c) => { const lena = c.people.lotta ?? await c.add('lotta', ['phone', 'desktop']), [first, away] = lena.gadgets; return { lena, first, away } }
/** Counts the connections to the media server that are open. `next` can make the next one fail. */
const lines = async (g) => {
  await g.page.evaluate(() => {
    const Real = window.WebSocket.real ?? window.WebSocket
    window.media = []; window.broken = 0
    window.WebSocket = class extends Real { static real = Real; constructor(url, ...more) { const rtc = String(url).includes('/rtc'); if (rtc && window.broken > 0) { window.broken--; url = 'ws://127.0.0.1:9/rtc' } super(url, ...more); if (rtc) window.media.push(this) } }
  })
  return { open: () => g.page.evaluate(() => window.media.filter((one) => one.readyState <= 1).length), fail: (times) => g.page.evaluate((times) => { window.broken = times }, times), back: () => g.page.evaluate(() => { window.WebSocket = window.WebSocket.real ?? window.WebSocket }) }
}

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
      // Time enough for a slow computer to save it.
      await wait(2500)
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
      await post(g, pair, 'My address is 12 Mill Lane')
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
      for (const text of ['first line', 'second line']) await post(g, pair, text)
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
  B8: {
    words: 'While a call is connecting its microphone button does nothing: it says “off”, and a moment later the microphone is on',
    async run({ ann: g, ben, pair }) {
      await g.enter(pair)
      g.engine.line.set('slow')
      await g.button('Voice call').click()
      await until(async () => (await g.look()).call === 'connecting', 4000, 40)
      const button = g.page.getByRole('button', { name: /^(Mute|Unmute)$/ })
      const label = await button.getAttribute('aria-label')
      await button.click()
      const during = (await g.look()).call
      await until(async () => ['waiting', 'on'].includes((await g.look()).call), 30_000)
      g.engine.line.set('good')
      await wait(2500)
      const after = await button.getAttribute('aria-label')
      const errors = g.problems.filter((one) => one.kind === 'page').map((one) => one.text)
      await g.button('Leave the call').first().click()
      await ben.button('Decline').click({ timeout: 2000 }).catch(() => {})
      await wait(1500)
      // The button says what a press would do: “Mute” means that the microphone is on.
      return { there: during === 'connecting' && after === 'Mute', seen: { buttonBefore: label, pressedWhile: during, buttonAfter: after, errors } }
    },
  },
  B9: {
    words: 'The small window of a call lies over the “Stop” button while a message is being changed',
    async run({ ann: g, ben, pair }) {
      await g.enter(pair)
      await post(g, pair, 'line one\nline two\n\nline four')
      await g.button('Voice call').click()
      await until(async () => (await g.look()).call === 'waiting', 15_000)
      await g.button('Make the call small').click()
      const one = (await g.messages()).findLast((message) => message.own && message.text.startsWith('line one'))
      await g.menu(one.event, 'Edit'); await wait(300)
      const over = await g.page.evaluate(() => {
        const { x, y, width, height } = document.querySelector('.editing [aria-label=Stop]').getBoundingClientRect()
        return document.elementFromPoint(x + width / 2, y + height / 2)?.closest('.small-call, .editing')?.className
      })
      await g.shot(join(out, 'shots', 'B9-now.png'))
      await g.field.press('Escape')
      await g.button('Leave the call').first().click()
      await ben.button('Decline').click({ timeout: 2000 }).catch(() => {})
      return { there: over === 'small-call', seen: { onTopOfStop: over } }
    },
  },
  B10: {
    words: 'Someone who hangs up while a call is connecting stays in it unseen, with the microphone on',
    async run({ ann: g, ben, pair }) {
      await g.enter(pair)
      g.engine.line.set('slow')
      await g.button('Voice call').click()
      await until(async () => (await g.look()).call === 'connecting', 4000, 40)
      await wait(700)
      await g.button('Leave the call').first().click()
      await wait(12_000)
      g.engine.line.set('good')
      await wait(3000)
      const { members } = await g.page.evaluate((room) => window.ear.run('calls.members', { room }), pair)
      const rang = await ben.page.getByTestId('incoming').isVisible()
      await ben.button('Decline').click({ timeout: 1000 }).catch(() => {})
      return { there: members.length > 0 || rang, seen: { inTheCallAccordingToTheChat: members.length, otherPhoneStillRinging: rang } }
    },
  },
  B11: {
    words: 'A caller hangs up right away: the other phone goes on ringing, and answering calls back',
    async run({ ann: g, ben, pair }) {
      await g.enter(pair)
      await g.button('Voice call').click()
      await ben.page.getByTestId('incoming').waitFor({ timeout: 15_000 })
      await g.button('Leave the call').first().click()
      const began = Date.now()
      const stopped = await until(async () => !(await ben.page.getByTestId('incoming').isVisible()), 15_000, 100)
      const seconds = (Date.now() - began) / 1000
      if (!stopped) await ben.button('Decline').click({ timeout: 1000 }).catch(() => {})
      return { there: seconds > 5, seen: { secondsUntilItStopped: stopped ? seconds : 'more than 15' } }
    },
  },
  B12: {
    words: 'Nobody answers: “Ringing…” stands there for ever',
    async run({ ann: g, ben, pair }) {
      ben.engine.line.set('cut')
      await g.enter(pair)
      await g.button('Voice call').click()
      await until(async () => (await g.look()).call === 'waiting', 15_000)
      const over = await until(async () => !(await g.look()).call, 62_000, 500)
      const toast = (await g.look()).toasts.map((one) => one.text)
      if (!over) await g.button('Leave the call').first().click()
      ben.engine.line.set('good')
      await wait(3000)
      return { there: !over, seen: { toast } }
    },
  },
  B13: {
    words: 'A new recovery key made in the settings is never shown',
    async run({ cleo: g }) {
      await g.home()
      await g.button('Settings').first().click().catch(() => {})
      await g.page.keyboard.press('Control+,')
      await wait(400); await g.page.getByRole('button', { name: /^Account/ }).first().click()
      await wait(400); await g.page.getByRole('button', { name: /recovery key/i }).first().click()
      // Only the owner may do that.
      await g.page.getByLabel('Your password').fill(PASSWORD)
      await g.button('Go on').click()
      await g.button('Create recovery key').click()
      const shown = await until(() => g.page.getByTestId('recovery-key').isVisible(), 15_000)
      const heading = await g.page.evaluate(() => [...document.querySelectorAll('h1')].filter((one) => one.checkVisibility()).map((one) => one.textContent))
      if (shown) {
        const last = await g.page.getByTestId('recovery-key').locator('span').last().textContent()
        await g.page.getByRole('button', { name: 'I kept it' }).click()
        await g.page.getByLabel('Last group').fill(last)
        await g.button('Done').click()
        await wait(800)
      }
      const inSettings = await g.page.locator('dialog[open]').count()
      if (!shown) await g.reload()
      return { there: !shown || !inSettings, seen: { shown, heading, stillInSettings: Boolean(inSettings) } }
    },
  },
  B14: {
    words: 'Opened on a line that hangs, the app shows the empty form for a new account',
    async run({ ann, ben: g, pair }) {
      g.engine.line.set('hang')
      const seen = new Set()
      await g.crash(500)
      await until(async () => {
        const text = await g.page.evaluate(() => document.querySelector('h1')?.textContent ?? document.querySelector('.splash')?.ariaLabel).catch(() => null)
        if (text) seen.add(text)
        return text === 'Chats'
      }, 12_000, 60)
      g.engine.line.set('good')
      await until(async () => (await g.look()).heading === 'home', 40_000)
      // Without HTTP/2 on the way, only a time-out tells the engine that the old connection is dead.
      const word = `back ${Date.now()}`
      await ann.page.evaluate(async ([room, text]) => { await window.ear.run('timeline.open', { room }); await window.ear.run('timeline.send', { room, text, mentions: [] }) }, [pair, word])
      const from = Date.now()
      const back = await until(async () => (await g.page.evaluate((room) => window.ear.run('timeline.open', { room }), pair)).items.some((item) => item.text === word), 100_000, 1000)
      seen.add(back ? `receives again after ${Math.round((Date.now() - from) / 1000)} s` : 'receives nothing any more')
      if (!back) return { there: true, seen: [...seen] }
      return { there: seen.has('Private today, and built to stay private.') || !seen.has('Chats'), seen: [...seen] }
    },
  },
  B15: {
    words: 'The first photo after opening the app can’t be sent without a connection',
    async run({ ann: g, pair }, c) {
      await g.crash(300)
      await until(async () => (await g.look()).heading === 'home', 40_000)
      g.engine.line.set('cut')
      await g.enter(pair)
      await g.page.getByTestId('files').setInputFiles(file(c, 'photo', 'offline1'))
      await g.page.getByRole('dialog').getByLabel('Caption').fill('from the train')
      await g.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click()
      const toast = new Set()
      const there = await until(async () => {
        for (const one of (await g.look()).toasts) toast.add(one.text)
        return (await texts(g)).includes('from the train')
      }, 20_000)
      g.engine.line.set('good')
      const sent = there && await until(async () => (await g.messages()).findLast((one) => one.text === 'from the train')?.state === 'sent', 40_000)
      await g.tidy()
      return { there: !sent, seen: { stoodInTheChat: Boolean(there), sentOnceBack: Boolean(sent), toast: [...toast] } }
    },
  },
  B16: {
    words: 'Someone who scrolled up and writes doesn’t get to see their own message',
    async run({ ann: g, pair }) {
      await g.enter(pair)
      for (let n = 0; n < 30; n++) await g.page.evaluate(([room, text]) => window.ear.run('timeline.send', { room, text, mentions: [] }), [pair, `line ${n}\nand more`])
      await wait(1500)
      await g.page.locator('.timeline').hover(); await g.page.mouse.wheel(0, -900); await wait(600)
      const up = await g.page.locator('.to-end').isVisible()
      await type(g, 'where am I'); await g.page.keyboard.press('Enter'); await wait(1200)
      const visible = await g.page.evaluate(() => { const view = document.querySelector('.timeline'); return view.scrollHeight - view.scrollTop - view.clientHeight < 80 })
      await g.toEnd().catch(() => {})
      return { there: up && !visible, seen: { hadScrolledUp: up, ownMessageInView: visible } }
    },
  },
  B17: {
    words: 'A menu opened with the keyboard: no entry has the focus, and Escape and the arrows do nothing',
    async run({ ann: g, pair }) {
      await g.enter(pair)
      await g.page.locator('.message[data-event] .bubble').last().click({ button: 'right' })
      await wait(300)
      const focused = await g.page.evaluate(() => Boolean(document.activeElement?.closest('.menu')))
      await g.page.keyboard.press('Escape'); await wait(300)
      const open = await g.page.locator('.menu').count()
      if (open) await g.page.mouse.click(5, 5)
      return { there: !focused || open > 0, seen: { focusInMenu: focused, openAfterEscape: open > 0 } }
    },
  },
  B18: {
    words: 'The app lock of one account locks the next one on the same device',
    async run(_, c) {
      const g = (await c.blank('nils')).gadgets[0]
      const join_ = async (name) => {
        await g.page.getByLabel('Server').fill(g.engine.line.url)
        await g.page.getByLabel('Username').fill(name)
        await g.page.getByLabel('Password').fill('long enough 123')
        if (await g.page.getByLabel('Again').count()) await g.page.getByLabel('Again').fill('long enough 123')
        await g.button('Create account').click()
        await g.button('Create recovery key').click({ timeout: 60_000 })
        await c.keep(g)
      }
      await join_('lockeda')
      await g.page.evaluate(() => window.ear.run('app.set_passcode', { passcode: 'first one' }))
      await g.page.evaluate(() => window.ear.run('account.logout', {}))
      await g.page.getByLabel('Your name').waitFor()
      await join_('lockedb')
      const state = await g.page.evaluate(() => window.ear.run('app.state', {}))
      return { there: state.has_passcode, seen: { nextAccountHasAppLock: state.has_passcode } }
    },
  },
  B19: {
    words: 'A forwarded message looks like the forwarder’s own words',
    async run({ ann: g, ben, pair, second }) {
      await g.enter(second); await post(g, second, 'I work on the 12th')
      await g.menu((await g.messages()).findLast((one) => one.text === 'I work on the 12th').event, 'Forward')
      await g.page.getByRole('dialog').getByRole('button', { name: /^Ben/ }).first().click()
      await ben.enter(pair)
      await until(async () => (await texts(ben)).some((text) => text.includes('I work on the 12th')), 20_000)
      const marks = await ben.page.locator('.bubble .forwarded').count()
      const item = await ben.page.evaluate(async (room) => (await window.ear.run('timeline.open', { room })).items.findLast((one) => one.text?.includes('I work on the 12th')), pair)
      // The engine tells only the newest one who opened a chat, and that was this test. The app opens it again.
      await ben.reload(); await until(async () => (await ben.look()).heading === 'home')
      return { there: !marks, seen: { marks, item } }
    },
  },
  B20: {
    words: 'Rename opens with the keyboard on the button that closes it',
    async run({ ann: g, group }) {
      await g.enter(group)
      await g.button('Chat details').click()
      await g.button('Rename').click(); await wait(300)
      await g.page.keyboard.press('ControlOrMeta+a')
      await g.page.keyboard.type('Four of us'); await g.page.keyboard.press('Enter')
      const renamed = await until(async () => (await g.look()).title === 'Four of us', 8000)
      return { there: !renamed, seen: { title: (await g.look()).title } }
    },
  },
  B21: {
    words: 'Someone is removed from a group at the first touch, without a question',
    async run({ ann: g, group }) {
      await g.enter(group)
      if (!(await g.look()).details) await g.button('Chat details').click()
      await g.page.locator('.details .person', { hasText: 'Cleo' }).click()
      await g.page.getByRole('menuitem', { name: 'Remove from group' }).click()
      const asks = await until(() => g.page.getByRole('dialog', { name: 'Remove Cleo?' }).isVisible(), 3000)
      return { there: !asks, seen: { asks: Boolean(asks) } }
    },
  },
  B22: {
    words: 'On a small phone the cards of the contact page are squeezed until their words are cut',
    async run({ ben: g, pair }) {
      await g.enter(pair)
      await g.page.setViewportSize({ width: 320, height: 480 })
      await g.button('Chat details').click(); await wait(600)
      const cut = await g.page.evaluate(() => [...document.querySelectorAll('.details .card')].filter((card) => card.scrollHeight > card.clientHeight + 2).length)
      await g.shot(join(out, 'shots', 'B22-small.png'))
      await g.button('Close details').click()
      await g.page.setViewportSize({ width: 390, height: 844 })
      return { there: cut > 0, seen: { cardsCut: cut } }
    },
  },
  B23: {
    words: 'Stopping a check before it began warns both people that someone may be in between',
    async run({ ann: g, ben, pair }) {
      await g.enter(pair)
      if (!(await g.look()).details) await g.button('Chat details').click()
      await g.page.locator('.details').getByRole('button', { name: 'Verify' }).click()
      await g.page.getByRole('dialog').waitFor({ timeout: 15_000 })
      await ben.page.getByRole('dialog').waitFor({ timeout: 15_000 })
      await g.page.keyboard.press('Escape')
      const ended = await until(async () => /stopped|Not confirmed/.test(await ben.page.getByRole('dialog').textContent().catch(() => '')), 15_000)
      const words = await ben.page.getByRole('dialog').textContent()
      return { there: !ended || /in between/.test(words), seen: { words } }
    },
  },
  B24: {
    words: 'A call to someone who hasn’t accepted the chat yet says “Ringing…” although nothing rings',
    async run({ ann: g }, c) {
      const nils = c.people.nils?.gadgets[0] ?? (await c.blank('nils')).gadgets[0]
      if ((await nils.look()).heading !== 'home') {
        await nils.page.getByLabel('Server').fill(nils.engine.line.url)
        await nils.page.getByLabel('Your name').fill('Nils')
        await nils.page.getByLabel('Username').fill('nilsnew')
        await nils.page.getByLabel('Password').fill('long enough 123')
        if (await nils.page.getByLabel('Again').count()) await nils.page.getByLabel('Again').fill('long enough 123')
        await nils.button('Create account').click()
        await nils.button('Create recovery key').click({ timeout: 60_000 })
        await c.keep(nils)
      }
      const { user_id } = await nils.page.evaluate(() => window.ear.run('app.state', {}))
      const { room } = await g.page.evaluate((user) => window.ear.run('rooms.start_chat', { user }), user_id)
      await until(async () => (await g.rooms())?.some((one) => one.id === room), 10_000)
      await g.enter(room)
      await g.button('Voice call').click()
      const ended = await until(async () => !(await g.look()).call && (await g.look()).toasts.length, 12_000)
      const toast = (await g.look()).toasts.map((one) => one.text)
      if (!ended) await g.button('Leave the call').first().click()
      return { there: !ended, seen: { toast } }
    },
  },
  B25: {
    words: 'A forgotten passcode: the lock screen has no way out',
    async run(_, c) {
      // Someone else than the three: afterwards nothing is left of their account here.
      const g = (await c.add('gil', ['phone'])).gadgets[0]
      await g.page.evaluate(() => window.ear.run('app.set_passcode', { passcode: 'forgotten' }))
      await g.page.evaluate(() => window.ear.run('app.lock', {}))
      await g.page.getByRole('heading', { name: 'Locked.' }).waitFor()
      const way = g.page.getByRole('button', { name: 'I forgot the passcode' })
      if (!(await way.count())) {
        await g.page.getByLabel('Passcode').fill('forgotten'); await g.button('Unlock').click()
        return { there: true, seen: {} }
      }
      await way.click()
      await g.button('Delete and start again').click()
      const fresh = await until(async () => (await g.look()).state === 'signed_out', 15_000)
      const state = await g.page.evaluate(() => window.ear.run('app.state', {}))
      return { there: !fresh || state.has_passcode, seen: state }
    },
  },
  B26: {
    words: 'After a long time without a connection, messages and reactions from the middle of that time stay away',
    async run({ ann: g, ben, pair }) {
      await ben.enter(pair); await g.enter(pair)
      await post(g, pair, 'the one that gets a heart')
      const { event } = (await g.messages()).findLast((one) => one.text === 'the one that gets a heart')
      await until(async () => (await ben.messages()).some((one) => one.event === event), 15_000)
      const before = await ben.all()
      ben.engine.line.set('cut')
      await wait(1500)
      await g.page.evaluate(([room, event]) => window.ear.run('timeline.react', { room, event, key: '❤️' }), [pair, event])
      for (let n = 1; n <= 70; n++) await g.page.evaluate(([room, text]) => window.ear.run('timeline.send', { room, text, mentions: [] }), [pair, `away ${n}`])
      await until(async () => (await g.messages()).findLast((one) => one.text === 'away 70')?.state === 'sent', 60_000)
      ben.engine.line.set('good')
      await until(async () => (await ben.messages()).some((one) => one.text === 'away 70'), 60_000)
      await wait(2000)
      // The person scrolls up slowly, all the way.
      const seen = new Set()
      let heart = false
      for (let turn = 0; turn < 60; turn++) {
        for (const one of await ben.messages()) { if (/^away /.test(one.text)) seen.add(one.text); if (one.event === event && one.reactions?.length) heart = true }
        if (seen.size === 70 && heart) break
        await ben.page.evaluate(() => { const view = document.querySelector('.timeline'); view.scrollTop = Math.max(0, view.scrollTop - 500) })
        await wait(250)
      }
      await ben.shot(join(out, 'shots', 'B26-ben.png'))
      const { told } = await ben.page.evaluate((room) => { const all = Object.values(window.ear.told[room]); return { told: all.at(-1)?.items?.length ?? null } }, pair)
      return { there: seen.size < 70 || !heart, seen: { before: before.list.length, away: seen.size, heart, engineTold: told } }
    },
  },
  B27: {
    words: 'The first message in a group, written on a bad line, can’t be opened by someone in it',
    async run({ ann: g, ben, cleo }, c) {
      // Ben has never had anything to do with these two.
      const fresh = []
      for (const one of ['omar', 'sofia']) fresh.push((c.people[one]?.gadgets ?? (await c.add(one, ['desktop'])).gadgets)[0])
      const [omar, sofia] = fresh
      const missed = []
      for (let turn = 0; turn < Number(process.env.TURNS ?? 4); turn++) {
        const { room } = await omar.page.evaluate(([name, people]) => window.ear.run('rooms.start_group', { name, people }), [`Turn ${turn}`, [sofia, ben].map((one) => one.owner.user)])
        await until(async () => (await ben.rooms())?.some((one) => one.id === room), 20_000)
        await sofia.page.evaluate((room) => window.ear.run('rooms.accept', { room }), room).catch(() => {})
        // The answers to Ben's questions about the others get lost, and the message waits.
        ben.engine.line.set(turn % 2 ? 'moved' : 'lossy')
        for (let tries = 0; tries < 8; tries++) if (await ben.page.evaluate((room) => window.ear.run('rooms.accept', { room }).then(() => true, () => false), room)) break
        if (turn % 2 === 0) ben.engine.line.set('cut')
        await until(async () => (await ben.rooms())?.some((one) => one.id === room && !one.invited), 5000)
        await ben.page.evaluate((room) => window.ear.run('timeline.open', { room }), room).catch(() => {})
        await ben.page.evaluate(([room, text]) => window.ear.run('timeline.send', { room, text, mentions: [] }), [room, `first words ${turn}`]).catch((error) => missed.push(`not taken: ${error.message.split('\n')[0]}`))
        if (turn % 2) await wait(4000)
        ben.engine.line.set('good')
        for (const g of [omar, sofia]) {
          const read = await until(async () => { const { items } = await g.page.evaluate((room) => window.ear.run('timeline.open', { room }), room); return items.some((item) => item.text === `first words ${turn}`) }, 25_000, 1000)
          if (!read) missed.push(`${turn} ${g.owner.id}`)
        }
      }
      return { there: missed.length > 0, seen: { missed } }
    },
  },
  B28: {
    words: 'The list of chats doesn’t say where something is half written',
    async run({ ann: g, pair, second }) {
      await g.enter(pair); await type(g, 'still thinking')
      await g.enter(second); await wait(600)
      const row = g.page.locator('.chat-row', { hasText: 'still thinking' })
      const says = await row.count()
      await g.enter(pair); await g.field.fill(''); await g.enter(second); await wait(600)
      const after = await row.count()
      return { there: !says || after > 0, seen: { says, afterEmptying: after } }
    },
  },
  B29: {
    words: 'With a long chat open, every new message makes the whole page be worked out again, and all of the chat stays drawn',
    async run({ ann: g, ben, pair }) {
      await g.enter(pair)
      await many(ben, pair, 200, 'long')
      await until(async () => (await g.messages()).at(-1)?.text === 'long 200', 60_000)
      const cdp = await g.page.context().newCDPSession(g.page)
      const events = []
      cdp.on('Tracing.dataCollected', ({ value }) => events.push(...value))
      await cdp.send('Tracing.start', { transferMode: 'ReportEvents', traceConfig: { includedCategories: ['devtools.timeline', 'disabled-by-default-devtools.timeline'] } })
      await many(ben, pair, 5, 'new')
      await until(async () => (await g.messages()).at(-1)?.text === 'new 5', 30_000)
      const over = new Promise((done) => cdp.once('Tracing.tracingComplete', done))
      await cdp.send('Tracing.end'); await over
      const parts = events.filter((event) => event.name === 'UpdateLayoutTree').map((event) => event.args?.elementCount ?? 0).toSorted((a, b) => b - a)
      const rows = await g.page.locator('.message').count()
      // Once is fine: many at a time can come with a gap, and then the chat begins anew. Five messages are five times.
      return { there: parts[2] > 600 || rows > 150, seen: { partsStyledAtOnce: parts.slice(0, 5), messagesDrawn: rows } }
    },
  },
  B30: {
    words: 'Someone who scrolls back in a long chat loses their place, and a tap on an old quoted message does nothing',
    async run({ ann: g, ben, pair }) {
      await g.enter(pair)
      await many(ben, pair, 1, 'the oldest of all')
      await until(async () => (await g.messages()).at(-1)?.text === 'the oldest of all 1' && (await g.messages()).at(-1).event, 30_000)
      const old = await ben.page.evaluate(async (room) => (await window.ear.run('timeline.open', { room })).items.filter((item) => item.kind === 'message').at(-1), pair)
      await many(ben, pair, 220, 'back')
      await until(async () => (await g.messages()).at(-1)?.text === 'back 220', 60_000)
      // A little at a time, as a hand does it. What was on the screen has to stay where it was.
      const jumps = await g.page.evaluate(async () => {
        const view = document.querySelector('.timeline')
        const rows = () => [...view.querySelectorAll('[data-event]')]
        const out = []
        for (let step = 0; step < 60 && view.scrollTop > 0; step++) {
          view.scrollTop -= 250
          const mark = rows().find((row) => row.getBoundingClientRect().top > view.getBoundingClientRect().top + 60)
          // Without the few pixels by which a message glides in on a slow machine.
          const at = (row) => row.offsetTop - view.scrollTop
          const [event, place] = [mark.dataset.event, at(mark)]
          await new Promise((done) => setTimeout(done, 120))
          const now = rows().find((row) => row.dataset.event === event)
          const moved = now ? Math.round(at(now) - place) : null
          if (moved === null || Math.abs(moved) > 4) out.push(moved)
        }
        return out
      })
      const reached = await g.page.locator('.message').count()
      // The app starts again, so the old message isn't even loaded.
      await g.crash(300); await until(async () => (await g.look()).heading === 'home', 60_000); await g.enter(pair); await wait(1000)
      await ben.page.evaluate(([room, reply]) => window.ear.run('timeline.send', { room, text: 'about that', mentions: [], reply_to: reply }), [pair, old.event])
      await until(async () => (await g.messages()).at(-1)?.text === 'about that', 30_000)
      const drawnBefore = await g.page.locator(`[data-event="${old.event}"]`).count()
      await g.page.locator('.message').last().locator('.quoted').click()
      const tapped = Date.now()
      const seen = await until(() => g.page.evaluate((event) => {
        const [row, view] = [document.querySelector(`[data-event="${event}"]`), document.querySelector('.timeline').getBoundingClientRect()]
        const at = row?.getBoundingClientRect()
        return Boolean(at && at.top >= view.top - 1 && at.bottom <= view.bottom + 1)
      }, old.event), 25_000)
      const ms = Date.now() - tapped
      const now = seen ? null : await g.page.evaluate(() => { const view = document.querySelector('.timeline'); return { top: view.scrollTop, height: view.scrollHeight, drawn: view.querySelectorAll('.message').length, older: view.querySelector('.older')?.className, toEnd: Boolean(document.querySelector('.to-end')) } })
      await g.page.getByRole('button', { name: /go to the end/i }).click().catch(() => {}); await wait(300)
      return { there: jumps.length > 0 || !seen, seen: { jumps, reached, drawnBefore, oldMessageShown: Boolean(seen), ms, now } }
    },
  },
  B31: {
    words: 'A call that nobody answered looks the same afterwards as one that took place',
    async run({ ann: g, ben, pair }) {
      await g.enter(pair); await ben.home()
      const ring = async () => { await g.button('Voice call').click(); return until(async () => (await ben.look()).incoming, 15_000) }
      const notes = (one) => one.page.locator('.call-note').allInnerTexts()
      await ring()
      await ben.page.locator('.incoming').getByRole('button', { name: /answer/i }).first().click()
      await until(async () => (await g.look()).call === 'active', 20_000); await wait(1500)
      await g.button('Leave the call').first().click(); await wait(2500)
      if ((await ben.look()).call) await ben.button('Leave the call').first().click()
      await wait(1500); await ben.home(); await wait(1000)
      await ring(); await wait(1000)
      await g.button('Leave the call').first().click()
      const row = ben.page.locator('.chat-row', { hasText: 'Missed voice call' })
      const inTheList = Boolean(await until(async () => (await row.count()) > 0, 10_000))
      const caller = (await notes(g)).slice(-2)
      await ben.enter(pair); await wait(1000)
      const called = (await notes(ben)).slice(-2)
      const right = inTheList && /missed voice call/i.test(called[1]) && !/missed/i.test(called[0]) && /minute/.test(called[0]) && /no answer/.test(caller[1]) && /minute/.test(caller[0])
      return { there: !right, seen: { inTheList, caller, called } }
    },
  },
  B32: {
    words: 'Notes in a chat say that a setting changed, but not what it is now',
    async run({ ann: g, ben, group }) {
      const run = (command, args) => g.page.evaluate(([command, args]) => window.ear.run(command, args), [command, { room: group, ...args }])
      await ben.enter(group)
      await run('rooms.change', { name: 'Garden plans' })
      await run('rooms.change', { disappearing: 86_400 })
      await run('rooms.change', { disappearing: 0 })
      await run('rooms.set_role', { user: ben.owner.user, admin: true })
      await run('rooms.set_role', { user: ben.owner.user, admin: false })
      const wanted = [/Garden plans/, /disappear after 1 day/, /disappearing messages off/, /made you an admin/, /took the admin role from you/]
      const notes = () => ben.page.locator('.note').allInnerTexts()
      const all = await until(async () => { const said = (await notes()).join(' | '); return wanted.every((one) => one.test(said)) }, 15_000)
      return { there: !all, seen: { notes: (await notes()).slice(-5) } }
    },
  },
  B33: {
    words: 'A message whose time ran out leaves “Message deleted” behind, as if somebody had taken it back',
    async run({ ann: g, ben, group }, c) {
      const run = (command, args) => g.page.evaluate(([command, args]) => window.ear.run(command, args), [command, { room: group, ...args }])
      await g.enter(group); await ben.enter(group)
      await run('rooms.change', { disappearing: 30 })
      await until(async () => (await ben.page.locator('.disappears').count()) > 0, 10_000)
      await post(g, group, 'gone by itself'); await post(g, group, 'taken back')
      const event = (await g.messages()).findLast((one) => one.text === 'gone by itself').event
      await until(async () => (await texts(ben)).includes('taken back'), 15_000)
      const back = (await g.messages()).findLast((one) => one.text === 'taken back')
      await run('timeline.delete', { event: back.event })
      const said = (one) => one.page.getByText('Message deleted').count()
      const early = await until(async () => (await said(ben)) > 0, 15_000)
      const db = new DatabaseSync(c.world.db, { readOnly: true })
      const onServer = await until(async () => db.prepare('select 1 from redactions where redacts = ?').get(event), 50_000, 1000)
      db.close()
      await wait(4000)
      const after = [await said(g), await said(ben)]
      await ben.home(); await wait(500)
      const list = await ben.page.locator('.chat-row', { hasText: 'Message deleted' }).count()
      await run('rooms.change', { disappearing: 0 }); await wait(1000)
      // Also when the app starts again, with the setting turned off by now.
      await ben.reload(); await until(async () => (await ben.look()).heading === 'home'); await ben.enter(group); await wait(1500)
      after.push(await said(ben))
      return { there: !onServer || !early || list > 0 || after.some((count) => count > 0), seen: { takenBackSaysSo: Boolean(early), goneFromTheServer: Boolean(onServer), saysDeletedAfterwards: after, inTheList: list } }
    },
  },
  B34: {
    words: 'The search finds only whole words, takes any of them for enough, and finds nothing when a bracket is typed',
    async run({ ann: g, pair }) {
      await g.enter(pair)
      for (const text of ['The greenhouse door (north) sticks', 'Is the door open?', 'నమస్కారం, రేపు కలుద్దాం', '明天下午三点在图书馆门口见面好吗我会带上那本书']) await post(g, pair, text)
      await g.home(); await wait(1000)
      const field = g.page.locator('.chat-list input[type=search]')
      const wrong = []
      for (const [typed, wanted, not] of [['greenh', 'greenhouse'], ['(north', 'greenhouse'], ['greenhouse door', 'greenhouse', 'Is the door'], ['రేపు', 'రేపు'], ['图书馆', '图书馆']]) {
        await field.fill(typed); await wait(1500)
        const found = await g.page.locator('.preview').allInnerTexts()
        if (!found.some((text) => text.includes(wanted)) || (not && found.some((text) => text.includes(not) && !text.startsWith('Draft')))) wrong.push({ typed, found })
      }
      await field.fill('')
      return { there: wrong.length > 0, seen: { wrong } }
    },
  },
  B35: {
    words: 'A muted chat isn’t muted any more after the app starts again',
    async run({ ann: g, second }) {
      const muted = async () => (await g.page.evaluate(() => window.ear.run('rooms.list'))).rooms.find((one) => one.id === second).muted
      const mute = (on) => g.page.evaluate(([room, on]) => window.ear.run('rooms.mute', { room, on }), [second, on])
      const wrong = []
      for (const on of [true, false, true, false]) {
        await mute(on); await wait(700)
        await g.crash(300); await until(async () => (await g.look()).heading === 'home', 60_000); await wait(1500)
        if ((await muted()) !== on) wrong.push(on ? 'not muted any more' : 'muted again')
      }
      await mute(false)
      return { there: wrong.length > 0, seen: { wrong } }
    },
  },
  B36: {
    words: 'In a call nothing says that the other one is muted, or wrote something in the chat',
    async run({ ann: g, ben, pair }) {
      await g.enter(pair); await ben.enter(pair)
      await g.button('Voice call').click()
      await until(async () => (await ben.look()).incoming, 15_000)
      await ben.page.locator('.incoming').getByRole('button', { name: /answer/i }).first().click()
      await until(async () => (await g.look()).call === 'active' && (await ben.look()).call === 'active', 20_000)
      const says = (text) => until(async () => (await g.page.getByTestId('call').getByText(text).count()) > 0, 10_000)
      await ben.button('Mute').click()
      const muted = await says('Ben is muted')
      await many(ben, pair, 1, 'can you hear me')
      const wrote = await says('1 new message')
      await g.page.getByTestId('call').getByText('1 new message').click({ timeout: 2000 }).catch(() => {})
      const shown = await until(async () => (await g.look()).call === 'small' && (await texts(g)).includes('can you hear me 1'), 8000)
      await g.button('Leave the call').first().click(); await wait(2000)
      return { there: !(muted && wrote && shown), seen: { muted: Boolean(muted), wrote: Boolean(wrote), shown: Boolean(shown) } }
    },
  },
  B37: {
    words: 'With the keyboard: the details of a chat open far away from it, and Escape closes neither them nor a search',
    async run({ ann: g, pair }) {
      await g.enter(pair)
      await g.button('Chat details').first().press('Enter')
      const inside = await until(() => g.page.evaluate(() => Boolean(document.activeElement?.closest('.details'))), 5000)
      await g.page.keyboard.press('Escape')
      const closed = await until(async () => (await g.page.locator('.details').count()) === 0, 3000)
      if (!closed) await g.button('Close details').click()
      const back = await g.page.evaluate(() => document.activeElement?.getAttribute('aria-label'))
      const field = g.page.locator('.chat-list input[type=search]')
      await field.fill('ben'); await field.press('ArrowDown'); await wait(200)
      await g.page.keyboard.press('Escape'); await wait(200)
      const left = await field.inputValue()
      await field.fill('')
      return { there: !inside || !closed || left !== '', seen: { inside: Boolean(inside), closed: Boolean(closed), back, left } }
    },
  },
  B38: {
    words: 'The bar about a call in a group, and the ringing, don’t say who it is',
    async run({ ann: g, ben, cleo, group }) {
      await ben.enter(group); await cleo.home()
      await g.enter(group); await g.button('Voice call').click()
      const ringing = await until(async () => (await ben.page.locator('.incoming').getByText(/Ann.* calls the group/).count()) > 0, 15_000)
      await ben.page.locator('.incoming').getByRole('button', { name: 'Decline' }).click().catch(() => {})
      const bar = await until(async () => (await ben.page.locator('.ongoing').innerText()).includes('Ann is in a call'), 10_000)
      const words = await ben.page.locator('.ongoing').innerText().catch(() => null)
      await cleo.page.locator('.incoming').getByRole('button', { name: 'Decline' }).click({ timeout: 2000 }).catch(() => {})
      await g.button('Leave the call').first().click(); await wait(2000)
      return { there: !ringing || !bar, seen: { ringing: Boolean(ringing), words } }
    },
  },
  B39: {
    words: 'The app is closed at the moment something arrives: messages and deletions of that moment are gone for good',
    async run({ ann: g, ben, pair }) {
      await g.enter(pair); await ben.home()
      const run = (one, command, args) => one.page.evaluate(([command, args]) => window.ear.run(command, args), [command, { room: pair, ...args }])
      let going = true, sent = 0, taken = 0
      const writing = (async () => {
        const late = []
        while (going) {
          await run(g, 'timeline.send', { text: `moment ${++sent}`, mentions: [] })
          if (sent % 4 === 0) late.push(`moment ${sent - 3}`)
          const { items } = sent % 8 === 0 ? await run(g, 'timeline.open', {}) : { items: [] }
          for (const text of items.length ? late.splice(0) : []) {
            const one = items.findLast((item) => item.text === text && item.event)
            if (one) { await run(g, 'timeline.delete', { event: one.event }); taken++ }
          }
          await wait(60)
        }
      })()
      for (let turn = 0; turn < 14; turn++) { await wait(900 + (turn * 397) % 1100); await ben.crash(60) }
      going = false; await writing
      await until(async () => (await ben.look()).heading === 'home', 60_000)
      const all = async (one) => {
        await run(one, 'timeline.open', {})
        for (let page = 0; page < 300; page++) if ((await run(one, 'timeline.older', {})).at_start) break
        await wait(500)
        return (await run(one, 'timeline.open', {})).items
      }
      await until(async () => (await all(ben)).findLast((item) => item.kind === 'message')?.text === `moment ${sent}`, 40_000, 1000)
      const [hers, his] = [await all(g), await all(ben)]
      const known = new Map(his.map((item) => [item.event, item]))
      const missing = hers.filter((item) => item.event && ['message', 'deleted'].includes(item.kind) && !known.has(item.event)).map((item) => item.text ?? 'deleted')
      const readable = hers.filter((item) => item.kind === 'deleted' && known.get(item.event)?.kind === 'message').map((item) => known.get(item.event).text)
      return { there: missing.length + readable.length > 0, seen: { sent, taken, missing, readable } }
    },
  },
  B40: {
    words: 'A disappearing message now and then stays on the screen after its time, until something else happens in the chat',
    async run({ ann: g, ben, group }) {
      const run = (command, args) => g.page.evaluate(([command, args]) => window.ear.run(command, args), [command, { room: group, ...args }])
      await g.enter(group); await ben.enter(group)
      await run('rooms.change', { disappearing: 30 })
      for (const one of [g, ben]) await until(async () => (await one.page.locator('.disappears').count()) > 0, 10_000)
      // Each has a moment of its own to go, and the last one has nothing after it.
      const words = ['one word', 'two words', 'three words', 'four words']
      for (const text of words) { await post(g, group, text); await wait(700) }
      await run('timeline.edit', { event: (await g.messages()).findLast((one) => one.text === 'two words').event, text: 'other words' })
      const all = await until(async () => (await texts(ben)).includes('other words') && (await texts(ben)).includes('four words'), 15_000)
      // Nobody is there to delete them, so each device has to stop showing them by itself.
      g.engine.line.set('cut')
      const left = async () => [await texts(g), await texts(ben)].map((shown) => shown.filter((text) => /words?$/.test(text)))
      const gone = await until(async () => (await left()).every((one) => !one.length), 40_000, 500)
      const seen = { arrived: Boolean(all), left: await left() }
      g.engine.line.set('good')
      await run('rooms.change', { disappearing: 0 }).catch(() => {})
      return { there: !all || !gone, seen }
    },
  },
  B41: {
    words: 'A picture whose download dies halfway never shows, even when the connection is good again',
    async run({ ann: g, ben, pair }, c) {
      await g.enter(pair); await ben.enter(pair)
      const before = ben.engine.line.counts.lost
      ben.engine.line.set('files')
      await g.page.getByTestId('files').setInputFiles(file(c, 'photo', 'halfway'))
      await g.page.getByRole('dialog').getByLabel('Caption').fill('the harbour')
      await g.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click()
      const arrived = await until(async () => (await texts(ben)).includes('the harbour'), 30_000)
      const died = await until(async () => ben.engine.line.counts.lost > before, 15_000)
      ben.engine.line.set('good')
      const picture = ben.page.locator('.message', { hasText: 'the harbour' }).locator('.picture-button img')
      const from = Date.now()
      const there = await until(async () => (await picture.count()) > 0, 90_000, 500)
      return { there: !arrived || !died || !there, seen: { arrived: Boolean(arrived), died: Boolean(died), shownAfter: there ? Math.round((Date.now() - from) / 1000) : null } }
    },
  },
  B42: {
    words: 'One message that can’t be sent holds up everything that is written after it in that chat',
    async run({ ann: g, ben, pair }) {
      const run = (command, args) => g.page.evaluate(([command, args]) => window.ear.run(command, args), [command, { room: pair, ...args }])
      await g.enter(pair); await ben.enter(pair)
      // Another server can take less than ours. What is too long for any isn't even taken by the app.
      g.engine.line.set('toolarge')
      await run('timeline.send', { text: 'far too long for this server', mentions: [] })
      const failed = await until(async () => (await g.messages()).some((one) => one.text.startsWith('far too long') && one.state === 'failed'), 20_000)
      g.engine.line.set('good')
      await post(g, pair, 'does this one go?')
      const there = await until(async () => (await texts(ben)).includes('does this one go?'), 15_000)
      const state = (await g.messages()).findLast((one) => one.text === 'does this one go?')?.state
      return { there: !failed || !there, seen: { failed: Boolean(failed), arrived: Boolean(there), itSays: state } }
    },
  },
  B43: {
    words: 'Messages that arrive while the disk is full can’t be opened later either',
    async run({ ann: g, ben, pair }) {
      const run = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args), [command, { room: pair, ...args }])
      await ben.enter(pair)
      const lost = []
      for (let turn = 0; turn < 2; turn++) {
        ben.engine.fullDisk(true)
        // Opened again, the app writes with a new key, and that one has to be kept.
        await g.crash(100); await until(async () => (await g.look()).heading === 'home', 40_000)
        await until(() => run(g, 'timeline.open', {}).then(() => true, () => false), 15_000)
        for (const one of ['a', 'b']) await run(g, 'timeline.send', { text: `full ${turn}${one}`, mentions: [] })
        await wait(5000)
        ben.engine.fullDisk(false)
        for (const one of ['a', 'b']) if (!(await until(async () => (await texts(ben)).includes(`full ${turn}${one}`), 30_000, 500))) lost.push(`${turn}${one}`)
      }
      // For whoever looks into it: what each of the two has in that chat.
      const has = async (who) => (await run(who, 'timeline.open', {})).items.slice(-6).map((item) => `${item.kind} ${item.text ?? ''} ${item.sending ?? ''}`)
      return { there: lost.length > 0, seen: { lost, ...(lost.length && { ann: await has(g), ben: await has(ben) }) } }
    },
  },
  B44: {
    words: 'Hanging up without a connection, then calling someone else: the first chat says for hours that a call is going on',
    async run({ ann: g, ben, pair, second }) {
      const inCall = async () => Boolean((await ben.rooms())?.find((one) => one.id === pair)?.in_call)
      await g.enter(pair)
      await g.button('Voice call').click()
      const began = await until(inCall, 20_000)
      await ben.button('Decline').click({ timeout: 4000 }).catch(() => {})
      g.engine.line.set('cut')
      await g.button('Leave the call').first().click()
      await until(async () => !(await g.look()).call, 10_000); await wait(5500)
      g.engine.line.set('good')
      await until(async () => (await g.look()).online === 'online', 15_000)
      await g.enter(second)
      await g.button('Voice call').click()
      const ended = await until(async () => !(await inCall()), 45_000, 500)
      await g.button('Leave the call').first().click({ timeout: 4000 }).catch(() => {})
      return { there: !began || !ended, seen: { began: Boolean(began), ended: Boolean(ended) } }
    },
  },
  B45: {
    words: 'The disk is full while the app gets new sign-in tokens, and it’s closed after that: the server refuses this device from then on',
    async run({ ann, ben, pair }) {
      // On these test servers a token lasts 45 seconds.
      await ben.home()
      ben.engine.fullDisk(true); await wait(62_000)
      await ben.crash(300); ben.engine.fullDisk(false)
      const home = await until(async () => (await ben.look()).heading === 'home', 30_000)
      await ann.enter(pair); await post(ann, pair, 'are you still there?')
      const got = async () => (await ben.page.evaluate((room) => window.ear.run('timeline.open', { room }), pair)).items.some((one) => one.text === 'are you still there?')
      const arrived = await until(() => got().catch(() => false), 40_000, 1000)
      return { there: !home || !arrived, seen: { home: Boolean(home), arrived: Boolean(arrived) } }
    },
  },
  B46: {
    words: 'For a whole voice call the light behind it is drawn anew sixty times a second, which empties a phone',
    async run({ ann: g, ben, pair }) {
      await g.enter(pair)
      await g.button('Voice call').click()
      await ben.button('Answer').click({ timeout: 15_000 })
      await until(async () => (await g.look()).call === 'connected', 20_000); await wait(1500)
      // What moves without an end and covers much of the window has to move in steps.
      const smooth = await g.page.evaluate(() => document.getAnimations().filter((one) => {
        const { target, pseudoElement } = one.effect
        const box = getComputedStyle(target, pseudoElement)
        const large = parseFloat(box.width) * parseFloat(box.height) > innerWidth * innerHeight / 4
        const steps = (value) => value.startsWith('steps(')
        return one.playState === 'running' && one.effect.getTiming().iterations === Infinity && large
          && !steps(box.animationTimingFunction) && !steps(one.effect.getTiming().easing)
      }).map((one) => `${one.effect.target.className}${one.effect.pseudoElement ?? ''} ${one.animationName}`))
      await g.button('Leave the call').first().click()
      return { there: smooth.length > 0, seen: { smooth } }
    },
  },
  B47: {
    words: 'On a line that loses answers: accepting a chat again says “wrong room state”, mute says “Unable to add push rule”, and looking up a person’s address finds nobody',
    async run({ ann: g, ben, cleo, pair }) {
      const ask = (one, command, args) => one.page.evaluate(([command, args]) => window.ear.run(command, args).then(() => 'done', (error) => error.message), [command, args])
      await cleo.page.evaluate((user) => window.ear.run('rooms.start_group', { name: 'Twice', people: [user] }), ben.owner.user)
      const invited = async () => (await ben.rooms())?.find((one) => one.invited && one.name === 'Twice')?.id
      const room = await until(invited, 20_000)
      const both = await Promise.all([ask(ben, 'rooms.accept', { room }), ask(ben, 'rooms.accept', { room })])
      await until(async () => (await ben.rooms())?.some((one) => one.id === room && !one.invited), 15_000)
      const again = await ask(ben, 'rooms.accept', { room })
      g.engine.line.set('cut'); await wait(300)
      const mute = await ask(g, 'rooms.mute', { room: pair, on: true })
      const find = await ask(g, 'people.search', { query: cleo.owner.user })
      g.engine.line.set('good')
      // It holds at once, and the server hears of it later. The tests after this one need the chat as it was.
      const muted = async () => (await g.rooms())?.find((one) => one.id === pair)?.muted, held = mute === 'done' ? await until(muted, 5000) : true
      await wait(1500); await ask(g, 'rooms.mute', { room: pair, on: false }); const off = Boolean(await until(async () => !(await muted()), 15_000))
      return { there: !both.includes('done') || again !== 'done' || !(mute === 'done' || mute.includes('can’t be reached')) || !held || !off || !find.includes('can’t be reached'), seen: { both, again, mute, held: Boolean(held), off, find } }
    },
  },
  B48: {
    words: 'The sign-in runs out in the second someone joins a call: when that device is lost, the chat shows the call for hours',
    async run({ ann: g, ben, pair }, c) {
      await g.enter(pair)
      g.engine.line.set('refused')
      await g.button('Voice call').click()
      await until(async () => (await g.page.evaluate((room) => window.ear.run('calls.members', { room }), pair)).members.length > 0, 20_000)
      // What the server says for this device when it goes silent.
      const db = new DatabaseSync(c.world.db, { readOnly: true })
      const waiting = await until(async () => db.prepare('select count(*) n from delayed_events where room_id = ?').get(pair).n > 0, 5000)
      db.close(); g.engine.line.set('good')
      await g.button('Leave the call').first().click()
      await ben.button('Decline').click({ timeout: 2000 }).catch(() => {})
      return { there: !waiting, seen: { goodbyeWithTheServer: Boolean(waiting) } }
    },
  },
  B49: {
    words: 'The answer to “Create group” gets lost: the app says it can’t reach the server, and a second tap makes a second group',
    async run({ ann: g, ben, cleo }) {
      const ask = (command, args) => g.page.evaluate(([command, args]) => window.ear.run(command, args).then((ok) => ok.room, () => null), [command, args])
      const make = async (command, args) => (await ask(command, args)) ?? (await ask(command, args))
      g.engine.line.set('unheard')
      const group = await make('rooms.start_group', { name: 'Only once', people: [ben.owner.user] })
      await ben.page.evaluate(() => window.ear.run('rooms.list')); g.engine.line.set('unheard')
      const chat = await ben.page.evaluate((user) => window.ear.run('people.search', { query: user }), cleo.owner.user) && await make('rooms.start_group', { name: 'Once more', people: [cleo.owner.user] })
      g.engine.line.set('good'); await wait(3000)
      const names = (await g.rooms()).map((one) => one.name)
      const count = ['Only once', 'Once more'].map((name) => names.filter((one) => one === name).length)
      return { there: !group || !chat || count.some((one) => one !== 1), seen: { count } }
    },
  },
  B50: {
    words: 'The answer to “Create account” gets lost: the next try says that the username is taken',
    async run(_, c) {
      const g = (await c.blank('lena')).gadgets[0]
      g.engine.line.set('unheard')
      await g.page.getByLabel('Server').fill(g.engine.line.url)
      await g.page.getByLabel('Your name').fill('Lena')
      await g.page.getByLabel('Username').fill('onlyme')
      await g.page.getByLabel('Password').fill('long enough 123')
      if (await g.page.getByLabel('Again').count()) await g.page.getByLabel('Again').fill('long enough 123')
      const said = []
      const made = async () => (await g.button('Create recovery key').count()) > 0
      for (let tries = 0; tries < 2 && !(await made()); tries++) {
        await g.button('Create account').click()
        const words = g.page.locator('.field-error')
        await until(async () => (await made()) || (await g.button('Create account').isEnabled().catch(() => false)), 30_000)
        if (!(await made())) said.push(await words.first().textContent().catch(() => null))
      }
      const there = !(await made())
      if (!there) { await g.button('Create recovery key').click(); await c.keep(g) }
      return { there, seen: { said, heading: (await g.look()).heading } }
    },
  },
  B51: {
    words: 'The answer to a new password gets lost: the app says that nothing happened, and the old password doesn’t work any more',
    async run(_, c) {
      const g = (await c.blank('mei')).gadgets[0]
      const ask = (command, args) => g.page.evaluate(([command, args]) => window.ear.run(command, args).then(() => 'done', (error) => error.message), [command, args])
      const made = await ask('account.register', { server: g.engine.line.url, username: 'newword', password: 'the old one 123' })
      if (made !== 'done') throw new Error(made)
      g.engine.line.set('unheard')
      const first = await ask('account.change_password', { old: 'the old one 123', new: 'the new one 123' })
      g.engine.line.set('good')
      const again = await ask('account.change_password', { old: 'the new one 123', new: 'the third one 123' })
      return { there: first !== 'done' || again !== 'done', seen: { first, again } }
    },
  },
  B52: {
    words: 'The server won’t renew the sign-in any more: the app says “Connecting” for ever, and never asks to sign in again',
    async run({ ann: g }, c) {
      const eve = c.people.eve ?? await c.add('eve', ['phone'])
      const [phone] = eve.gadgets
      const pair = await c.together(g.owner, [eve])
      await c.move(g, 'say', { room: pair, text: 'kept on the phone' })
      await until(async () => (await phone.rooms())?.some((one) => one.id === pair && one.preview?.content.text === 'kept on the phone'), 15_000)
      const device = await phone.page.evaluate(() => window.ear.run('trust.devices').then(({ devices }) => devices.find((one) => one.this).id))
      const db = new DatabaseSync(c.world.db)
      db.exec('pragma busy_timeout = 10000')
      db.prepare('update refresh_tokens set expiry_ts = 1 where device_id = ?').run(device)
      db.close()
      const asked = await until(async () => (await phone.look()).heading === 'Sign in again.', 100_000, 500)
      const heading = (await phone.look()).heading
      if (asked) {
        await phone.page.getByLabel('Password').fill(c.context.password(eve))
        await phone.button('Sign in').click()
      }
      const back = asked && await until(async () => (await phone.look()).heading === 'home' && (await phone.rooms())?.some((one) => one.id === pair && one.preview?.content.text === 'kept on the phone'), 30_000)
      return { there: !back, seen: { heading, back: Boolean(back), now: (await phone.look()).heading, last: (await phone.rooms())?.find((one) => one.id === pair)?.preview?.content.text } }
    },
  },
  B53: {
    words: 'Several messages written quickly one after the other: some change places',
    async run({ ann: g, ben, pair }) {
      await g.enter(pair); await ben.home()
      await g.field.waitFor({ timeout: 20_000 })
      const mark = `n${Date.now() % 10_000}.`
      const from = Date.now()
      await g.page.evaluate(async (mark) => {
        const box = document.querySelector('.composer textarea')
        const put = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set
        const next = () => new Promise((done) => setTimeout(done))
        for (let at = 10; at < 60; at++) {
          put.call(box, mark + at)
          box.dispatchEvent(new Event('input', { bubbles: true }))
          await next()
          document.querySelector('.composer button[aria-label=Send]').click()
          await next()
        }
      }, mark)
      const written = Math.round((Date.now() - from) / 1000)
      const got = () => ben.page.evaluate(([room, mark]) => window.ear.run('timeline.open', { room }).then(({ items }) => items.map((one) => one.text ?? '').filter((one) => one.startsWith(mark)).map((one) => Number(one.slice(mark.length)))), [pair, mark])
      let all = []
      await until(async () => { all = await got(); if (all.length < 50) await ben.page.evaluate((room) => window.ear.run('timeline.older', { room }).catch(() => {}), pair); return all.length === 50 }, 40_000, 500)
      const swapped = all.filter((one, at) => at && one < all[at - 1])
      return { there: all.length !== 50 || swapped.length > 0, seen: { arrived: all.length, swapped, written, seconds: Math.round((Date.now() - from) / 1000) } }
    },
  },
  B54: {
    words: 'Someone writes without a connection, and meanwhile a new person joins the group: the new person can never open that message',
    async run({ ben, cleo }, c) {
      // Someone whose app has never met the new person.
      const fay = (c.people.fay ?? await c.add('fay', ['phone'])).gadgets[0]
      const room = await c.together(cleo.owner, [fay.owner], 'Late')
      const run = (one, command, args) => one.page.evaluate(([command, args]) => window.ear.run(command, args).catch((error) => ({ error: error.message })), [command, { room, ...args }])
      await run(fay, 'timeline.send', { text: 'everything is fine', mentions: [] })
      await wait(1500)
      fay.engine.line.set('cut')
      await wait(300)
      void run(fay, 'timeline.send', { text: 'written without a connection', mentions: [] })
      await run(cleo, 'rooms.invite', { user: ben.owner.user })
      await until(async () => (await ben.rooms())?.some((one) => one.id === room), 15_000)
      await run(ben, 'rooms.accept', {})
      await until(async () => (await ben.rooms())?.some((one) => one.id === room && !one.invited), 15_000)
      await wait(1000)
      // Now and then a message gets through long before the news do.
      fay.engine.line.set('nonews')
      const texts = async (one) => (await run(one, 'timeline.open', {})).items?.map((item) => item.text ?? item.kind) ?? []
      const came = async () => (await texts(cleo)).includes('written without a connection')
      // It may also wait until the news say who let the new person in. Then it goes by itself.
      const early = await until(came, 25_000); if (!early) fay.engine.line.set('good')
      const arrived = early || await until(came, 40_000)
      const open = await until(async () => (await texts(ben)).includes('written without a connection'), 8000)
      fay.engine.line.set('good')
      return { there: !open, seen: { early: Boolean(early), arrived: Boolean(arrived), ben: (await texts(ben)).slice(-3), fay: (await run(fay, 'timeline.open', {})).items?.slice(-1).map((one) => [one.text, one.state, one.error]) } }
    },
  },
  B55: {
    words: 'Locked and unlocked on a slow line: the old copy of the account goes on beside the new one, and the server then refuses this device',
    async run({ ben, cleo }, c) {
      const eli = (c.people.eli ?? await c.add('eli', ['phone'])).gadgets[0]
      const room = await c.together(cleo.owner, [eli.owner], 'Locked')
      const run = (one, command, args) => one.page.evaluate(([command, args]) => window.ear.run(command, args).catch((error) => ({ error: error.message })), [command, args])
      const code = '271828'
      let whileLocked = 0
      const sends = []
      await run(eli, 'app.set_passcode', { passcode: code })
      const wanted = 9, all = async () => (await run(cleo, 'timeline.open', { room })).items?.filter((item) => item.text?.startsWith('waits ')).length ?? 0
      for (let round = 0; round < 3; round++) {
        eli.engine.line.set('slow')
        for (let at = 0; at < 3; at++) sends.push(await run(eli, 'timeline.send', { room, text: `waits ${round}.${at}`, mentions: [] }))
        await wait(100)
        await run(eli, 'app.lock', {})
        // A locked app has nothing to say to the server.
        await wait(300)
        const before = eli.engine.line.counts.asked ?? 0
        await wait(4000)
        whileLocked += (eli.engine.line.counts.asked ?? 0) - before
        await run(eli, 'app.unlock', { passcode: code })
        await run(eli, 'timeline.open', { room })
        const seen = async () => (await run(cleo, 'timeline.open', { room })).items?.filter((item) => item.text?.startsWith(`waits ${round}`)).length ?? 0
        await until(async () => (await seen()) >= 3, 30_000, 500)
        eli.engine.line.set('good')
      }
      // On a slow computer the last one can take longer. None may be lost.
      await until(async () => (await all()) >= wanted, 60_000, 500); const arrived = await all()
      await run(eli, 'app.set_passcode', { passcode: null, current: code })
      const words = readFileSync(eli.engine.log, 'utf8')
      const signs = { sentTwice: words.match(/missing from storage/g)?.length ?? 0, refused: words.match(/refresh token was rejected/g)?.length ?? 0 }
      return { there: arrived !== wanted || signs.sentTwice > 0 || signs.refused > 0 || whileLocked > 0, seen: { arrived, whileLocked, failed: sends.filter((sent) => sent?.error).length, ...signs, heading: (await eli.look()).heading } }
    },
  },
  B56: {
    words: 'The app is closed right after “Send”: what the engine didn’t have yet is gone, from the chat and from the text box',
    async run({ ben, cleo }, c) {
      const eli = (c.people.eli ?? await c.add('eli', ['phone'])).gadgets[0]
      const room = await c.together(cleo.owner, [eli.owner], 'Closed')
      const other = await c.together(cleo.owner, [eli.owner], 'Beside')
      const wanted = [], gone = [], pauses = []
      let inBox = 0
      for (let round = 0; round < 6; round++) {
        await until(() => eli.enter(room), 20_000, 500)
        await eli.field.waitFor()
        const texts = Array.from({ length: 12 }, (_, at) => `quick ${round}.${at}`)
        wanted.push(...texts)
        // At last on a device that is too busy to keep up for a moment.
        const busy = round === 5 ? eli.engine.pid() : null
        if (busy) process.kill(busy, 'SIGSTOP')
        for (const text of texts) {
          await eli.field.fill(text)
          await eli.button('Send').click()
        }
        if (busy) process.kill(busy, 'SIGCONT')
        // Nobody closes an app sooner than that after a tap. When this computer's disk stands still, which
        // takes a moment now and then at GitHub, the time counts from when it writes again.
        const from = Date.now()
        if (!busy) await eli.page.evaluate((room) => window.ear.run('timeline.save_draft', { room, text: 'a note' }), other)
        pauses.push(Date.now() - from)
        await wait(150)
        await eli.crash(300)
        await until(async () => (await eli.look()).heading === 'home', 30_000)
        await until(() => eli.enter(room), 20_000, 500)
        await wait(3000)
        let box = ''
        const there = () => cleo.page.evaluate((room) => window.ear.run('timeline.open', { room }).then(({ items }) => items.map((item) => item.text)), room)
        // On a slow computer the box fills a little later.
        const left = async () => { box = (await eli.look()).draft || box; const all = await there(); return texts.filter((text) => !all.includes(text) && !box.includes(text)) }
        await until(async () => !(await left()).length, 15_000, 500)
        gone.push(...await left())
        inBox += texts.filter((text) => box.includes(text)).length
        await eli.field.fill('')
        await wait(900)
      }
      return { there: gone.length > 0, seen: { sent: wanted.length, gone, inBox, pauses } }
    },
  },
  B57: {
    words: 'The answer to “Delete account” gets lost: the app says it couldn’t reach the server, but the account is gone; and signing out takes half a minute when the connection hangs',
    async run(_, c) {
      const [hana, ivo] = [await c.add('hana', ['phone']), await c.add('ivo', ['phone'])]
      const run = (g, command, args = {}) => g.page.evaluate(([command, args]) => window.ear.run(command, args).then((answer) => answer ?? 'done', (error) => ({ error: error.message })), [command, args])
      const [h] = hana.gadgets, [i] = ivo.gadgets
      h.engine.line.set('unheard')
      const deleted = await run(h, 'account.delete', { password: c.context.password(hana) })
      const state = await run(h, 'app.state')
      i.engine.line.set('hang')
      const from = Date.now()
      await run(i, 'account.logout')
      const seconds = Math.round((Date.now() - from) / 1000)
      return { there: Boolean(deleted.error) || state.phase !== 'signed_out' || seconds > 25, seen: { deleted, phase: state.phase, seconds } }
    },
  },
  B58: {
    words: 'On a connection that hangs, a sent message leaves the text box and shows nowhere for ten seconds and more',
    async run({ cleo }, c) {
      const eli = (c.people.eli ?? await c.add('eli', ['phone'])).gadgets[0]
      const room = await c.together(eli.owner, [cleo.owner], 'At once')
      // After a break with a lot of news the list of people counts as old, and is asked for again.
      await eli.home()
      eli.engine.line.set('cut')
      const run = (command, args) => cleo.page.evaluate(([command, args]) => window.ear.run(command, args), [command, args])
      await run('timeline.open', { room })
      for (let at = 0; at < 40; at++) await run('timeline.send', { room, text: `news ${at}`, mentions: [] })
      await wait(1500)
      eli.engine.line.set('good')
      await until(async () => (await eli.rooms())?.some((one) => one.id === room && one.preview?.content?.text === 'news 39'), 30_000, 50)
      eli.engine.line.set('hang')
      await wait(300)
      await eli.enter(room)
      const took = []
      for (let at = 0; at < 3; at++) {
        await eli.field.fill(`at once ${at}`)
        const from = Date.now()
        await eli.button('Send').click()
        await until(async () => (await eli.messages()).some((one) => one.text === `at once ${at}`), 30_000, 50)
        took.push(Math.round((Date.now() - from) / 100) / 10)
      }
      eli.engine.line.set('good')
      return { there: took[0] > 8 || took[1] > 6 || took[2] > 6, seen: { seconds: took } }
    },
  },
  B59: {
    words: 'After a break with messages waiting in many chats, the app stops trying again: what fails later stays on “waiting” although the connection is good',
    async run({ cleo }, c) {
      const eli = (c.people.eli ?? await c.add('eli', ['phone'])).gadgets[0]
      await c.together(eli.owner, [cleo.owner], 'First of many')
      const run = (command, args) => eli.page.evaluate(([command, args]) => window.ear.run(command, args).catch((error) => ({ error: error.message })), [command, args])
      const rooms = []
      for (let at = 0; at < 8; at++) {
        const { room } = await run('rooms.start_group', { name: `Many ${at}`, people: [cleo.owner.user] })
        await until(async () => !(await run('timeline.open', { room })).error, 10_000, 300)
        rooms.push(room)
      }
      eli.engine.line.set('cut')
      for (const room of rooms) await run('timeline.send', { room, text: 'waits for the line', mentions: [] })
      await wait(32_000)
      eli.engine.line.set('good')
      const states = async (text) => (await Promise.all(rooms.map((room) => run('timeline.open', { room })))).flatMap(({ items }) => items ?? []).filter((item) => item.text === text).map((item) => item.state)
      const first = await until(async () => (await states('waits for the line')).every((state) => state === 'sent'), 30_000, 500)
      eli.engine.line.set('unsent')
      await run('timeline.send', { room: rooms[0], text: 'fails once', mentions: [] })
      await wait(3000)
      eli.engine.line.set('good')
      const then = await until(async () => (await states('fails once')).join() === 'sent', 20_000, 500)
      return { there: !then, seen: { first: Boolean(first), then: Boolean(then), states: await states('fails once') } }
    },
  },
  B60: {
    words: 'Hanging up on a connection that hangs, then a new call in the same chat that doesn’t come about: the chat says for hours that a call is going on',
    async run({ ben, cleo }, c) {
      const eli = (c.people.eli ?? await c.add('eli', ['phone'])).gadgets[0]
      const room = await c.together(cleo.owner, [eli.owner], 'Again')
      const run = (one, command, args) => one.page.evaluate(([command, args]) => window.ear.run(command, args).then((answer) => answer ?? {}, (error) => ({ error: error.message })), [command, args])
      const began = await run(eli, 'calls.join', { room, video: false })
      await wait(1500)
      eli.engine.line.set('hang')
      await wait(300)
      await run(eli, 'calls.leave', {})
      eli.engine.line.set('noticket')
      await wait(300)
      const again = await run(eli, 'calls.join', { room, video: false })
      eli.engine.line.set('good')
      const over = await until(async () => !(await run(cleo, 'calls.members', { room })).members?.length, 50_000, 1000)
      return { there: !over || !again.error?.includes('can’t be reached'), seen: { began: began.error ?? 'joined', again: again.error ?? 'joined', over: Boolean(over) } }
    },
  },
  B61: {
    words: 'New keys, because someone saw the recovery key: the answer gets lost, and the app asks for a recovery key that nobody was ever shown',
    async run(_, c) {
      const g = (await c.add('jonas', ['phone'])).gadgets[0]
      const password = c.context.password(g.owner)
      const seen = {}
      for (const how of ['unheard', 'closed']) {
        await g.home(); await g.button('Settings').last().click()
        await g.page.locator('.settings .row', { hasText: 'Account' }).first().click()
        await wait(400)
        await g.page.locator('.settings .row:not([role=switch])', { hasText: 'Someone saw my recovery key' }).click()
        await g.page.getByLabel('Your password').fill(password)
        if (how === 'unheard') { g.engine.line.set('unheard'); await g.button('Get new keys').click(); await wait(4000); g.engine.line.set('good') }
        else {
          // The app dies when the server has just taken the new keys. Earlier nothing has changed yet, and the old recovery key still counts.
          const { counts } = g.engine.line, before = counts.newKeys ?? 0
          await g.button('Get new keys').click()
          if (!(await until(async () => (counts.newKeys ?? 0) > before, 20_000, 10))) return { there: null, seen: { ...seen, closed: 'the server never got new keys' } }
          await g.crash(300)
        }
        const make = g.button('Create recovery key')
        seen[how] = await until(async () => (await make.count()) > 0, 25_000) ? 'goes on' : await g.page.locator('h1').first().textContent()
        if (seen[how] !== 'goes on') return { there: true, seen }
        await make.click()
        // After a new start the password is asked for once more.
        const again = g.button('Go on')
        await until(async () => (await again.count()) || (await g.page.getByTestId('recovery-key').count()), 20_000)
        if (await again.count()) { await g.page.getByLabel('Your password').fill(password); await again.click() }
        g.owner.key = await c.keep(g)
      }
      return { there: false, seen }
    },
  },
  B62: {
    words: 'The connection breaks for a moment while someone pins, renames, mutes or deletes: the app says that it failed, although it only had to try again',
    async run({ ann: g, ben }, c) {
      const room = await c.together(g.owner, [ben.owner], 'Blink')
      const run = (command, args) => g.page.evaluate(([command, args]) => window.ear.run(command, args).then(() => 'done', (error) => error.message), [command, { room, ...args }])
      const items = (one) => one.page.evaluate((room) => window.ear.run('timeline.open', { room }).then(({ items }) => items), room)
      await items(g); await run('timeline.send', { text: 'a slip', mentions: [] })
      const slip = await until(async () => (await items(ben)).find((one) => one.text === 'a slip')?.event, 15_000)
      if (!slip) return { there: null, seen: { ann: (await items(g)).slice(-3).map((one) => `${one.kind} ${one.text ?? ''} ${one.sending ?? ''}`), ben: (await items(ben)).slice(-3).map((one) => `${one.kind} ${one.text ?? ''}`) } }
      const said = {}
      for (const [command, args] of [['rooms.pin', { on: true }], ['rooms.archive', { on: true }], ['rooms.change', { name: 'Blinked' }], ['rooms.change', { topic: 'short' }], ['timeline.delete', { event: slip }], ['people.block', { user: ben.owner.user, on: true }], ['people.block', { user: ben.owner.user, on: false }]]) {
        g.engine.line.set('lost')
        said[`${command} ${Object.keys(args)[0]}`] = await run(command, args)
        g.engine.line.set('good')
      }
      await wait(2000)
      const row = (await g.rooms()).find((one) => one.id === room)
      const right = row.pinned && row.archived && row.name === 'Blinked' && !(await items(ben)).some((one) => one.text === 'a slip')
      return { there: !right || Object.values(said).some((one) => one !== 'done'), seen: { right: Boolean(right), ...said } }
    },
  },
  B63: {
    words: 'After the device slept or changed its network, new messages show only once the dead connection is given up, up to half a minute later',
    async run({ ann, ben: g }, c) {
      const room = await c.together(g.owner, [ann.owner], 'Tunnel')
      await g.enter(room); await wait(3000)
      const texts = () => g.page.locator('.message').allTextContents()
      g.engine.line.set('stale')
      await ann.page.evaluate(async (room) => { await window.ear.run('timeline.open', { room }); await window.ear.run('timeline.send', { room, text: 'out of the tunnel', mentions: [] }) }, room)
      await wait(1000)
      const since = Date.now()
      await g.page.evaluate(() => dispatchEvent(new Event('online')))
      const shown = await until(async () => (await texts()).some((one) => one.includes('out of the tunnel')), 45_000)
      const ms = Date.now() - since
      return { there: !shown || ms > 8000, seen: { shown: Boolean(shown), ms } }
    },
  },
  B64: {
    words: 'A chat that someone deleted on one device stays for ever on another one that wasn’t used for a while, and nothing in it loads or can be sent',
    async run({ ann }, c) {
      const mei = c.people.mei ?? await c.add('mei', ['phone', 'desktop'])
      const [phone, desktop] = mei.gadgets
      const [chat, stays] = [await c.together(mei, [ann.owner], 'Deleted soon'), await c.together(mei, [ann.owner], 'Stays')]
      const has = async (room) => (await desktop.rooms())?.some((one) => one.id === room)
      if (!(await until(async () => (await has(chat)) && (await has(stays)), 30_000))) return { there: null, seen: 'the other device never saw the chats' }
      await wait(1000)
      await desktop.engine.kill()
      await phone.page.evaluate((room) => window.ear.run('rooms.leave', { room }), chat)
      // The server forgets after a week without a word how far a device had come.
      await c.world.stopServer()
      const db = new DatabaseSync(c.world.db)
      const gone = db.prepare('DELETE FROM sliding_sync_connections WHERE user_id = ?').run(mei.user).changes
      db.close()
      await c.world.startServer()
      await desktop.engine.up(); await desktop.reload()
      await until(async () => (await desktop.look()).heading === 'home', 60_000)
      await until(async () => await has(stays), 20_000)
      const left = await until(async () => (await has(chat)) === false, 20_000)
      return { there: !left || !(await has(stays)), seen: { gone, left: Boolean(left), other: await has(stays) } }
    },
  },
  B65: {
    words: 'One lost answer while two people compare emoji: one of them waits for ever or reads “Not confirmed”, and the other is told that it worked',
    async run({ ann: g }, c) {
      const omar = (c.people.omar ?? await c.add('omar', ['phone'])).gadgets[0]
      const room = await c.together(g.owner, [omar.owner])
      await g.enter(room); await wait(1000)
      await g.page.locator('.conversation-title').click(); await g.button('Verify').waitFor()
      const press = (one, name, ms) => until(async () => (await one.button(name).count()) && one.button(name).click({ timeout: 2000 }).then(() => true, () => false), ms)
      for (const one of [g, omar]) one.engine.line.set('lost')
      await g.button('Verify').click()
      await press(omar, 'Start', 20_000)
      await until(async () => (await g.page.getByTestId('emoji').count()) && (await omar.page.getByTestId('emoji').count()), 30_000)
      await Promise.all([press(g, 'They match', 5000), press(omar, 'They match', 5000)])
      const verified = (one, other) => one.page.evaluate((user) => window.ear.run('trust.contact', { user }).then(({ verified }) => verified), other.owner.user)
      const both = await until(async () => (await g.button('Done').count()) && (await omar.button('Done').count()) && (await verified(g, omar)) && (await verified(omar, g)), 30_000)
      const seen = { ann: await verified(g, omar), omar: await verified(omar, g), says: await Promise.all([g, omar].map((one) => one.page.locator('dialog[open], [role=dialog]').first().innerText({ timeout: 1000 }).then((text) => text.replace(/\s+/g, ' ').slice(0, 90), () => ''))) }
      for (const one of [g, omar]) one.engine.line.set('good')
      return { there: !both, seen }
    },
  },
  B66: {
    words: 'Someone opens a chat while the app is still starting and taps an old quoted message: a moment later the app forgets the tap',
    async run({ ann: g, ben, cleo }, c) {
      const room = await c.together(g.owner, [ben.owner, cleo.owner], 'Early tap')
      await many(ben, room, 1, 'the first of these')
      const old = await until(() => ben.page.evaluate(async (room) => (await window.ear.run('timeline.open', { room })).items.filter((item) => item.kind === 'message' && item.event).at(-1), room), 20_000)
      await many(ben, room, 135, 'later')
      await ben.page.evaluate(([room, reply]) => window.ear.run('timeline.send', { room, text: 'about that', mentions: [], reply_to: reply }), [room, old.event])
      await g.enter(room)
      if (!(await until(async () => (await g.messages()).at(-1)?.text === 'about that', 150_000))) return { there: null, seen: 'the messages didn’t come' }
      // The list of chats, which the start waits for, comes late once. News of the chats show it before that.
      await g.page.addInitScript(() => {
        const send = WebSocket.prototype.send
        WebSocket.prototype.send = function (text) {
          if (!window.wasSlow && String(text).includes('"rooms.list"')) { window.wasSlow = Date.now(); setTimeout(() => { send.call(this, text); window.wasSlow = 'over' }, 6000) } else send.call(this, text)
        }
      })
      await g.crash(100)
      const shown = await until(async () => { await ben.page.evaluate((room) => window.ear.run('timeline.typing', { room, on: true }), room); await cleo.page.evaluate((room) => window.ear.run('rooms.info', { room }), room); return (await g.look()).heading === 'home' && (await g.rooms())?.some((one) => one.id === room) }, 5500)
      const early = Boolean(shown) && (await g.enter(room)) && (await g.page.evaluate(() => window.wasSlow !== 'over'))
      await g.page.locator('.message').last().locator('.quoted').click()
      const inView = () => g.page.evaluate((event) => {
        const [row, view] = [document.querySelector(`[data-event="${event}"]`), document.querySelector('.timeline').getBoundingClientRect()]
        const at = row?.getBoundingClientRect()
        return Boolean(at && at.top >= view.top - 1 && at.bottom <= view.bottom + 1)
      }, old.event)
      const seen = await until(inView, 12_000)
      // The list comes at last, and whoever reads there keeps their place.
      await until(() => g.page.evaluate(() => window.wasSlow === 'over'), 15_000); await wait(2500)
      const stays = await inView()
      const place = stays ? null : await g.page.evaluate((event) => {
        const view = document.querySelector('.timeline'), all = [...document.querySelectorAll('.timeline .message')], row = document.querySelector(`[data-event="${event}"]`)
        return { top: view.scrollTop, height: view.scrollHeight, shows: view.clientHeight, drawn: all.length, first: all[0]?.textContent.slice(0, 40), row: row && Math.round(row.getBoundingClientRect().top - view.getBoundingClientRect().top) }
      }, old.event)
      return { there: !seen || !stays, seen: { early, oldMessageShown: Boolean(seen), stays, place } }
    },
  },
  B67: {
    words: 'On a slow device, someone who scrolls up from the end of a long chat is thrown back to the end, and never gets to the older messages',
    async run({ ann: g, ben, cleo }, c) {
      const room = await c.together(g.owner, [ben.owner, cleo.owner], 'Long way up')
      await many(ben, room, 150, 'row')
      await g.enter(room)
      if (!(await until(async () => (await g.messages()).at(-1)?.text === 'row 150', 75_000))) return { there: null, seen: 'the messages didn’t come' }
      const slow = await g.page.context().newCDPSession(g.page)
      await slow.send('Emulation.setCPUThrottlingRate', { rate: 6 })
      const back = await g.page.evaluate(async () => {
        const view = document.querySelector('.timeline'), left = () => view.scrollHeight - view.scrollTop - view.clientHeight
        let back = 0
        for (let time = 0; time < 12; time++) {
          document.querySelector('.to-end')?.click()
          view.scrollTop = view.scrollHeight
          await new Promise((next) => setTimeout(next, 500))
          view.scrollTop = 0
          await new Promise((next) => setTimeout(next, 900))
          if (left() < 60) back++
        }
        return back
      })
      await slow.send('Emulation.setCPUThrottlingRate', { rate: 1 })
      await slow.detach()
      return { there: back > 0, seen: { thrownBack: back, of: 12 } }
    },
  },
  B68: {
    words: 'Someone who was taken out of a chat deletes it on one device: it stays for ever on the other one, with nothing in it',
    async run({ ann: g, ben }, c) {
      const mei = c.people.mei ?? await c.add('mei', ['phone', 'desktop'])
      const [phone, desktop] = mei.gadgets
      const room = await c.together(g.owner, [mei, ben.owner], 'Without Mei')
      await many(ben, room, 3, 'said before')
      const has = async (one) => (await one.rooms())?.find((chat) => chat.id === room)
      await until(async () => (await has(phone)) && (await has(desktop)), 20_000)
      await g.page.evaluate(([room, user]) => window.ear.run('rooms.remove', { room, user }), [room, mei.user])
      if (!(await until(async () => (await has(phone))?.over && (await has(desktop))?.over, 45_000))) return { there: null, seen: 'the devices never heard of it' }
      await phone.page.evaluate((room) => window.ear.run('rooms.leave', { room }), room)
      const here = await until(async () => !(await has(phone)), 5000)
      // The app starts again, or someone opens the chat.
      await desktop.crash(100); await until(async () => (await desktop.look()).heading === 'home', 60_000)
      // The word can have come right when the app was closed. Then it's told again half a minute later.
      const gone = await until(async () => (await desktop.rooms()) && !(await has(desktop)), 70_000)
      return { there: !here || !gone, seen: { onTheFirst: !here, onTheOther: !gone } }
    },
  },
  B69: {
    words: 'Someone taps an old quoted message, and the news that the chat’s beginning is reached comes before the messages: nothing happens',
    async run({ ann: g, ben }, c) {
      const room = await c.together(g.owner, [ben.owner], 'Late news')
      await many(ben, room, 1, 'the first of these')
      const old = await until(() => ben.page.evaluate(async (room) => (await window.ear.run('timeline.open', { room })).items.filter((item) => item.kind === 'message' && item.event).at(-1), room), 20_000)
      await many(ben, room, 50, 'later')
      await ben.page.evaluate(([room, reply]) => window.ear.run('timeline.send', { room, text: 'about that', mentions: [], reply_to: reply }), [room, old.event])
      await g.enter(room)
      if (!(await until(async () => (await g.messages()).at(-1)?.text === 'about that', 40_000))) return { there: null, seen: 'the messages didn’t come' }
      await g.page.addInitScript(() => {
        const set = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(WebSocket.prototype), 'onmessage').set
        Object.defineProperty(WebSocket.prototype, 'onmessage', { set(listen) { set.call(this, (one) => (sessionStorage.lateNews && String(one.data).includes('"timeline.changes"') ? setTimeout(listen, 900, one) : listen(one))) } })
      })
      await g.page.evaluate(() => (sessionStorage.lateNews = 'yes'))
      await g.crash(100); await until(async () => (await g.look()).heading === 'home', 60_000); await g.enter(room)
      await until(async () => (await g.messages()).at(-1)?.text === 'about that', 20_000)
      const drawn = await g.page.locator(`[data-event="${old.event}"]`).count()
      await g.page.locator('.message').last().locator('.quoted').click()
      const seen = await until(() => g.page.evaluate((event) => {
        const [row, view] = [document.querySelector(`[data-event="${event}"]`), document.querySelector('.timeline').getBoundingClientRect()]
        const at = row?.getBoundingClientRect()
        return Boolean(at && at.top >= view.top - 1 && at.bottom <= view.bottom + 1)
      }, old.event), 15_000)
      await g.page.evaluate(() => sessionStorage.removeItem('lateNews'))
      return { there: !seen, seen: { drawnBefore: drawn, oldMessageShown: Boolean(seen) } }
    },
  },
  B70: {
    words: 'Someone’s app is closed during a call, and the server misses its moment to take them out: the chat says for hours that a call is going on, also after the app starts again',
    async run({ ben, cleo }, c) {
      const eli = (c.people.eli ?? await c.add('eli', ['phone'])).gadgets[0]
      const room = await c.together(cleo.owner, [eli.owner], 'Left behind')
      const run = (one, command, args) => one.page.evaluate(([command, args]) => window.ear.run(command, args).then((answer) => answer ?? {}, (error) => ({ error: error.message })), [command, args])
      const began = await run(eli, 'calls.join', { room, video: false })
      const seen = await until(async () => (await run(cleo, 'calls.members', { room })).members?.length, 10_000)
      await eli.engine.kill()
      await c.world.stopServer()
      const db = new DatabaseSync(c.world.db)
      const lost = db.prepare('DELETE FROM delayed_events').run().changes
      db.close()
      await c.world.startServer()
      await eli.engine.up(); await eli.reload()
      await until(async () => (await eli.look()).heading === 'home', 60_000)
      const over = await until(async () => (await run(cleo, 'calls.members', { room })).members?.length === 0, 25_000, 500)
      if (!over) await run(eli, 'calls.join', { room, video: false }).then(() => run(eli, 'calls.leave', {}))
      return { there: seen && lost ? !over : null, seen: { began: began.error ?? 'joined', lost, over: Boolean(over) } }
    },
  },
  B71: {
    words: 'Every letter someone types in a long chat arranges the whole chat anew: on a slow phone each one takes a fifth of a second to show',
    async run({ ann, ben: g }, c) {
      const room = await c.together(ann.owner, [g.owner], 'Typing')
      await many(ann, room, 130, 'A message with enough words to fill a line or two on most screens, number')
      await g.enter(room)
      if (!(await until(async () => (await g.messages()).at(-1)?.text.endsWith(' 130'), 75_000))) return { there: null, seen: 'the messages didn’t come' }
      await wait(1500)
      const tools = await g.page.context().newCDPSession(g.page)
      await tools.send('Performance.enable')
      const spent = async () => (await tools.send('Performance.getMetrics')).metrics.find((one) => one.name === 'LayoutDuration').value * 1000
      await g.page.locator('.composer textarea').click()
      await g.page.keyboard.type('a'); await wait(500)
      const before = await spent()
      for (let n = 0; n < 15; n++) { await g.page.keyboard.type('b'); await wait(60) }
      const each = (await spent() - before) / 15
      await tools.detach()
      await g.page.keyboard.press('Control+A'); await g.page.keyboard.press('Delete')
      return { there: each > 6, seen: { millisecondsPerLetter: Math.round(each * 10) / 10 } }
    },
  },
  B72: {
    words: 'Someone’s clock is an hour ahead: their phone never rings, and messages that disappear after five minutes are gone before they can be read',
    async run({ ann: g }, c) {
      const mia = (await c.add('mia', ['phone'])).gadgets[0]
      const room = await c.together(g.owner, [mia.owner])
      const run = (one, command, args) => one.page.evaluate(([command, args]) => window.ear.run(command, args).then((answer) => answer ?? {}, (error) => ({ error: error.message })), [command, args])
      await run(g, 'rooms.change', { room, disappearing: 300 })
      await mia.engine.kill(); mia.engine.clock(3600)
      // Her app and its engine go by the same wrong clock.
      await mia.page.addInitScript(() => { const Real = Date; window.Date = class extends Real { constructor(...rest) { rest.length ? super(...rest) : super(Real.now() + 3_600_000) } static now() { return Real.now() + 3_600_000 } } })
      await mia.engine.up(); await mia.reload(); await until(async () => (await mia.look()).heading === 'home', 60_000)
      await g.enter(room); await mia.enter(room); await wait(2500)
      for (const [one, text] of [[g, 'from ann'], [mia, 'from mia']]) { await one.field.fill(text); await one.page.keyboard.press('Enter') }
      await wait(6000)
      const words = async (one) => (await one.messages()).map(({ text }) => text).filter((text) => /^from (ann|mia)$/.test(text)).join(', ')
      const read = { ann: await words(g), mia: await words(mia) }
      await g.button('Voice call').click()
      const rang = await until(() => mia.page.getByTestId('incoming').isVisible(), 12_000)
      await g.button('Leave the call').first().click({ timeout: 3000 }).catch(() => {})
      // Her own message goes in time too, by the clock that she sees.
      const own = (await run(mia, 'timeline.open', { room })).items?.findLast((one) => one.own && one.expires_at)
      const left = own && Math.round((own.expires_at - await mia.page.evaluate(() => Date.now())) / 1000)
      mia.engine.clock(0)
      return { there: !rang || !(left > 200 && left < 310) || Object.values(read).some((all) => all.split(', ').length !== 2), seen: { rang: Boolean(rang), read, left } }
    },
  },
  B73: {
    words: 'During a call someone opens the page about the chat: the small window of the call lies over a person or a button there, and scrolling doesn’t help',
    async run({ ann: g, ben, group }) {
      await g.enter(group)
      await g.button('Voice call').click()
      await until(async () => ['waiting', 'on'].includes((await g.look()).call), 15_000)
      await g.button('Make the call small').click()
      await g.page.locator('.conversation-title').click(); await g.page.locator('.details .person').first().waitFor()
      const covered = new Set()
      const size = await g.page.evaluate(() => [innerWidth, innerHeight])
      const tools = await g.page.context().newCDPSession(g.page)
      for (let height = 560; height <= 1100; height += 45) {
        await tools.send('Emulation.setDeviceMetricsOverride', { width: 1280, height, deviceScaleFactor: 1, mobile: false }); await wait(150)
        const now = await g.page.evaluate(() => [...document.querySelectorAll('.details button')].filter((one) => one.checkVisibility()).flatMap((one) => {
          // Scrolled to where the hand would bring it.
          const reach = ['center', 'start', 'end'].some((block) => { one.scrollIntoView({ block, behavior: 'instant' }); const { x, y, width, height } = one.getBoundingClientRect(); return one.contains(document.elementFromPoint(x + width / 2, y + height / 2)) })
          return reach ? [] : [one.textContent.trim().slice(0, 30) || one.getAttribute('aria-label')]
        }))
        for (const one of now) covered.add(`${one} at ${height}`)
      }
      await tools.send('Emulation.clearDeviceMetricsOverride'); await tools.detach()
      await g.button('Close details').click().catch(() => {})
      await g.button('Leave the call').first().click().catch(() => {})
      await ben.button('Decline').click({ timeout: 1000 }).catch(() => {})
      return { there: covered.size > 0, seen: { size, covered: [...covered] } }
    },
  },
  B74: {
    words: 'The disk is full for a moment while many messages come in: in some chats nothing new arrives any more until the app is started again',
    async run({ ann: g, ben }, c) {
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).catch((error) => ({ error: error.message })), [command, args])
      const rooms = []
      for (let n = 0; n < 4; n++) rooms.push(await c.together(g.owner, [ben.owner], `Full ${n}`))
      const items = async (who, room) => (await ask(who, 'timeline.open', { room })).items ?? []
      for (const room of rooms) for (const text of ['to change', 'to delete']) await ask(g, 'timeline.send', { room, text, mentions: [] })
      const first = {}, said = []
      for (const room of rooms) await until(async () => (first[room] = (await items(ben, room)).filter((one) => /^to /.test(one.text ?? ''))).length === 2, 20_000)
      let go = true
      const flicker = (async () => { while (go) { ben.engine.fullDisk(true); await wait(20 + Math.random() * 150); ben.engine.fullDisk(false); await wait(20 + Math.random() * 150) } })()
      for (let part = 0; part < 3; part++) {
        ben.engine.line.set('cut')
        for (let n = 0; n < 24; n++) await Promise.all(rooms.map((room) => ask(g, 'timeline.send', { room, text: `part ${part} ${n} word${part}x${n}x`, mentions: [] })))
        if (part === 1) for (const room of rooms) for (const one of first[room]) {
          if (one.text === 'to change') said.push(await ask(g, 'timeline.edit', { room, event: one.event, text: 'changed', mentions: [] }))
          if (one.text === 'to delete') await ask(g, 'timeline.delete', { room, event: one.event })
        }
        ben.engine.line.set('good'); await wait(5000)
      }
      go = false; await flicker; await wait(11_000)
      // The page opens a chat again that was opened behind its back, and then it begins at its end once more.
      await ben.reload(); await until(async () => (await ben.look()).heading === 'home', 20_000); await wait(1000)
      const lost = []
      for (const [n, room] of rooms.entries()) {
        await ask(g, 'timeline.send', { room, text: 'after that', mentions: [] })
        if (!(await until(async () => (await ask(ben, 'timeline.open', { room })).items?.some((one) => one.text === 'after that'), 30_000))) lost.push(n)
      }
      // What was changed and deleted meanwhile: an open chat goes as far back as it's asked to.
      const old = []
      for (const [n, room] of rooms.entries()) {
        if (lost.includes(n)) continue
        for (let page = 0; page < 12 && !(await items(ben, room)).some((one) => /^to |^changed$/.test(one.text ?? '')); page++) await ask(ben, 'timeline.older', { room })
        const texts = (await items(ben, room)).map((one) => one.text)
        if (!texts.includes('changed') || texts.some((text) => /^to /.test(text ?? ''))) old.push([n, texts.filter((text) => /^to |^changed$/.test(text ?? ''))])
      }
      // And what came meanwhile can be found.
      const unfound = async () => {
        const all = []
        for (let part = 0; part < 3; part++) for (const n of [0, 5, 10, 15, 20]) {
          const found = (await ask(ben, 'timeline.search', { query: `word${part}x${n}x` })).results?.length ?? 0
          if (found < rooms.length) all.push([part, n, found])
        }
        return all
      }
      await until(async () => !(await unfound()).length, 30_000, 2000)
      const hidden = await unfound()
      // Is what the search doesn't know there to read, at least?
      const where = {}
      if (hidden.length) for (const [k, room] of rooms.entries()) {
        for (let page = 0; page < 12 && !(await ask(ben, 'timeline.older', { room })).at_start; page++);
        const all = await items(ben, room)
        where[k] = { items: all.length, closed: all.filter((one) => one.kind === 'undecryptable').length, others: all.filter((one) => one.event && !/^part /.test(one.text ?? '')).map((one) => `${one.kind} ${one.text ?? ''}`), missing: hidden.filter(([part, n]) => !all.some((one) => one.text?.includes(`word${part}x${n}x`))).map(([part, n]) => `${part}x${n}`) }
        where[k].found = (await Promise.all(hidden.map(([part, n]) => ask(ben, 'timeline.search', { query: `word${part}x${n}x` })))).map((one) => one.results?.filter((one) => JSON.stringify(one).includes(room)).length)
      }
      if (lost.length) await ben.crash(100)
      return { there: lost.length > 0 || old.length > 0 || hidden.length > 0 || said.some((one) => one.error), seen: { lost, old, hidden, where, said, of: rooms.length } }
    },
  },
  B75: {
    words: 'The key of a message gets to the backup only after a new device was signed in: the new device can never open the message',
    async run({ ben }, c) {
      const tara = await c.add('tara', ['phone', 'desktop'])
      const room = await c.together(ben.owner, [tara], 'Late keys')
      await many(ben, room, 1, 'before'); await wait(6000)
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).catch((error) => ({ error: error.message })), [command, args])
      for (const one of tara.gadgets) one.engine.line.set('cut')
      // Opened again, the app writes with a new key.
      await ben.crash(100); await until(async () => (await ben.look()).heading === 'home', 40_000)
      await many(ben, room, 1, 'late')
      const other = await c.another(tara, 'small', `tara-new-${Date.now() % 1000}`)
      const shown = async () => (await ask(other, 'timeline.open', { room })).items?.at(-1)
      const closed = await until(async () => (await shown())?.kind === 'undecryptable', 30_000)
      for (const one of tara.gadgets) one.engine.line.set('good')
      const opened = await until(async () => (await shown())?.text === 'late 1', 100_000, 2000)
      return { there: closed ? !opened : null, seen: { closed: Boolean(closed), last: await shown() } }
    },
  },
  B76: {
    words: 'Someone is taken out of a group in the middle of a call, as the last one in it: the list of chats says for hours that a call is going on',
    async run({ ann: g, ben }, c) {
      const mia = (c.people.mia ?? await c.add('mia', ['phone'])).gadgets[0]
      const room = await c.together(g.owner, [mia.owner, ben.owner], 'Taken out')
      const inCall = async () => (await g.rooms())?.find((one) => one.id === room)?.in_call
      await mia.enter(room)
      await mia.button('Voice call').click()
      if (!(await until(inCall, 20_000))) return { there: null, seen: 'no call began' }
      for (const one of [g, ben]) await one.button('Decline').click({ timeout: 3000 }).catch(() => {})
      await g.page.evaluate(([room, user]) => window.ear.run('rooms.remove', { room, user }), [room, mia.owner.user])
      const over = await until(async () => !(await inCall()), 20_000)
      return { there: !over, seen: { over: Boolean(over) } }
    },
  },
  B77: {
    words: 'The disk is full when a waiting message is about to go: it says that it couldn’t be sent, and stays there when there’s room again',
    async run({ ann: g, ben, pair }) {
      await g.enter(pair); await ben.enter(pair)
      const lost = []
      for (let n = 1; n <= 3; n++) {
        g.engine.line.set('cut')
        await g.move('say', { room: pair, text: `when there’s room ${n}` }); await wait(2500)
        g.engine.fullDisk(true); g.engine.line.set('good'); await wait(9000)
        g.engine.fullDisk(false)
        if (!(await until(async () => (await texts(ben)).includes(`when there’s room ${n}`), 75_000, 1000))) lost.push(n)
      }
      const state = (await g.messages()).filter((one) => /when there’s room/.test(one.text)).map((one) => one.state)
      return { there: lost.length > 0, seen: { lost, state } }
    },
  },
  B78: {
    words: 'Someone taps a reaction twice quickly, or gives it from two devices, and takes it back: the others see it for ever',
    async run({ ben }, c) {
      const tara = c.people.tara ?? await c.add('tara', ['phone', 'desktop'])
      const room = await c.together(ben.owner, [tara], 'Reactions')
      const [phone, desktop] = tara.gadgets
      await many(ben, room, 3, 'like')
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).catch((error) => ({ error: error.message })), [command, args])
      const item = async (who, text) => (await ask(who, 'timeline.open', { room })).items?.find((one) => one.text === text)
      const events = []
      for (let n = 1; n <= 3; n++) { await until(async () => (await item(phone, `like ${n}`))?.event && (await item(desktop, `like ${n}`))?.event, 20_000); events.push((await item(phone, `like ${n}`)).event) }
      const react = (who, event) => ask(who, 'timeline.react', { room, event, key: '👍' })
      const seen = async () => { const all = []; for (const who of [ben, phone, desktop]) all.push([1, 2, 3].map(() => 0)); let at = 0; for (const who of [ben, phone, desktop]) { for (let n = 1; n <= 3; n++) all[at][n - 1] = (await item(who, `like ${n}`))?.reactions.length ?? -1; at++ } return all }
      // On and off, and on, off and on.
      await Promise.all([react(phone, events[0]), react(phone, events[0])])
      await Promise.all([react(phone, events[1]), react(phone, events[1]), react(phone, events[1])])
      // What is still on its way when the line breaks is another matter: the server can have it although nobody says so.
      const early = await until(async () => JSON.stringify((await seen())[0]) === '[0,1,0]', 15_000, 500); await wait(1000)
      // From two devices that don't know of each other.
      phone.engine.line.set('cut'); await wait(300)
      await react(phone, events[2]); await react(desktop, events[2]); await wait(1500)
      phone.engine.line.set('good')
      const same = (all, want) => all.every((one) => JSON.stringify(one) === JSON.stringify(want))
      await until(async () => same(await seen(), [0, 1, 1]), 20_000, 1000)
      const first = await seen(); await wait(4000)
      await react(phone, events[1]); await react(desktop, events[2])
      await until(async () => same(await seen(), [0, 0, 0]), 20_000, 1000)
      const last = await seen()
      return { there: !early || !same(first, [0, 1, 1]) || !same(last, [0, 0, 0]), seen: { early: Boolean(early), first, last } }
    },
  },
  B79: {
    words: 'Two people call each other at the same moment: both hear it ring, and then the call ends for both',
    async run({ ann: g, ben, pair }) {
      const seen = []
      for (let n = 0; n < 2; n++) {
        await g.enter(pair); await ben.enter(pair); await wait(800)
        await Promise.all([g, ben].map((one) => one.button('Voice call').waitFor({ timeout: 10_000 })))
        await Promise.all([g, ben].map((one) => one.page.evaluate(() => document.querySelector('button[aria-label="Voice call"]').click())))
        const both = async () => (await g.look()).call === 'on' && (await ben.look()).call === 'on'
        const ms = Date.now()
        const met = Boolean(await until(both, 15_000, 200)); const after = Date.now() - ms
        await wait(3000)
        seen.push({ met, after, stays: await both(), faces: [(await g.look()).call, (await ben.look()).call] })
        for (const one of [g, ben]) if ((await one.look()).call) await one.button('Leave the call').first().click({ timeout: 3000 }).catch(() => {})
        await wait(2500)
      }
      return { there: seen.some((one) => !one.met || !one.stays), seen }
    },
  },
  B80: {
    words: 'Someone taps an old quoted message while the app starts, and the list of chats comes in the middle of loading older messages: the app stops looking for the message',
    async run({ ann: g, ben, cleo }, c) {
      const room = await c.together(g.owner, [ben.owner, cleo.owner], 'Tap in between')
      await many(ben, room, 1, 'the first of these')
      const old = await until(() => ben.page.evaluate(async (room) => (await window.ear.run('timeline.open', { room })).items.filter((item) => item.kind === 'message' && item.event).at(-1), room), 20_000)
      await many(ben, room, 135, 'later')
      await ben.page.evaluate(([room, reply]) => window.ear.run('timeline.send', { room, text: 'about that', mentions: [], reply_to: reply }), [room, old.event])
      await g.enter(room)
      if (!(await until(async () => (await g.messages()).at(-1)?.text === 'about that', 150_000))) return { there: null, seen: 'the messages didn’t come' }
      // The list of chats, which the start waits for, comes right after this many looks for older messages.
      await g.page.addInitScript(() => {
        const send = WebSocket.prototype.send
        const after = Number(localStorage.getItem('test-after') ?? 0)
        let looks = 0, held = null
        window.asked = []
        WebSocket.prototype.send = function (text) {
          // A call has a connection of its own, which doesn't speak JSON.
          if (typeof text !== 'string') return send.call(this, text)
          const { command } = JSON.parse(text)
          if (/^(app.start|rooms.list|timeline.o)/.test(command)) window.asked.push(`${Math.round(performance.now())} ${command}`)
          if (after && held === null && String(text).includes('"rooms.list"')) { held = () => { held = undefined; send.call(this, text) }; return }
          send.call(this, text)
          if (String(text).includes('"timeline.older"') && ++looks === after) held?.()
        }
      })
      const seen = {}
      try { for (const after of [1, 2, 3, 4]) {
        await g.page.evaluate((after) => localStorage.setItem('test-after', after), after)
        await g.crash(100)
        const shown = await until(async () => { await ben.page.evaluate((room) => window.ear.run('timeline.typing', { room, on: true }), room); await cleo.page.evaluate((room) => window.ear.run('rooms.info', { room }), room); return (await g.look()).heading === 'home' && (await g.rooms())?.some((one) => one.id === room) }, 15_000)
        if (!shown || !(await g.enter(room))) { seen[after] = 'the chat didn’t show early'; continue }
        await g.page.locator('.message').last().locator('.quoted').click()
        seen[after] = Boolean(await until(() => g.page.evaluate((event) => {
          const [row, view] = [document.querySelector(`[data-event="${event}"]`), document.querySelector('.timeline').getBoundingClientRect()]
          const at = row?.getBoundingClientRect()
          return Boolean(at && at.top >= view.top - 1 && at.bottom <= view.bottom + 1)
        }, old.event), 15_000))
        if (!seen[after]) seen.how = { after, ...await g.page.evaluate((event) => {
          const view = document.querySelector('.timeline'), all = [...view.querySelectorAll('.message')], row = document.querySelector(`[data-event="${event}"]`)
          return { asked: window.asked, top: view.scrollTop, height: view.scrollHeight, shows: view.clientHeight, drawn: all.length, first: all[0]?.textContent.slice(0, 30), beginning: Boolean(view.querySelector('.beginning')), row: row && Math.round(row.getBoundingClientRect().top - view.getBoundingClientRect().top) }
        }, old.event) }
      } } finally { await g.page.evaluate(() => localStorage.removeItem('test-after')) }
      return { there: Object.values(seen).includes(false), seen }
    },
  },
  B81: {
    words: 'On a slow device someone opens a chat before the app has heard back from its start, and reads further up: a moment later the chat is at its end again',
    async run({ ann: g, ben, cleo }, c) {
      const room = await c.together(g.owner, [ben.owner, cleo.owner], 'Early reader')
      await many(ben, room, 1, 'the first of these')
      const old = await until(() => ben.page.evaluate(async (room) => (await window.ear.run('timeline.open', { room })).items.filter((item) => item.kind === 'message' && item.event).at(-1), room), 20_000)
      await many(ben, room, 110, 'later')
      await ben.page.evaluate(([room, reply]) => window.ear.run('timeline.send', { room, text: 'about that', mentions: [], reply_to: reply }), [room, old.event])
      await g.enter(room)
      if (!(await until(async () => (await g.messages()).at(-1)?.text === 'about that', 100_000))) return { there: null, seen: 'the messages didn’t come' }
      // The answer to the start comes late once. The app's state and its chats are news as well.
      await g.page.addInitScript(() => {
        const { set } = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(WebSocket.prototype), 'onmessage'), send = WebSocket.prototype.send
        let start = null
        WebSocket.prototype.send = function (text) {
          const { id, command } = JSON.parse(typeof text === 'string' ? text : '{}')
          if (command === 'app.start' && !window.lateStart) { start = id; window.lateStart = 'waits' }
          send.call(this, text)
        }
        const hold = (heard) => (event) => {
          if (start === null || typeof event.data !== 'string' || JSON.parse(event.data).id !== start) return heard(event)
          start = null; setTimeout(() => { heard(event); window.lateStart = 'came' }, 14_000)
        }
        Object.defineProperty(WebSocket.prototype, 'onmessage', { set(heard) { set.call(this, hold(heard)) } })
      })
      await g.crash(100)
      const early = await until(async () => { await ben.page.evaluate((room) => window.ear.run('timeline.typing', { room, on: true }), room); return (await g.look()).heading === 'home' && (await g.rooms())?.some((one) => one.id === room) }, 5000) && (await g.enter(room))
      await g.page.locator('.message').last().locator('.quoted').click()
      const inView = () => g.page.evaluate((event) => {
        const [row, view] = [document.querySelector(`[data-event="${event}"]`), document.querySelector('.timeline').getBoundingClientRect()]
        const at = row?.getBoundingClientRect()
        return Boolean(at && at.top >= view.top - 1 && at.bottom <= view.bottom + 1)
      }, old.event)
      const before = Boolean(await until(inView, 12_000)), inTime = await g.page.evaluate(() => window.lateStart === 'waits')
      await until(() => g.page.evaluate(() => window.lateStart === 'came'), 20_000); await wait(2500)
      const after = await inView()
      return { there: early && inTime && before ? !after : null, seen: { early, inTime, before, after } }
    },
  },
  B86: {
    words: 'The line breaks before the server says that it has a message, and the sender takes the message back, or a reaction: the others get it all the same, and it stays',
    async run({ ben }, c) {
      const tara = c.people.tara ?? await c.add('tara', ['phone', 'desktop'])
      const room = await c.together(ben.owner, [tara], 'Taken back')
      const [phone] = tara.gadgets
      await many(ben, room, 1, 'like')
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).catch((error) => ({ error: error.message })), [command, args])
      const items = async (who) => (await ask(who, 'timeline.open', { room })).items ?? []
      const event = await until(async () => (await items(phone)).find((one) => one.text === 'like 1')?.event, 20_000)
      await ask(phone, 'timeline.send', { room, text: 'same words', mentions: [] })
      if (!(await until(async () => (await items(ben)).some((one) => one.text === 'same words'), 20_000))) return { there: null, seen: 'the first message didn’t come' }
      const said = []
      for (const what of ['message', 'reaction']) {
        phone.engine.line.set('deaf')
        if (what === 'message') await ask(phone, 'timeline.send', { room, text: 'same words', mentions: [] })
        else await ask(phone, 'timeline.react', { room, event, key: '👍' })
        // The server has it, and the phone doesn't know.
        const there = async () => { const all = await items(ben); return what === 'message' ? all.filter((one) => one.text === 'same words').length === 2 : all.some((one) => one.event === event && one.reactions.length) }
        const came = await until(there, 10_000, 100); phone.engine.line.set('cut')
        if (what === 'message') { const mine = (await items(phone)).filter((one) => one.text === 'same words').at(-1); said.push(await ask(phone, 'timeline.cancel', { room, transaction: mine?.transaction, event: mine?.event })) }
        else said.push(await ask(phone, 'timeline.react', { room, event, key: '👍' }))
        await wait(500); phone.engine.line.set('good')
        const gone = await until(async () => !(await there()), 25_000, 500)
        said.push({ what, came: Boolean(came), gone: Boolean(gone), words: (await items(ben)).filter((one) => one.text === 'same words').length })
      }
      // The first message with the same words stays.
      return { there: said.some((one) => one.gone === false || one.words === 0), seen: { said } }
    },
  },
  B97: {
    words: 'The other one of a chat for two has left: the text box is still there, and nothing that’s written there can be sent',
    async run({ ben, cleo }) {
      const run = (g, command, args = {}) => g.page.evaluate(([command, args]) => window.ear.run(command, args).then((answer) => answer ?? 'done', (error) => ({ error: error.message })), [command, args])
      const { room } = await run(cleo, 'rooms.start_chat', { user: ben.owner.user })
      if (!(await until(async () => (await ben.rooms())?.some((one) => one.id === room), 20_000))) return { there: null, seen: 'the invitation didn’t come' }
      if ((await ben.rooms()).find((one) => one.id === room).invited) await run(ben, 'rooms.accept', { room })
      await until(() => ben.enter(room), 12_000); await until(async () => (await ben.look()).draft !== null, 12_000)
      await ben.field.fill('not finished yet'); await wait(900)
      await run(cleo, 'rooms.leave', { room })
      const told = await until(async () => /left this chat/.test(await ben.page.locator('.blocked').innerText({ timeout: 300 }).catch(() => '')), 12_000)
      const box = await ben.page.getByRole('textbox', { name: 'Message', exact: true }).count()
      if (told) await ben.button('Start a new one').click()
      const next = told && await until(async () => { const now = await ben.look(); return now.room && now.room !== room && now.draft !== null && now }, 20_000)
      return { there: !(told && !box && next?.draft === 'not finished yet'), seen: { told: Boolean(told), box, draft: next?.draft } }
    },
  },
  B96: {
    words: '“Accept” on an invitation to a group that everyone has left only says “The server answered: M_UNKNOWN”',
    async run({ ann, ben }) {
      const run = (g, command, args = {}) => g.page.evaluate(([command, args]) => window.ear.run(command, args).then((answer) => answer ?? 'done', (error) => ({ error: error.message })), [command, args])
      const { room } = await run(ann, 'rooms.start_group', { name: 'Nobody left', people: [ben.owner.user] })
      if (!(await until(async () => (await ben.rooms())?.some((one) => one.id === room && one.invited), 20_000))) return { there: null, seen: 'the invitation didn’t come' }
      await run(ann, 'rooms.leave', { room }); await wait(1000)
      const { error } = await run(ben, 'rooms.accept', { room })
      await run(ben, 'rooms.leave', { room }); await wait(1000)
      return { there: !/isn’t good any more/.test(error ?? ''), seen: { error } }
    },
  },
  B101: {
    words: 'Someone gets into a group with one device, or comes back into it: the list of chats on their other device doesn’t show what is written there',
    async run({ ann, ben }, c) {
      const finn = await c.add('finn', ['desktop', 'phone'])
      const [g, other] = finn.gadgets
      const run = (one, command, args = {}) => one.page.evaluate(([command, args]) => window.ear.run(command, args).then((answer) => answer ?? 'done', (error) => ({ error: error.message })), [command, args])
      const { room } = await run(ann, 'rooms.start_group', { name: 'Back again', people: [finn.user, ben.owner.user] })
      const comes = async () => {
        if (!(await until(async () => (await g.rooms())?.some((one) => one.id === room && one.invited), 20_000))) return false
        await run(g, 'rooms.accept', { room })
        return until(async () => (await other.rooms())?.some((one) => one.id === room && !one.invited), 20_000)
      }
      const shows = (text) => until(async () => (await other.rooms())?.some((one) => one.id === room && one.preview?.content.text === text), 15_000)
      if (!(await comes())) return { there: null, seen: 'the invitation didn’t come' }
      await c.move(ann, 'say', { room, text: 'the first time' })
      const first = await shows('the first time')
      await other.enter(room)
      other.engine.line.set('cut')
      await other.field.fill('waits'); await other.field.press('Enter'); await wait(1500)
      await run(g, 'rooms.leave', { room }); await wait(1000)
      other.engine.line.set('good')
      if (!(await until(async () => !(await other.rooms())?.some((one) => one.id === room), 40_000))) return { there: null, seen: 'the other device still has the group' }
      await run(ann, 'rooms.invite', { room, user: finn.user })
      if (!(await comes())) return { there: null, seen: 'the second invitation didn’t come' }
      await other.enter(room); await wait(2500)
      await c.move(ann, 'say', { room, text: 'the second time' })
      const second = await shows('the second time')
      return { there: !first || !second, seen: { first: Boolean(first), second: Boolean(second) } }
    },
  },
  B100: {
    words: 'Someone changes their password and signs out their other devices: a few minutes later this device is signed out as well',
    async run(_, c) {
      const dora = await c.add('dora', ['desktop', 'phone'])
      const [g, other] = dora.gadgets
      const run = (one, command, args = {}) => one.page.evaluate(([command, args]) => window.ear.run(command, args).then((answer) => answer ?? 'done', (error) => ({ error: error.message })), [command, args])
      const said = await run(g, 'account.change_password', { old: c.context.password(dora), new: 'the new one 123', sign_out_others: true })
      dora.password = 'the new one 123'
      const { devices } = await run(g, 'trust.devices')
      const out = await until(async () => (await other.look()).heading !== 'home', 20_000)
      // Its sign-in runs out after 45 seconds here, and is renewed then.
      const signedOut = await until(async () => /^Sign in again|^Private today/.test((await g.look()).heading ?? ''), 60_000, 500)
      return { there: Boolean(signedOut) || !out || devices?.length !== 1, seen: { said, devices: devices?.length, others: Boolean(out), signedOut: (await g.look()).heading } }
    },
  },
  B99: {
    words: 'Two people start a chat with each other at the same moment. Once one of them accepts, there are two chats, and each writes in their own',
    async run({ ann, ben }, c) {
      const run = (g, command, args = {}) => g.page.evaluate(([command, args]) => window.ear.run(command, args).then((answer) => answer ?? 'done', (error) => ({ error: error.message })), [command, args])
      const mia = (await c.add('mia', ['desktop'])).gadgets[0]
      const with_ = async (g, name) => ((await g.rooms()) ?? []).filter((one) => one.name === name && !one.invited)
      const [a, m] = await Promise.all([run(ann, 'rooms.start_chat', { user: mia.owner.user }), run(mia, 'rooms.start_chat', { user: ann.owner.user })])
      if (!a.room || !m.room || a.room === m.room) return { there: null, seen: { a, m } }
      if (!(await until(async () => (await mia.rooms())?.some((one) => one.id === a.room), 20_000))) return { there: null, seen: 'the invitation didn’t come' }
      await run(mia, 'rooms.accept', { room: a.room })
      const single = await until(async () => (await with_(mia, 'Ann')).length === 1 && (await with_(ann, 'Mia')).length === 1, 25_000)
      // An answer of the server that was on its way brought it back as a chat that is over.
      await wait(3000)
      const left = [await with_(ann, 'Mia'), await with_(mia, 'Ann')].map((all) => all.map((one) => one.id === a.room ? 'Ann’s' : 'Mia’s'))
      // What was written in one's own chat keeps both.
      return { there: !single || left.flat().some((one) => one !== 'Ann’s'), seen: { left } }
    },
  },
  B95: {
    words: 'The only admin leaves a group, and nobody can rename it, take someone out or name an admin ever again',
    async run({ ann, ben, cleo }) {
      const run = (g, command, args = {}) => g.page.evaluate(([command, args]) => window.ear.run(command, args).then((answer) => answer ?? 'done', (error) => ({ error: error.message })), [command, args])
      const { room } = await run(ann, 'rooms.start_group', { name: 'Left alone', people: [ben.owner.user, cleo.owner.user] })
      // Whoever joins first becomes admin, wherever their name stands.
      for (const g of [cleo, ben]) {
        if (!(await until(async () => (await g.rooms())?.some((one) => one.id === room), 20_000))) return { there: null, seen: 'the invitation didn’t come' }
        await run(g, 'rooms.accept', { room }); await wait(1500)
      }
      await until(async () => (await run(ann, 'rooms.info', { room })).people?.filter((one) => !one.invited).length === 3, 15_000)
      // But not someone the admin has blocked.
      const heir = async () => (await run(ann, 'rooms.info', { room })).heir
      const block = (on) => run(ann, 'people.block', { user: cleo.owner.user, on })
      await block(true); const instead = await until(async () => (await heir()) === ben.owner.user, 10_000)
      await block(false); await until(async () => (await heir()) === cleo.owner.user, 10_000)
      await until(() => ann.enter(room), 12_000)
      await ann.button('Chat details').click(); await ann.page.locator('.details .row', { hasText: 'Leave group' }).click()
      const said = await ann.page.locator('.dialog').innerText()
      await ann.page.locator('.dialog').getByRole('button', { name: 'Leave', exact: true }).click()
      await until(async () => (await run(cleo, 'rooms.info', { room })).people?.length === 2, 15_000)
      const people = (await run(cleo, 'rooms.info', { room })).people?.map((one) => [one.name, one.admin])
      await cleo.enter(room); await wait(800)
      const lines = await cleo.page.locator('.timeline .note').allInnerTexts()
      const renamed = await run(cleo, 'rooms.change', { room, name: 'Not alone' })
      const name = await until(async () => { const { name } = await run(ben, 'rooms.info', { room }); return name === 'Not alone' && name }, 10_000)
      return { there: !(instead && people?.some(([, admin]) => admin) && !renamed.error && name && /Cleo becomes one/.test(said) && lines.some((one) => /Ann left/.test(one))), seen: { instead: Boolean(instead), said, people, lines, renamed, name } }
    },
  },
  B94: {
    words: 'Whoever was taken out of a group is still offered “Try again” under a message that can’t be sent any more',
    async run({ ann, ben, group }) {
      await ben.enter(group); await until(async () => (await ben.look()).draft !== null, 12_000)
      ben.engine.line.set('cut')
      await ben.field.fill('too late'); await ben.field.press('Enter')
      if (!(await until(async () => (await ben.messages()).some((one) => one.text === 'too late'), 12_000, 50))) return { there: null, seen: 'the message doesn’t show' }
      const out = await ann.page.evaluate(([room, user]) => window.ear.run('rooms.remove', { room, user }).then(() => true, (one) => one.message), [group, ben.owner.user])
      ben.engine.line.set('good')
      const failed = await until(async () => (await ben.look()).blocked && (await ben.page.locator('.warning.failed').count()), 40_000)
      const buttons = failed ? await ben.page.locator('.warning.failed button').allInnerTexts() : []
      const mine = buttons.map((one) => one.trim())
      // Taking it away still works.
      if (mine.includes('Remove')) await ben.page.locator('.warning.failed').getByRole('button', { name: 'Remove' }).click()
      const gone = await until(async () => !(await ben.page.locator('.warning.failed').count()), 8000)
      const now = (await ben.messages()).slice(-3).map((one) => [one.text, one.state])
      // The tests after this one want him there.
      await ask(ann, 'rooms.invite', { room: group, user: ben.owner.user }); await until(async () => (await ben.rooms()).find((one) => one.id === group)?.invited, 15_000); await ask(ben, 'rooms.accept', { room: group })
      await until(async () => (await ask(ben, 'rooms.info', { room: group })).people?.length === 3, 15_000)
      return { there: failed ? mine.includes('Try again') || !gone : null, seen: { out, mine, gone, now } }
    },
  },
  B93: {
    words: 'Someone’s app is closed in the middle of a call: whoever calls back at once sees “Ringing…”, and nothing rings there',
    async run({ ann, ben, pair }, c) {
      await c.move(ann, 'call', { room: pair, video: false })
      if (!(await until(async () => (await ben.look()).incoming, 30_000, 100))) return { there: null, seen: 'the first call didn’t ring' }
      await c.move(ben, 'answer')
      await until(async () => (await ann.look()).call === 'on' || (await ann.page.locator('[data-testid=call][data-status=on]').count()), 20_000)
      await ben.crash(500)
      if ((await ann.look()).call) await c.move(ann, 'hangup')
      await c.move(ann, 'call', { room: pair, video: false })
      const from = Date.now()
      const rang = await until(async () => (await ben.look()).incoming, 25_000, 100)
      const after = Date.now() - from
      // It goes on ringing, and can be answered.
      await wait(2500)
      const still = Boolean((await ben.look()).incoming)
      if (still) await c.move(ben, 'answer')
      const on = still && await until(async () => ann.page.locator('[data-testid=call][data-status=on]').count(), 20_000)
      const seen = { rang: Boolean(rang), after, still, on: Boolean(on) }
      if ((await ann.look()).call) await c.move(ann, 'hangup').catch(() => {})
      return { there: !(rang && still && on), seen }
    },
  },
  B92: {
    words: 'A message or a change that doesn’t go through comes back into the text box while its writer is at something else, and takes the box away from it',
    async run({ ben, pair }) {
      await ben.enter(pair); await until(async () => (await ben.look()).draft !== null, 12_000)
      const box = () => ben.look().then((one) => one.draft)
      const say = async (text) => { await ben.field.fill(text); await ben.field.press('Enter') }
      await say('one apple'); await say('two pears')
      const id = (text) => until(async () => (await ben.messages()).find((one) => one.text === text && one.event)?.event, 15_000)
      const first = await id('one apple'), second = await id('two pears')
      // From now on the engine takes neither messages nor changes, and says so late.
      await ben.page.evaluate(() => {
        const under = Object.getPrototypeOf(window.WebSocket).prototype, { send } = under
        under.send = function (data) {
          // A call has a connection of its own, which doesn't speak JSON.
          if (typeof data !== 'string') return send.call(this, data)
          const { id, command } = JSON.parse(data)
          if (!/^timeline\.(edit|send)$/.test(command)) return send.call(this, data)
          setTimeout(() => this.dispatchEvent(new MessageEvent('message', { data: JSON.stringify({ id, error: { code: 'server', message: 'not now' } }) })), 1500)
        }
      })
      const seen = {}
      // A change fails while something new is being written.
      await ben.menu(first, 'Edit'); await ben.field.fill('one plum'); await ben.button('Save').click()
      await ben.field.fill('something new'); await wait(2500); seen.new = await box()
      // Picked again, the message has the words that didn't go through, and then the box is as it was.
      await ben.menu(first, 'Edit'); await wait(200); seen.again = await box()
      await ben.page.locator('.editing').getByRole('button', { name: 'Stop' }).click(); await wait(200); seen.stopped = await box()
      // A message fails while another one is being changed.
      await say('three figs'); await ben.menu(second, 'Edit'); await wait(2500); seen.editing = await box()
      await ben.page.locator('.editing').getByRole('button', { name: 'Stop' }).click(); await wait(200); seen.failed = await box()
      // With an empty box a change that failed comes back by itself, as before.
      await ben.field.fill(''); await ben.menu(second, 'Edit'); await ben.field.fill('two plums'); await ben.button('Save').click(); await wait(2500); seen.back = await box()
      const right = { new: 'something new', again: 'one plum', stopped: 'something new', editing: 'two pears', failed: 'three figs', back: 'two plums' }
      return { there: first && second ? Object.keys(right).some((key) => right[key] !== seen[key]) : null, seen }
    },
  },
  B91: {
    words: 'Someone starts a chat with a person who has just invited them to one: now there are two chats, and each writes in their own',
    async run({ ben }, c) {
      const otto = await c.add('otto', ['desktop']), [g] = otto.gadgets
      const ask = (who, command, args = {}) => who.page.evaluate(([command, args]) => window.ear.run(command, args).catch((error) => ({ error: error.message })), [command, args])
      const first = (await ask(ben, 'rooms.start_chat', { user: otto.user })).room
      const invited = await until(async () => (await ask(g, 'rooms.list')).rooms?.some((one) => one.id === first && one.invited), 20_000)
      const second = (await ask(g, 'rooms.start_chat', { user: ben.owner.user })).room
      await ask(g, 'timeline.open', { room: second }); await ask(ben, 'timeline.open', { room: first })
      await ask(g, 'timeline.send', { room: second, text: 'hello ben', mentions: [] })
      const came = await until(async () => ((await ask(ben, 'timeline.open', { room: first })).items ?? []).some((one) => one.text === 'hello ben'), 20_000, 500)
      const again = (await ask(ben, 'rooms.start_chat', { user: otto.user })).room
      return { there: first && invited ? !(came && second === first && again === first) : null, seen: { invited, same: second === first, came, again: again === first } }
    },
  },
  B90: {
    words: 'Each time a chat is opened one more task watches who types there, and it stays when the chat is closed: the app hears each news many times over',
    async run({ ann, ben, pair }) {
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).catch((error) => ({ error: error.message })), [command, args])
      for (let turn = 0; turn < 20; turn++) { await ask(ben, 'timeline.open', { room: pair }); await ask(ben, 'timeline.close', { room: pair }) }
      await ask(ben, 'timeline.open', { room: pair }); await ask(ann, 'timeline.open', { room: pair })
      await wait(1000)
      const heard = () => ben.page.evaluate(() => window.ear.typing ?? 0)
      const before = await heard()
      await ask(ann, 'timeline.typing', { room: pair, on: true })
      const came = await until(async () => await heard() > before, 15_000)
      await wait(1000)
      const times = await heard() - before
      return { there: came ? times > 2 : null, seen: { times } }
    },
  },
  B89: {
    words: 'Someone removes a device and signs in there again: it can’t open some of the older messages that they wrote themselves',
    async run({ ben }, c) {
      const mei = await c.add('mei', ['desktop', 'phone'])
      const [desktop, phone] = mei.gadgets, rooms = [], said = []
      const ask = (who, command, args = {}) => who.page.evaluate(([command, args]) => window.ear.run(command, args).catch((error) => ({ error: error.message })), [command, args])
      for (const name of ['One', 'Two', 'Three', 'Four']) rooms.push(await c.together(mei, [ben.owner], name))
      await until(async () => (await phone.rooms())?.length >= rooms.length, 20_000)
      // A new recovery key makes new room keys as well.
      await c.move(desktop, 'newkey')
      for (const room of rooms) for (const who of [desktop, ben]) { await until(async () => !(await ask(who, 'timeline.open', { room })).error, 20_000); said.push((await ask(who, 'timeline.send', { room, text: `from ${who.owner.id}`, mentions: [] }))?.error) }
      // A new device has only the newest message of each chat at first.
      const texts = async (who) => { let all = 0; for (const room of rooms) { const found = ((await ask(who, 'timeline.open', { room })).items ?? []).filter((one) => /^from /.test(one.text)).length; all += found; if (found < 2) await ask(who, 'timeline.older', { room }) } return all }
      if (!(await until(async () => await texts(phone) === 8, 30_000, 1000))) return { there: null, seen: { said, phone: await texts(phone) } }
      await wait(5000)
      await c.move(phone, 'kick', { name: desktop.name })
      const opens = await until(async () => await texts(desktop) === 8, 15_000, 1000)
      return { there: !opens, seen: { desktop: await texts(desktop), phone: await texts(phone) } }
    },
  },
  B88: {
    words: 'The line breaks before the server says that it has a message, and the sender changes the words: the others keep the first ones for ever',
    async run({ ben }, c) {
      const tara = c.people.tara ?? await c.add('tara', ['phone', 'desktop'])
      const room = await c.together(ben.owner, [tara], 'Changed words')
      const [phone] = tara.gadgets
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).catch((error) => ({ error: error.message })), [command, args])
      const texts = async (who) => ((await ask(who, 'timeline.open', { room })).items ?? []).filter((one) => /^at /.test(one.text)).map((one) => one.text)
      // The first message takes the keys along.
      await ask(phone, 'timeline.send', { room, text: 'hello', mentions: [] })
      if (!(await until(async () => ((await ask(ben, 'timeline.open', { room })).items ?? []).some((one) => one.text === 'hello'), 20_000))) return { there: null, seen: 'the first message didn’t come' }
      phone.engine.line.set('deaf')
      await ask(phone, 'timeline.send', { room, text: 'at eight', mentions: [] })
      const came = await until(async () => (await texts(ben)).includes('at eight'), 10_000, 100)
      await wait(500); phone.engine.line.set('cut'); await wait(300)
      const mine = (await ask(phone, 'timeline.open', { room })).items.find((one) => one.text === 'at eight')
      const said = await ask(phone, 'timeline.edit', { room, transaction: mine?.transaction, event: mine?.event, text: 'at nine' })
      await wait(500); const own = await texts(phone)
      phone.engine.line.set('good')
      const right = await until(async () => JSON.stringify([await texts(ben), await texts(phone)]) === '[["at nine"],["at nine"]]', 25_000, 500)
      return { there: came ? !right : null, seen: { said, own, ben: await texts(ben), phone: await texts(phone) } }
    },
  },
  B87: {
    words: 'Three quick taps give a reaction, take it back and give it again: in one of five cases it’s gone in the end',
    async run({ ben }, c) {
      const tara = c.people.tara ?? await c.add('tara', ['phone', 'desktop'])
      const room = await c.together(ben.owner, [tara], 'Three taps')
      const [phone] = tara.gadgets, count = 40
      await many(ben, room, count, 'tap')
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).catch((error) => ({ error: error.message })), [command, args])
      const items = async (who) => ((await ask(who, 'timeline.open', { room })).items ?? []).filter((one) => one.event && /^tap /.test(one.text))
      await until(async () => { if ((await items(phone)).length === count) return true; await ask(phone, 'timeline.older', { room }); return false }, 40_000, 500)
      const events = (await items(phone)).map((one) => one.event)
      for (const event of events) await Promise.all([0, 1, 2].map(() => ask(phone, 'timeline.react', { room, event, key: '👍' })))
      const missing = async (who) => count - (await items(who)).length
      const wrong = async (who) => (await items(who)).filter((one) => one.reactions.length !== 1).length + await missing(who)
      const right = await until(async () => { if (!(await wrong(ben)) && !(await wrong(phone))) return true; await Promise.all([ben, phone].map((who) => ask(who, 'timeline.older', { room }))); return false }, 45_000, 1000)
      return { there: events.length === count ? !right : null, seen: { messages: events.length, wrong: [await wrong(ben), await wrong(phone)], missing: [await missing(ben), await missing(phone)] } }
    },
  },
  B85: {
    words: 'Someone reads near the beginning of a chat, and the word that it is the beginning comes a moment later: the next move of the wheel throws them down by half a page',
    async run({ ann: g, ben, cleo }, c) {
      const room = await c.together(g.owner, [ben.owner, cleo.owner], 'From the start')
      // More than are drawn at once.
      await many(ben, room, 135, 'word')
      await g.enter(room)
      if (!(await until(async () => (await g.messages()).at(-1)?.text === 'word 135', 150_000))) return { there: null, seen: 'the messages didn’t come' }
      const third = await until(async () => { const { items } = await ben.page.evaluate((room) => window.ear.run('timeline.open', { room }), room); await ben.page.evaluate((room) => window.ear.run('timeline.older', { room }), room); return items.find((one) => one.text === 'word 3')?.event }, 20_000)
      // The mark for the beginning comes four seconds after the messages.
      await g.page.addInitScript(() => {
        const { set } = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(WebSocket.prototype), 'onmessage')
        window.mark = null
        const hold = (heard) => (event) => ['"timeline.changes"', '"kind":"start"'].every((part) => String(event.data).includes(part)) ? void (window.mark = 'held', setTimeout(() => { heard(event); window.mark = 'came' }, 4000)) : heard(event)
        Object.defineProperty(WebSocket.prototype, 'onmessage', { set(heard) { set.call(this, hold(heard)) } })
      })
      await g.crash(100)
      await until(async () => (await g.rooms())?.some((one) => one.id === room), 15_000)
      if (!(await g.enter(room))) return { there: null, seen: 'the chat didn’t open' }
      const view = g.page.locator('.timeline')
      const box = await until(() => view.boundingBox(), 15_000); await g.page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)
      const row = () => g.page.evaluate((event) => { const view = document.querySelector('.timeline'), one = document.querySelector(`[data-event="${event}"]`); return one ? Math.round(one.getBoundingClientRect().top - view.getBoundingClientRect().top) : null }, third)
      const up = async () => { await g.page.mouse.wheel(0, -4000); await wait(150); return (await row()) !== null && g.page.evaluate(() => document.querySelector('.timeline').scrollTop < 5) }
      if (!(await until(up, 25_000))) return { there: null, seen: 'the oldest messages didn’t come' }
      const held = await g.page.evaluate(() => window.mark)
      await until(() => g.page.evaluate(() => window.mark === 'came'), 15_000); await wait(500)
      const before = await row(); await g.page.mouse.wheel(0, 20); await wait(800)
      const after = await row()
      return { there: Math.abs(before - after) > 60, seen: { held, before, after } }
    },
  },
  B84: {
    words: 'On a slow line someone takes a reaction back and gives it again at once: a moment later it’s gone for everyone',
    async run({ ben }, c) {
      const tara = c.people.tara ?? await c.add('tara', ['phone', 'desktop'])
      const room = await c.together(ben.owner, [tara], 'On off on')
      const [phone, desktop] = tara.gadgets
      await many(ben, room, 1, 'like')
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).catch((error) => ({ error: error.message })), [command, args])
      const item = async (who) => (await ask(who, 'timeline.open', { room })).items?.find((one) => one.text === 'like 1')
      const event = await until(async () => (await item(phone))?.event, 20_000)
      const react = () => ask(phone, 'timeline.react', { room, event, key: '👍' })
      await react()
      if (!(await until(async () => (await item(ben))?.reactions.length === 1, 20_000))) return { there: null, seen: 'the first reaction didn’t come' }
      await wait(1500)
      phone.engine.line.set('slow'); await wait(300)
      const said = await Promise.all([react(), react()])
      phone.engine.line.set('good'); await wait(6000)
      const seen = []
      for (const who of [ben, phone, desktop]) seen.push((await item(who))?.reactions.length)
      return { there: seen.some((one) => one !== 1), seen: { seen, said } }
    },
  },
  B83: {
    words: 'On a slow device the news that a chat is loaded to its beginning comes before the messages: someone who taps an old quoted message is told that it isn’t on this device',
    async run({ ann: g, ben, cleo }, c) {
      const room = await c.together(g.owner, [ben.owner, cleo.owner], 'Too early')
      await many(ben, room, 1, 'the first of these')
      const old = await until(() => ben.page.evaluate(async (room) => (await window.ear.run('timeline.open', { room })).items.filter((item) => item.kind === 'message' && item.event).at(-1), room), 20_000)
      await many(ben, room, 60, 'later')
      await ben.page.evaluate(([room, reply]) => window.ear.run('timeline.send', { room, text: 'about that', mentions: [], reply_to: reply }), [room, old.event])
      await g.enter(room)
      if (!(await until(async () => (await g.messages()).at(-1)?.text === 'about that', 100_000))) return { there: null, seen: 'the messages didn’t come' }
      // What was loaded comes seven seconds after the answers, and all of it in its order.
      await g.page.addInitScript(() => {
        const { set } = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(WebSocket.prototype), 'onmessage')
        const hold = (heard) => (event) => String(event.data).includes('"timeline.changes"') ? void setTimeout(() => heard(event), 7000) : heard(event)
        Object.defineProperty(WebSocket.prototype, 'onmessage', { set(heard) { set.call(this, hold(heard)) } })
      })
      await g.crash(100)
      await until(async () => (await g.rooms())?.some((one) => one.id === room), 15_000)
      if (!(await g.enter(room))) return { there: null, seen: 'the chat didn’t open' }
      await g.page.locator('.message').last().locator('.quoted').click()
      const said = () => g.page.getByText('isn’t on this device').count()
      let told = false
      const shown = Boolean(await until(async () => { told ||= (await said()) > 0; return g.page.evaluate((event) => {
        const [row, view] = [document.querySelector(`[data-event="${event}"]`), document.querySelector('.timeline').getBoundingClientRect()]
        const at = row?.getBoundingClientRect()
        return Boolean(at && at.top >= view.top - 1 && at.bottom <= view.bottom + 1)
      }, old.event) }, 40_000))
      return { there: told || !shown, seen: { told, shown } }
    },
  },
  B107: {
    words: 'A text that is too long for the server: it only says “Not sent”, and trying again never helps',
    async run({ ann: g, ben }, c) {
      const room = await c.together(g.owner, [ben.owner], 'Long letters')
      await g.enter(room); await ben.enter(room)
      const put = (text) => g.page.evaluate((text) => { const box = document.querySelector('.composer textarea'); Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set.call(box, text); box.dispatchEvent(new Event('input', { bubbles: true })); box.focus() }, text)
      const send = async (text) => { await put(text); await wait(200); await g.page.keyboard.press('Enter') }
      const long = `${'word '.repeat(9000)}#fits`, longer = `${'word '.repeat(9400)}#over`
      await send(long); const fits = await until(async () => (await texts(ben)).some((one) => one.endsWith('#fits')), 20_000)
      await send(longer)
      const said = await until(async () => (await g.look()).toasts.map((one) => one.text ?? one).find((one) => /too long/.test(one)), 5000)
      const kept = await until(async () => (await g.look()).draft?.endsWith('#over'), 5000)
      const failed = (await g.messages()).filter((one) => one.state === 'failed').length
      return { there: !fits || !said || !kept || failed > 0, seen: { fits, said, kept, failed } }
    },
  },
  B110: {
    words: 'Someone blocks a member of a group for a while: a message that was changed meanwhile keeps its old words, and one that was deleted can still be read',
    async run({ ann, ben, cleo }, c) {
      const run = (g, command, args = {}) => g.page.evaluate(([command, args]) => window.ear.run(command, args).then((answer) => answer ?? 'done', (error) => ({ error: error.message })), [command, args])
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], 'Blocked for a while')
      for (const text of ['the first plan', 'a secret', 'the last one']) await c.move(ann, 'say', { room, text })
      const has = (text) => until(async () => (await ben.messages()).some((one) => one.text === text), 15_000)
      await ben.enter(room)
      if (!(await has('the last one'))) return { there: null, seen: 'the messages didn’t come' }
      await run(ben, 'people.block', { user: ann.owner.user, on: true }); await wait(2500)
      await ann.enter(room)
      const theirs = async (text) => (await ann.messages()).find((one) => one.text === text).event
      await run(ann, 'timeline.edit', { room, event: await theirs('the first plan'), text: 'the second plan' })
      await run(ann, 'timeline.delete', { room, event: await theirs('a secret') })
      // With this, the server goes on: what it left out before never comes.
      await c.move(cleo, 'say', { room, text: 'from someone else' })
      if (!(await has('from someone else'))) return { there: null, seen: 'the others can’t be read while someone is blocked' }
      await run(ben, 'people.block', { user: ann.owner.user, on: false })
      await ben.enter(room)
      const back = await has('the last one')
      const changed = await has('the second plan')
      const texts = (await ben.messages()).map((one) => one.text)
      return { there: !(back && changed && !texts.includes('a secret') && !texts.includes('the first plan')), seen: { texts } }
    },
  },
  B129: {
    words: 'With app lock after one minute, the app locks while someone still speaks into a voice message or listens to one, and what they said is gone',
    async run({ ann, ben, pair }, c) {
      await ann.enter(pair)
      await ann.page.evaluate(() => window.ear.run('app.set_passcode', { passcode: '271828' }))
      const skip = (ms) => ann.page.evaluate((ms) => { const now = Date.now; Date.now = () => now() + ms }, ms)
      await settings(ann, 'App lock'); await ann.page.getByLabel('Lock after').selectOption('1'); await ann.home(); await ann.enter(pair)
      await ann.button('Record a voice message').click(); await wait(1500)
      // Two minutes go by for the app, bit by bit. All at once would be a computer that slept, and that one has to lock.
      for (let n = 0; n < 5; n++) { await skip(25_000); await wait(1500) }
      const speaking = await ann.look()
      const goesOn = speaking.heading !== 'Locked.' && speaking.recording
      if (goesOn) { await ann.button('Throw away').click(); await wait(1500); await skip(125_000) }
      // Without any of that it locks.
      const locks = await until(async () => (await ann.look()).heading === 'Locked.', 6000)
      if (locks) { await ann.page.getByLabel('Passcode').fill('271828'); await ann.button('Unlock').click(); await until(async () => (await ann.look()).heading !== 'Locked.', 20_000) }
      await ann.page.evaluate(() => window.ear.run('app.set_passcode', { passcode: null, current: '271828' }))
      await ann.reload()
      return { there: !goesOn || !locks, seen: { goesOn: Boolean(goesOn), locks: Boolean(locks) } }
    },
  },
  B128: {
    words: 'Someone reads further up, and five messages come at once after the connection was away: the button to the end says “1”',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Counting')
      for (let n = 1; n < 25; n++) await c.move(ann, 'say', { room, text: `line ${n}\nand another\nand one more` })
      await ann.enter(room)
      // Or what is still on its way stands below the news.
      await until(async () => (await ann.messages()).every((one) => !one.own || one.state === 'sent'), 60_000)
      await ann.page.locator('.timeline').hover(); await ann.page.mouse.wheel(0, -900); await wait(800)
      const say = async (text) => ben.page.evaluate(([room, text]) => window.ear.run('timeline.send', { room, text, mentions: [] }), [room, text])
      ann.engine.line.set('cut')
      await ben.enter(room)
      for (let n = 1; n <= 5; n++) await say(`news ${n}`)
      await wait(4000)
      ann.engine.line.set('good')
      const badge = ann.page.locator('.to-end .badge')
      await badge.waitFor({ timeout: 40_000 }); await wait(2500)
      const says = await badge.innerText()
      await say('one more'); await wait(2500)
      const then = await badge.innerText()
      await ann.page.locator('.to-end').click(); await ann.home()
      return { there: says !== '5' || then !== '6', seen: { says, then } }
    },
  },
  B127: {
    words: 'Someone flies to another time zone with the app open: all times stay those of home until the app is started again',
    async run({ ann, ben, pair }, c) {
      await c.move(ben, 'say', { room: pair, text: 'what time is it there?' })
      await ann.enter(pair); await until(async () => (await ann.messages()).some((one) => /what time/.test(one.text)), 15_000)
      const cdp = await ann.page.context().newCDPSession(ann.page)
      const times = async () => [await ann.page.locator('.message', { hasText: 'what time is it' }).last().locator('time').innerText(), await ann.page.locator('.chat-row[aria-current] time').innerText().catch(() => null)]
      await cdp.send('Emulation.setTimezoneOverride', { timezoneId: 'Asia/Kolkata' }); await wait(6500)
      const home = await times()
      await cdp.send('Emulation.setTimezoneOverride', { timezoneId: 'America/New_York' }); await wait(6500)
      const away = await times(), { title } = await ann.look()
      await cdp.send('Emulation.setTimezoneOverride', { timezoneId: '' }); await wait(6000)
      return { there: home[0] === away[0], seen: { home, away, title } }
    },
  },
  B126: {
    words: 'A voice message goes on playing when someone calls, and into the call',
    async run({ ann, ben, cleo, pair, second }, c) {
      await c.move(ben, 'voice', { room: pair, ms: 7000, away: false })
      await ann.enter(pair)
      const play = ann.page.getByRole('button', { name: 'Play voice message' }).last()
      await play.waitFor({ timeout: 20_000 })
      await ann.page.evaluate(() => { window.sounds = []; const { Audio } = window; window.Audio = function (...args) { const one = new Audio(...args); window.sounds.push(one); return one } })
      await play.click()
      const loud = () => ann.page.evaluate(() => window.sounds.some((one) => !one.paused && !one.ended))
      const began = await until(loud, 8000)
      await c.move(cleo, 'call', { room: second, video: false })
      const rang = await until(async () => (await ann.look()).incoming, 15_000)
      await wait(300)
      const over = await ann.page.evaluate(() => window.sounds.at(-1).ended), goesOn = await loud()
      await ann.button('Decline').click().catch(() => {}); await wait(500)
      await cleo.button('Leave the call').first().click({ timeout: 4000 }).catch(() => {})
      await ann.reload()
      return { there: !began || !rang || over ? null : goesOn, seen: { began: Boolean(began), rang: Boolean(rang), over, goesOn } }
    },
  },
  B125: {
    words: 'In a call that fills the window, Ctrl V turns the camera on, and so does a V in the list of microphones; a held M turns the microphone on and off',
    async run({ ann, ben, pair }, c) {
      await c.move(ann, 'call', { room: pair, video: false })
      const inCall = await until(async () => ['full', 'big', 'large'].includes((await ann.look()).call) || (await ann.look()).call, 15_000)
      if (await ann.page.getByRole('button', { name: 'Make the call small' }).count() === 0) await ann.page.locator('.small-call').click().catch(() => {})
      await wait(1000); await ann.page.locator('section.call').focus()
      const state = () => ann.page.evaluate(() => [...document.querySelectorAll('section.call button[aria-label]')].map((one) => one.getAttribute('aria-label')).join())
      const before = await state()
      await ann.page.keyboard.press('Control+v'); await wait(1500)
      const pasted = await state()
      const key = (args) => ann.page.evaluate((args) => document.querySelector('section.call').dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...args })), args)
      await key({ key: 'ь', code: 'KeyM' })
      for (let n = 0; n < 3; n++) { await wait(60); await key({ key: 'ь', code: 'KeyM', repeat: true }) }
      await wait(800)
      const muted = await state()
      await ann.button('Microphone, camera and speaker').click()
      const list = ann.page.locator('.dialog select').first(); await list.waitFor({ timeout: 8000 })
      await list.press('v'); await wait(1200)
      const picked = await state()
      await ann.page.keyboard.press('Escape'); await wait(500)
      const big = await ann.page.locator('section.call').count()
      await ann.button('Leave the call').first().click(); await until(async () => !(await ann.look()).call, 10_000); await ann.home(); await ben.home()
      return { there: !inCall ? null : pasted !== before || muted === before || /camera off/.test(picked) || !big, seen: { before, pasted, muted, picked, big } }
    },
  },
  B124: {
    words: 'Alt and an arrow go to another chat than the one that stands next in the list, once a chat is pinned; and on a Russian keyboard Ctrl N and Ctrl K do nothing',
    async run({ ann, ben }, c) {
      const rooms = []
      for (const name of ['Lowest', 'Middle', 'Upper']) rooms.push(await c.together(ann.owner, [ben.owner], name))
      await c.move(ann, 'pin', { room: rooms[0], entry: 'Pin' }); await wait(800)
      const rows = () => ann.page.locator('.chat-list .list-scroll > ul').first().locator('.chat-row b').allTextContents()
      const inOrder = (await rows()).slice(0, 4)
      await ann.page.locator('.chat-row', { hasText: inOrder[0] }).first().click(); await wait(600)
      const went = [(await ann.look()).title]
      for (let n = 0; n < 3; n++) { await ann.page.keyboard.press('Alt+ArrowDown'); await wait(500); went.push((await ann.look()).title) }
      const press = (key, code) => ann.page.evaluate(([key, code]) => window.dispatchEvent(new KeyboardEvent('keydown', { key, code, ctrlKey: true, bubbles: true, cancelable: true })), [key, code])
      await press('т', 'KeyN'); await wait(500)
      const { dialogs } = await ann.look(); await ann.tidy()
      await press('л', 'KeyK'); await wait(300)
      const search = await ann.page.evaluate(() => document.activeElement?.type === 'search')
      await c.move(ann, 'pin', { room: rooms[0], entry: 'Unpin' }); await ann.home()
      return { there: went.join() !== inOrder.join() || !dialogs.length || !search, seen: { inOrder, went, dialogs, search } }
    },
  },
  B123: {
    words: 'With read receipts turned off, a chat counts as unread for ever, however often one reads it; and “Mark as read” opens the chat',
    async run({ ann, ben, cleo, pair }, c) {
      const one = await c.together(ann.owner, [ben.owner], 'Reading'), two = await c.together(ann.owner, [ben.owner], 'Elsewhere')
      const unread = async (room) => (await ann.rooms()).find((each) => each.id === room)?.unread
      const turn = async (on) => {
        await settings(ann, 'Notifications')
        const one = ann.page.getByRole('switch', { name: /Read receipts/ })
        // A second tap at the same place, right after the first, wouldn't count.
        await wait(500)
        if (await one.getAttribute('aria-checked') !== String(on)) await one.click()
        await wait(300)
        if (await one.getAttribute('aria-checked') !== String(on)) throw new Error('the switch didn’t move')
        await ann.home()
      }
      await turn(false)
      await ann.enter(two)
      for (const text of ['first', 'second']) await c.move(ben, 'say', { room: one, text })
      const came = await until(async () => await unread(one) === 2, 15_000)
      await ann.enter(one); await wait(2500); await ann.enter(two)
      const read = await until(async () => await unread(one) === 0, 8000)
      // Ben hears nothing of it.
      const told = (await ben.page.evaluate((room) => window.ear.run('timeline.open', { room }), one)).items.some((item) => item.read_by?.some((user) => user === ann.owner.user) && item.text === 'second')
      await c.move(ben, 'say', { room: one, text: 'third' })
      await until(async () => await unread(one) >= 1, 15_000)
      await ann.page.locator('.chat-row', { hasText: 'Reading' }).first().click({ button: 'right' })
      await ann.page.getByRole('menuitem', { name: 'Mark as read' }).click()
      const marked = await until(async () => await unread(one) === 0, 8000)
      const { title } = await ann.look()
      await turn(true)
      return { there: !came ? null : !read || told || !marked || title !== 'Elsewhere', seen: { read: Boolean(read), told, marked: Boolean(marked), title } }
    },
  },
  B122: {
    words: 'Someone opens their devices, the people they blocked or their profile without a connection: the page stays empty, also when the connection is back',
    async run({ ann }) {
      const shows = { Devices: '.settings .card-actions', 'Blocked people': 'text=You haven’t blocked anyone', profile: null }
      const empty = []
      for (const page of Object.keys(shows)) {
        await ann.home()
        ann.engine.line.set('cut')
        await until(async () => (await ann.look()).online === 'offline', 20_000)
        await settings(ann, page === 'profile' ? undefined : page)
        if (page === 'profile') await ann.page.locator('.profile-row').click()
        // Until the app gives up asking.
        await wait(14_000)
        ann.engine.line.set('good')
        await until(async () => (await ann.look()).online === 'online', 45_000)
        const there = async () => (page === 'profile' ? (await ann.page.getByLabel('Name', { exact: true }).inputValue()) !== '' : (await ann.page.locator(shows[page]).count()) > 0)
        if (!(await until(there, 8000))) empty.push(page)
      }
      await ann.home()
      return { there: empty.length > 0, seen: { empty } }
    },
  },
  B121: {
    words: 'Blocking someone doesn’t work out, and the chat goes all the same; a new name for a group is gone when it can’t be saved, and so is one’s own name after picking a picture; the same picture can’t be picked again',
    async run({ ann, ben, second }, c) {
      const group = await c.together(ann.owner, [ben.owner], 'Old name')
      const details = async (room) => { await ann.enter(room); await wait(600); await ann.button('Chat details').first().click(); await ann.page.locator('.details').waitFor() }
      await details(group)
      ann.engine.line.set('cut')
      await ann.button('Rename').click()
      const name = ann.page.getByLabel('Group name'); await name.fill('New name'); await ann.button('Save').click()
      await wait(9000)
      const kept = await name.count() ? await name.inputValue() : null
      ann.engine.line.set('good')
      if (kept) { await ann.button('Save').click(); await until(async () => !(await name.count()), 15_000) }
      const called = async () => (await ann.rooms()).find((one) => one.id === group)?.name
      await until(async () => await called() === 'New name', 8000)
      const renamed = await called()
      const picker = ann.page.locator('.details input[type=file]')
      await picker.setInputFiles(file(c, 'photo', 'face')); await wait(2500)
      const free = await picker.evaluate((one) => one.files.length === 0)
      await ann.home()
      // Their own name, half typed, and then a picture.
      await settings(ann); await ann.page.locator('.profile-row').click()
      const own = ann.page.getByLabel('Name', { exact: true })
      await until(async () => (await own.inputValue()) !== '', 6000)
      await own.fill('Annabel')
      await ann.page.locator('.with-camera input[type=file]').setInputFiles(file(c, 'photo', 'face')); await wait(4000)
      const typed = await own.inputValue()
      await ann.home()
      // The server doesn't take the list of the people who are blocked.
      const chat = second
      await ann.page.evaluate(() => { const { send } = WebSocket.prototype; WebSocket.prototype.send = function (data) { send.call(this, /"people.block"/.test(data) ? data.replace('"on":true', '"on":"?"') : data) } })
      await details(chat)
      await ann.page.locator('.details .row', { hasText: 'Block' }).click()
      await ann.button('Block').last().click(); await wait(4000)
      const there = (await ann.rooms()).some((one) => one.id === chat)
      await ann.reload()
      // It goes through later by itself, or it still stands there to be saved again.
      return { there: ![null, 'New name'].includes(kept) || renamed !== 'New name' || !free || typed !== 'Annabel' || !there, seen: { kept, renamed, free, typed, chatStays: there } }
    },
  },
  B120: {
    words: 'A second tap on a voice message that still loads plays it twice, two of them play at the same time, and one without any sound can be sent, which nobody can play',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Listen')
      for (let n = 0; n < 2; n++) { await c.move(ben, 'voice', { room, ms: 4000, away: false }); await wait(600) }
      await ann.enter(room)
      const plays = ann.page.getByRole('button', { name: 'Play voice message' })
      if (!(await until(async () => await plays.count() === 2, 20_000))) return { there: null, seen: 'the voice messages didn’t come' }
      await ann.page.evaluate(() => {
        window.sounds = []
        const { Audio, fetch } = window
        window.Audio = function (...args) { const one = new Audio(...args); window.sounds.push(one); return one }
        const { send } = WebSocket.prototype
        WebSocket.prototype.send = function (data) { if (/"media\.|"files\./.test(data)) setTimeout(() => send.call(this, data), 900); else send.call(this, data) }
      })
      const loud = () => ann.page.evaluate(() => window.sounds.filter((one) => !one.paused && !one.ended).length)
      await plays.first().click(); await wait(450); await plays.first().click()
      const made = await until(() => loud(), 8000); await wait(700)
      const twice = await loud()
      await plays.last().click(); await until(async () => await ann.page.evaluate(() => window.sounds.at(-1)?.currentTime > 0.1), 5000); await wait(300)
      const both = await loud()
      // A microphone that gives nothing.
      await ann.page.evaluate(() => { window.sounds.forEach((one) => one.pause()); Object.defineProperty(MediaRecorder.prototype, 'ondataavailable', { configurable: true, set() {} }) })
      const before = (await ann.messages()).length
      await ann.button('Record a voice message').click(); await wait(1300)
      await ann.button('Send voice message').click(); await wait(2500)
      const { toasts, recording } = await ann.look(), empty = (await ann.messages()).length - before
      await ann.reload()
      return { there: !made ? null : twice !== 1 || both !== 1 || empty > 0 || recording, seen: { twice, both, empty, recording, says: toasts.map((one) => one.text) } }
    },
  },
  B119: {
    words: 'Someone forwards a message, doesn’t wait for it and opens the chat it goes to: from then on that chat shows nothing new',
    async run({ ann, ben }, c) {
      const from = await c.together(ann.owner, [ben.owner], 'From here'), to = await c.together(ann.owner, [ben.owner], 'To there')
      await c.move(ann, 'say', { room: from, text: 'take this along' })
      await ann.enter(from)
      await ann.page.evaluate(() => {
        const { send } = WebSocket.prototype
        WebSocket.prototype.send = function (data) { if (/"timeline.send"/.test(data)) { WebSocket.prototype.send = send; setTimeout(() => send.call(this, data), 2500) } else send.call(this, data) }
      })
      await ann.page.locator('.bubble', { hasText: 'take this along' }).last().click({ button: 'right' })
      await ann.page.getByRole('menuitem', { name: 'Forward' }).click()
      await ann.page.locator('.dialog .person', { hasText: 'To there' }).click(); await wait(300)
      await ann.page.keyboard.press('Escape'); await wait(300)
      await ann.page.locator('.chat-row', { hasText: 'To there' }).first().click()
      const went = await until(async () => (await ann.look()).title === 'To there' && (await texts(ann)).includes('take this along'), 10_000); await wait(1500)
      await c.move(ben, 'say', { room: to, text: 'and now?' })
      const came = await until(async () => (await texts(ann)).includes('and now?'), 12_000)
      await ann.home()
      return { there: went ? !came : null, seen: { went: Boolean(went), came: Boolean(came) } }
    },
  },
  B118: {
    words: 'Someone who clicks everything twice: “Send” turns the microphone on, a name in “New chat” starts two chats, the details of a chat open and close again',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Twice')
      await ann.enter(room); await wait(800)
      await ann.field.fill('only once')
      await ann.button('Send').dblclick()
      await wait(1500)
      const { recording } = await ann.look()
      await ann.tidy()
      await ann.button('Chat details').first().dblclick(); await wait(700)
      const { details } = await ann.look()
      await ann.home()
      // A new person, or the chat that is there would be opened.
      const dora = (await c.add('dora', ['desktop'])).gadgets[0]
      const before = (await ann.rooms()).length
      const start = () => ann.page.evaluate((user) => Promise.all([1, 2].map(() => window.ear.run('rooms.start_chat', { user }))), dora.owner.user)
      const [one, two] = await start()
      await wait(2500)
      const made = (await ann.rooms()).length - before
      // The keyboard and quick work at two places go on as they were.
      await ann.enter(room); await wait(400)
      await ann.button('Emoji').click(); await ann.page.locator('.emoji-grid button').first().waitFor()
      for (let n = 0; n < 3; n++) await ann.page.locator('.emoji-grid button').first().click({ delay: 10 })
      const three = [...(await ann.look()).draft].length
      await ann.field.fill(''); await ann.home()
      return { there: recording || !details || one.room !== two.room || made !== 1, seen: { recording, details, same: one.room === two.room, made, three } }
    },
  },
  B117: {
    words: 'A voice message that the device can’t take, for example with a full disk, is lost. Two quick taps on its “Send” send it twice, and the Enter that ends a Japanese word in a caption sends the picture',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Voice')
      await ann.enter(room); await wait(800)
      const send = ann.button('Send voice message')
const voices = async () => (await ben.page.evaluate((room) => window.ear.run('timeline.open', { room }), room)).items.filter((item) => item.file?.kind === 'voice' || item.file?.waveform).length
      ann.engine.fullDisk(true); await wait(500)
      await ann.button('Record a voice message').click(); await wait(1500)
      await send.click(); await wait(4000)
      const kept = await send.count()
      // It's still there after a look into another chat.
      const row = (name) => ann.page.locator('.chat-row', { hasText: name }).first()
      await row('Three').click(); await wait(500); await row('Voice').click(); await wait(800)
      const stayed = await send.count()
      ann.engine.fullDisk(false); await wait(500)
      if (stayed) await send.click()
      const came = await until(async () => await voices() === 1, 20_000)
      await wait(500)
      await ann.button('Record a voice message').click({ timeout: 5000 }); await wait(1500)
      // Both before the app could draw anything.
      await ann.page.evaluate(() => { const button = document.querySelector('button[aria-label="Send voice message"]'); button.click(); button.click() })
      await wait(8000)
      const twice = await voices() - (came ? 1 : 0)
      await ann.page.getByTestId('files').setInputFiles(file(c, 'photo', 'rope'))
      const caption = ann.page.getByLabel('Caption')
      await caption.waitFor({ timeout: 10_000 }); await caption.fill('ロープ')
      await caption.evaluate((field) => field.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', keyCode: 229, bubbles: true, cancelable: true })))
      await wait(5000)
      const open = await caption.count()
      await ann.page.keyboard.press('Escape'); await ann.home()
      return { there: !kept || !stayed || !came || twice !== 1 || !open, seen: { kept, stayed, came: Boolean(came), twice, open } }
    },
  },
  B116: {
    words: 'The disk is full: three messages written quickly come back into the text box in the wrong order, and one that was an answer isn’t an answer any more',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Back again')
      await c.move(ben, 'say', { room, text: 'who brings the rope?' })
      await ann.enter(room)
      const asked = ann.page.locator('.bubble', { hasText: 'who brings the rope?' })
      await asked.waitFor({ timeout: 20_000 }); await wait(1500)
      const pick = async () => { await asked.click({ button: 'right' }); await ann.page.getByRole('menuitem', { name: 'Reply' }).click(); await ann.page.locator('.editing').waitFor({ timeout: 5000 }) }
      const box = () => ann.field.inputValue()
      ann.engine.fullDisk(true); await wait(500)
      // The engine is busy, so all three are on their way before the first one comes back.
      await ann.page.evaluate(() => {
        const { send } = WebSocket.prototype
        WebSocket.prototype.send = function (data) { if (/"timeline.send"/.test(data)) setTimeout(() => send.call(this, data), 1500); else send.call(this, data) }
      })
      for (const text of ['one', 'two', 'three']) { await ann.field.fill(text); await ann.field.press('Enter') }
      const all = await until(async () => (await box()).split('\n').length === 3, 15_000)
      await wait(500)
      const order = await box()
      await ann.field.fill(''); await wait(800)
      await pick()
      await ann.field.fill('me'); await ann.field.press('Enter')
      const back = await until(async () => (await box()) === 'me', 15_000)
      await wait(500)
      const answer = await ann.page.locator('.editing').count()
      ann.engine.fullDisk(false)
      await ann.field.fill(''); await wait(800); await ann.reload()
      return { there: !all || !back ? null : order !== 'one\ntwo\nthree' || !answer, seen: { order, back: Boolean(back), answer } }
    },
  },
  B115: {
    words: 'On a busy computer, someone types a name into the search and presses the arrow and Enter at once: no chat opens, or the wrong one, and typing goes nowhere',
    async run({ ann, ben }, c) {
      for (const name of ['Garden', 'Sailing', 'Choir practice', 'Neighbours', 'Zebra crossing']) await c.together(ann.owner, [ben.owner], name)
      // Something newer than what is looked for stands above it.
      await ann.home(); await wait(800)
      const cdp = await ann.page.context().newCDPSession(ann.page)
      const wrong = []
      for (const [name, keys] of [['Garden', ['ArrowDown', 'Enter']], ['Sailing', ['Enter']], ['Choir', ['ArrowDown', 'Enter']], ['Neigh', ['Enter']]]) {
        await cdp.send('Emulation.setCPUThrottlingRate', { rate: 12 })
        await ann.page.keyboard.press('Control+k')
        await ann.page.keyboard.type(name)
        for (const key of keys) await ann.page.keyboard.press(key)
        const right = await until(async () => { const now = await ann.look(); return now.title?.startsWith(name) && await ann.page.evaluate(() => document.activeElement?.tagName === 'TEXTAREA') }, 8000)
        await cdp.send('Emulation.setCPUThrottlingRate', { rate: 1 })
        if (!right) wrong.push([name, (await ann.look()).title])
        await ann.home(); await wait(300)
      }
      return { there: wrong.length > 0, seen: wrong }
    },
  },
  B114: {
    words: 'Cells copied from a table bring a picture of themselves along: pasting them offers to send the picture, and the words can’t be pasted',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Paste')
      await ann.enter(room)
      const paste = (text, name) => ann.page.evaluate(([text, name]) => {
        const data = new DataTransfer()
        if (text) data.setData('text/plain', text)
        data.items.add(new File([new Uint8Array(100)], name, { type: 'image/png' }))
        const event = new ClipboardEvent('paste', { clipboardData: data, bubbles: true, cancelable: true })
        document.querySelector('.composer textarea').dispatchEvent(event)
        return event.defaultPrevented
      }, [text, name])
      const cells = await paste('Rope\t2\nLamp\t1\n', 'image.png'); await wait(300)
      if (cells) await ann.page.keyboard.press('Escape')
      const picture = await paste('', 'image.png'); await wait(500); await ann.page.keyboard.press('Escape')
      const file = await paste('Lamp.png', 'Lamp.png'); await wait(500); await ann.page.keyboard.press('Escape')
      await ann.tidy()
      return { there: cells || !picture || !file, seen: { cells, picture, file } }
    },
  },
  B113: {
    words: 'On a Mac, the Enter that ends a word in Japanese or Chinese sends the message half written',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'にほんご')
      await ann.enter(room)
      await ann.field.fill('にほんご')
      // Safari tells of this Enter after the word is over, only its number says so.
      await ann.page.evaluate(() => document.querySelector('.composer textarea').dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', keyCode: 229, bubbles: true, cancelable: true })))
      await wait(1200)
      const draft = (await ann.look()).draft
      await ann.field.press('Enter')
      const sent = await until(async () => (await ann.messages()).some((one) => one.text === 'にほんご'), 8000)
      return { there: draft !== 'にほんご' || !sent, seen: { draft, sent: Boolean(sent) } }
    },
  },
  B112: {
    words: 'The menu of a message that is still being sent, at the bottom of the window: once it’s sent, “Edit” and “Delete for everyone” stand below the window',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Menu at the bottom')
      for (let n = 1; n < 12; n++) await c.move(ann, 'say', { room, text: `line ${n}` })
      await ann.enter(room)
      ann.engine.line.set('cut')
      await ann.field.fill('still on its way'); await ann.field.press('Enter')
      const bubble = ann.page.locator('.bubble', { hasText: 'still on its way' })
      await bubble.waitFor({ timeout: 10_000 }); await wait(800)
      await bubble.click({ button: 'right' })
      const menu = ann.page.getByRole('menuitem', { name: 'Don’t send' })
      await menu.waitFor({ timeout: 5000 })
      ann.engine.line.set('good')
      const last = ann.page.getByRole('menuitem', { name: 'Delete for everyone' })
      if (!(await last.waitFor({ timeout: 40_000 }).then(() => true, () => false))) return { there: null, seen: 'the message didn’t go out' }
      await wait(500)
      const { y, height } = await last.boundingBox(), inside = await ann.page.evaluate(() => innerHeight)
      await ann.page.keyboard.press('Escape')
      return { there: y + height > inside, seen: { y, height, inside } }
    },
  },
  B111: {
    words: 'Someone locks the app and types the passcode right away on a busy device: the app stays locked and says nothing',
    async run({ ann }) {
      const passcode = (args) => ann.page.evaluate((args) => window.ear.run('app.set_passcode', args), args)
      await passcode({ passcode: '271828' })
      await settings(ann, 'App lock')
      await ann.page.evaluate(() => {
        const send = WebSocket.prototype.send
        WebSocket.prototype.send = function (data) { if (/"app\.lock"/.test(data)) { setTimeout(() => send.call(this, data), 1200); WebSocket.prototype.send = send } else send.call(this, data) }
      })
      await ann.button('Lock now').click()
      await until(async () => (await ann.look()).heading === 'Locked.', 5000)
      await ann.page.getByLabel('Passcode').fill('271828')
      await ann.button('Unlock').click()
      await wait(2500)
      const open = await until(async () => (await ann.look()).heading !== 'Locked.', 10_000)
      const { heading, problems } = await ann.look()
      if (!open) { await ann.page.getByLabel('Passcode').fill('271828'); await ann.button('Unlock').click(); await until(async () => (await ann.look()).heading !== 'Locked.', 20_000) }
      await passcode({ passcode: null, current: '271828' })
      await ann.home()
      return { there: !open, seen: { heading, problems } }
    },
  },
  B109: {
    words: 'An invitation that isn’t good any more stays in the list with “Accept”, however often one presses it',
    async run({ ann, ben }) {
      const run = (g, command, args = {}) => g.page.evaluate(([command, args]) => window.ear.run(command, args).then((answer) => answer ?? 'done', (error) => ({ error: error.message })), [command, args])
      const listed = async (id) => (await ben.rooms())?.some((one) => one.id === id)
      const { room } = await run(ann, 'rooms.start_group', { name: 'Nobody here', people: [ben.owner.user] })
      const { room: good } = await run(ann, 'rooms.start_group', { name: 'Somebody here', people: [ben.owner.user] })
      if (!(await until(async () => (await listed(room)) && (await listed(good)), 20_000))) return { there: null, seen: 'the invitations didn’t come' }
      await run(ann, 'rooms.leave', { room }); await wait(1500)
      await ben.home()
      await ben.page.getByTestId('invite').filter({ hasText: 'Nobody here' }).getByRole('button', { name: 'Accept' }).click()
      const said = await until(async () => (await ben.page.getByText('isn’t good any more').count()) > 0, 8000)
      const gone = await until(async () => !(await listed(room)), 10_000)
      const invites = await ben.page.getByTestId('invite').allInnerTexts()
      await run(ben, 'rooms.leave', { room }); await run(ben, 'rooms.leave', { room: good }); await run(ann, 'rooms.leave', { room: good })
      return { there: !(said && gone && invites.length >= 1 && !invites.some((one) => one.includes('Nobody here'))), seen: { said: Boolean(said), gone: Boolean(gone), invites } }
    },
  },
  B108: {
    words: 'The app is locked right after “Send”: the message goes out, and stands in the box again as if it hadn’t',
    async run({ ann: g, ben }, c) {
      const room = await c.together(g.owner, [ben.owner], 'Behind the lock')
      const run = (command, args = {}) => g.page.evaluate(([command, args]) => window.ear.run(command, args).then((answer) => answer ?? 'done', (error) => ({ error: error.message })), [command, args])
      const passcode = 'long enough 8'
      // The way the page does it when nobody touched it for long: with the words that aren't saved yet.
      const lock = () => g.page.evaluate(() => {
        const now = Date.now
        Date.now = () => now() + 5 * 3600_000
        try { document.dispatchEvent(new Event('visibilitychange')) } finally { Date.now = now }
      })
      await run('app.set_passcode', { passcode }); const seen = []
      for (const [at, pause] of [0, 5, 15, 30, 45, 60, 80, 120].entries()) {
        await g.enter(room); const text = `behind ${at}.`
        await g.field.fill(text)
        await g.page.evaluate(() => document.querySelector('.composer textarea').focus())
        const pressed = g.page.keyboard.press('Enter').catch(() => {})
        // At once still means after the press: this way to the engine can be faster than the keyboard's.
        if (!pause) await pressed
        await wait(pause); await lock(); await pressed
        if (!(await until(async () => (await g.look()).heading === 'Locked.', 10_000))) return { there: null, seen: 'the app didn’t lock' }
        await wait(300)
        await run('app.unlock', { passcode })
        await until(async () => (await g.look()).state === 'ready', 20_000); await g.enter(room)
        await until(async () => (await g.look()).draft !== null, 10_000)
        const went = Boolean(await until(async () => (await texts(ben)).includes(text) || (await run('timeline.open', { room })).items.some((one) => one.text === text), 2500))
        const { draft } = await run('timeline.open', { room }); seen.push([pause, went, draft?.includes(text) ?? false])
        await g.enter(room); await g.field.fill(''); await wait(900)
      }
      await run('app.set_passcode', { passcode: null, current: passcode })
      // Once, wherever it is.
      return { there: seen.some(([, went, kept]) => went === kept), seen }
    },
  },
  B82: {
    words: 'A device was off while many messages came: the list of chats says that one message is new',
    async run({ ann: g, ben }, c) {
      const room = await c.together(g.owner, [ben.owner], 'While you slept')
      const ask = (command, args) => g.page.evaluate(([command, args]) => window.ear.run(command, args), [command, { room, ...args }])
      const unread = async () => (await ben.page.evaluate(() => window.ear.run('rooms.list'))).rooms.find((one) => one.id === room)?.unread
      const say = async (word, count) => {
        for (let n = 1; n <= count; n++) await ask('timeline.send', { text: `${word} ${n}`, mentions: [] })
        const mine = await until(async () => { const { items } = await ask('timeline.open'); const mine = items.filter((one) => one.text?.startsWith(word)); return mine.length === count && mine.every((one) => one.event) && mine }, 60_000)
        await ask('timeline.edit', { event: mine[1].event, text: `${word} 2 changed`, mentions: [] })
        await ask('timeline.react', { event: mine[2].event, key: '👍' })
        await ask('timeline.delete', { event: mine[0].event })
      }
      await ben.enter(room); await say('before', 3); await until(async () => (await texts(ben)).includes('before 2 changed'), 20_000)
      await ben.home(); await wait(3000)
      const read = await unread()
      await say('awake', 4)
      const awake = await until(async () => (await unread()) === 3, 15_000) ? 3 : await unread()
      await ben.enter(room); await until(async () => (await unread()) === 0, 15_000); await ben.home()
      await ben.engine.kill(); try { await say('asleep', 60); await wait(3000) } finally { await ben.engine.up(); await ben.reload() }
      // What was deleted may count, as nobody knows yet what it was.
      const right = await until(async () => { const now = await unread(); return now >= 59 && now <= 63 }, 20_000)
      const asleep = await unread()
      // It opens at the first of them.
      await ben.enter(room); await wait(1000); await ben.toEnd(); const after = await until(async () => (await unread()) === 0, 20_000)
      return { there: read !== 0 || awake !== 3 || !right || !after, seen: { read, awake, asleep, after } }
    },
  },
  B130: {
    words: 'Whoever brings the whole recovery key along from their copy is told that it’s wrong; and a copy that the system refuses says nothing',
    async run({ cleo: g }) {
      await settings(g, 'Account')
      await g.page.getByRole('button', { name: /recovery key/i }).first().click()
      await g.page.getByLabel('Your password').fill(PASSWORD)
      await g.button('Go on').click()
      await g.button('Create recovery key').click()
      const shown = g.page.getByTestId('recovery-key')
      await shown.waitFor({ timeout: 30_000 })
      const key = (await shown.locator('span').allTextContents()).join(' ')
      await g.page.evaluate(() => { navigator.clipboard.writeText = () => Promise.reject(new DOMException('Write permission denied.', 'NotAllowedError')) })
      await g.button('Copy').click(); await wait(600)
      const refused = (await g.look()).toasts
      await g.page.getByRole('button', { name: 'I kept it' }).click()
      await wait(500)
      await g.page.getByLabel('Last group').fill(`  ${key}\n`)
      await g.button('Done').click()
      const wrong = await until(() => g.page.getByText('That’s not the last group').count(), 1500)
      if (wrong) { await g.page.getByLabel('Last group').fill(key.split(' ').at(-1)); await g.button('Done').click() }
      const over = await until(async () => !(await g.page.getByLabel('Last group').count()), 15_000)
      g.owner.key = key
      await g.reload()
      return { there: Boolean(wrong) || !refused.length || !over, seen: { wrong: Boolean(wrong), refused, over } }
    },
  },
  B131: {
    words: 'When a call breaks and comes back, the chosen microphone is the system’s one again and the shared screen is gone; and the next call doesn’t know the microphone either',
    async run({ ann, cleo, second }, c) {
      await ann.app.evaluate(({ session, desktopCapturer }) => session.defaultSession.setDisplayMediaRequestHandler((_, done) => desktopCapturer.getSources({ types: ['screen'] }).then(([screen]) => done({ video: screen }))))
      const begin = async () => {
        await ann.enter(second); await ann.button('Voice call').first().click()
        await cleo.button('Answer').first().click({ timeout: 30_000 })
        await ann.page.locator('section.call[data-status=on]').waitFor({ timeout: 40_000 })
      }
      const list = ann.page.locator('.dialog select').first()
      const microphone = async (choose) => {
        await ann.button('Microphone, camera and speaker').click(); await list.waitFor({ timeout: 8000 }); await wait(500)
        if (choose) { await list.selectOption({ index: (await list.locator('option').count()) - 1 }); await wait(1000) }
        const now = await list.evaluate((one) => one.selectedOptions[0]?.textContent)
        await ann.button('Done').click(); await wait(500)
        return now
      }
      await begin()
      const chosen = await microphone(true)
      await ann.button('Share your screen').click()
      const wide = () => cleo.page.evaluate(() => [...document.querySelectorAll('.call video')].some((video) => video.videoWidth > 0 && !video.paused))
      const shared = await until(wide, 20_000)
      // A media server that begins anew knows nobody any more, so the app makes a new connection.
      const again = c.world.restartMedia()
      const broke = await ann.page.locator('section.call[data-status=reconnecting]').waitFor({ timeout: 90_000 }).then(() => true, () => false)
      await again
      await ann.page.locator('section.call[data-status=on]').waitFor({ timeout: 90_000 })
      // Both ends have to come back, and the button can still say what was before.
      await wait(8000)
      const back = await until(async () => await ann.button('Stop sharing').count(), 15_000)
      const seen = back && await until(wide, 20_000)
      const after = await microphone()
      // Ends for good with a press.
      if (back) { await ann.button('Stop sharing').click(); await until(async () => await ann.button('Share your screen').count(), 8000) }
      const ended = await until(async () => !(await wide()), 10_000)
      await ann.button('Leave the call').first().click(); await until(async () => !(await cleo.look()).call, 15_000); await wait(3000)
      await begin()
      const next = await microphone()
      const quiet = await ann.button('Share your screen').count()
      await ann.button('Leave the call').first().click(); await until(async () => !(await cleo.look()).call, 15_000)
      return { there: !shared || !broke ? null : !back || !seen || after !== chosen || next !== chosen || !ended || !quiet, seen: { chosen, shared, broke, back: Boolean(back), seen, after, ended, next } }
    },
  },
  B132: {
    words: 'When two people call at once, the first one’s call is gone without a word; and whoever goes into a ringing call from the chat reads “Missed call” afterwards',
    async run({ ann, ben, cleo, pair, second }) {
      const calls = async (who, room) => { await who.enter(room); await who.button('Voice call').first().click() }
      const shown = () => ann.page.evaluate(() => [...document.querySelectorAll('[data-testid=incoming]')].filter((one) => one.checkVisibility()).map((one) => one.querySelector('b').textContent))
      const missed = () => ann.page.getByText(/^Missed call/).allTextContents()
      await ann.home()
      await calls(ben, pair)
      const first = await until(async () => (await shown())[0], 20_000)
      await calls(cleo, second)
      const both = await until(async () => { const [one] = await shown(); return one !== first && one }, 20_000)
      await cleo.button('Leave the call').first().click()
      const again = await until(async () => (await shown())[0] === first, 15_000)
      const one = await missed()
      await ben.button('Leave the call').first().click()
      const two = await until(async () => { const all = await missed(); return all.length > 0 && all.at(-1).includes(first) && all }, 15_000)
      await until(async () => !(await shown()).length && !(await missed()).length, 20_000)
      // Now from the chat, and not with “Answer”.
      await ann.enter(pair)
      await calls(ben, pair)
      const rang = await until(async () => (await shown())[0], 20_000)
      await ann.button('Voice call').or(ann.button('Join')).first().click()
      await ann.page.locator('section.call[data-status=on]').waitFor({ timeout: 40_000 })
      await wait(1500); await ann.button('Leave the call').first().click()
      const wrong = await until(async () => { const all = await missed(); return all.length > 0 && all }, 5000)
      await until(async () => !(await ben.look()).call, 15_000)
      return { there: !first || !both || !rang ? null : !again || !two || Boolean(wrong), seen: { first, both, again: Boolean(again), one, two, rang, wrong } }
    },
  },
  B133: {
    words: 'A call that another device answers or declines, or this one, leaves the notification “Voice call” behind',
    async run({ ann, ben, pair }) {
      await settings(ann, 'Notifications')
      await ann.page.evaluate(() => {
        window.notes = []
        window.Notification = class {
          static permission = 'granted'
          static requestPermission = async () => 'granted'
          constructor(title, { body }) { Object.assign(this, { body, closed: false }); window.notes.push(this) }
          close() { this.closed = true }
        }
      })
      await wait(500)
      const one = ann.page.getByRole('switch').first()
      const was = await one.getAttribute('aria-checked')
      if (was !== 'true') { await one.click(); await wait(800) }
      await ann.home()
      await ann.page.evaluate(() => { document.hasFocus = () => false })
      await ben.enter(pair); await ben.button('Voice call').first().click()
      const rang = await until(() => ann.page.evaluate(() => window.notes.some((one) => one.body === 'Voice call')), 20_000)
      await ann.button('Decline').click()
      const gone = await until(() => ann.page.evaluate(() => window.notes.filter((one) => one.body === 'Voice call').every((one) => one.closed)), 5000)
      await until(async () => !(await ben.look()).call, 20_000)
      // Whoever wasn’t there still reads that someone called.
      await wait(1000); await ben.button('Voice call').first().click()
      await ann.page.getByTestId('incoming').waitFor({ timeout: 20_000 }); await wait(1500)
      await ben.button('Leave the call').first().click()
      const missed = await until(() => ann.page.evaluate(() => window.notes.some((one) => one.body === 'Missed call' && !one.closed)), 15_000)
      return { there: !rang ? null : !gone || !missed, seen: { was, rang, gone: Boolean(gone), missed: Boolean(missed) } }
    },
  },
  B134: {
    words: 'While messages keep arriving, looking for a person asks the server again with each of them, or never',
    async run({ ann, ben, pair }) {
      await ann.enter(pair); await ben.enter(pair); await ann.home()
      await ann.page.evaluate(() => {
        window.asked = 0
        const send = WebSocket.prototype.send
        WebSocket.prototype.send = function (what) { if (String(what).includes('"people.search"')) window.asked++; return send.call(this, what) }
      })
      let on = true
      const box = ben.page.getByRole('textbox', { name: /^Message/ })
      const busy = (async () => { for (let n = 0; on; n++) { await box.fill(`line ${n}`); await box.press('Enter'); await wait(100) } })()
      await wait(1500)
      await ann.button('New chat').first().click()
      await ann.page.getByRole('searchbox', { name: 'Find people' }).fill('cleo')
      const found = await until(() => ann.page.locator('.dialog .person', { hasText: '@cleo:' }).count(), 6000)
      await wait(3000)
      const asked = await ann.page.evaluate(() => window.asked)
      on = false; await busy
      await ann.page.keyboard.press('Escape')
      return { there: !found || asked !== 1, seen: { found: Boolean(found), asked } }
    },
  },
  B135: {
    words: 'The search says “Nothing found” before it has looked, and Enter does nothing then',
    async run({ ann, ben, pair, second }, c) {
      await ann.enter(pair)
      const word = `wisteria${Date.now() % 1000}`
      await c.move(ann, 'say', { room: pair, text: `The ${word} is out` }).catch(() => {})
      const box = ann.page.getByRole('textbox', { name: /^Message/ })
      if (!(await until(async () => (await ann.messages()).some((one) => one.text?.includes(word)), 3000))) { await box.fill(`The ${word} is out`); await box.press('Enter') }
      await ann.home(); await ann.enter(second); await wait(1500)
      // What the engine needs on a slow phone.
      await ann.page.evaluate(() => {
        const send = WebSocket.prototype.send
        WebSocket.prototype.send = function (what) { return String(what).includes('"timeline.search"') ? setTimeout(() => send.call(this, what), 1500) : send.call(this, what) }
        window.said = []
        const look = () => { const said = document.querySelector('.chat-list .empty')?.textContent; if (said) window.said.push(said) }
        new MutationObserver(look).observe(document.querySelector('.chat-list'), { childList: true, subtree: true, characterData: true })
      })
      const search = ann.page.getByRole('searchbox', { name: /Search chats/ })
      await search.fill(word); await wait(700); await search.press('Enter')
      const opened = await until(async () => (await ann.look()).title === 'Ben', 6000)
      const early = await ann.page.evaluate(() => window.said)
      await search.fill('zzqqxx')
      const said = await until(() => ann.page.locator('.chat-list').getByText('Nothing found').count(), 6000)
      await search.fill('')
      return { there: early.length > 0 || !opened || !said, seen: { early: early.slice(0, 2), opened: Boolean(opened), said: Boolean(said) } }
    },
  },
  B136: {
    words: 'What someone reads without a connection counts as unread again once there is one, on all their devices',
    async run({ ann, ben, cleo, pair, second }, c) {
      await ann.enter(second); await wait(1000)
      await c.move(ben, 'say', { room: pair, text: 'Before the tunnel' })
      const unread = () => ann.page.evaluate((room) => (window.ear?.rooms ?? []).find((one) => one.id === room)?.unread, pair)
      const came = await until(async () => (await unread()) === 1, 20_000)
      ann.engine.line.set('cut'); await wait(2500)
      await ann.enter(pair)
      const read = await until(async () => (await ann.messages()).some((one) => one.text?.includes('Before the tunnel')), 15_000)
      await wait(4000); await ann.enter(second); await wait(500)
      await c.move(ben, 'say', { room: pair, text: 'And this one is new' })
      ann.engine.line.set('good')
      await until(async () => (await ann.page.locator('.offline').count()) === 0, 60_000)
      // Only the one that nobody has read yet.
      const right = await until(async () => (await unread()) === 1, 30_000); await wait(4000)
      const after = await unread()
      await ann.enter(pair); await until(async () => (await unread()) === 0, 15_000)
      return { there: !came || !read ? null : !right || after !== 1, seen: { came, read: Boolean(read), right: Boolean(right), after } }
    },
  },
  B137: {
    words: 'Whoever goes to another chat, or answers a call, while they speak into a voice message loses all of it',
    async run({ ann, ben, pair, second }) {
      const waits = () => ann.page.getByText('Not sent', { exact: true }).count()
      const bubbles = () => ann.page.locator('.bubble').count()
      // As a person goes, without tidying up first.
      const go = (room) => ann.page.locator(`[data-room="${room}"]`).click()
      await ann.enter(second); const before = await until(bubbles, 5000) || 0
      await ann.button('Record a voice message').click()
      await ann.page.getByText('Recording', { exact: true }).waitFor(); await wait(2500)
      await go(pair)
      await wait(1500)
      const elsewhere = await waits()
      await go(second)
      const kept = await until(waits, 5000)
      if (kept) { await wait(500); await ann.button('Send voice message').click() }
      const went = kept && await until(async () => (await bubbles()) === before + 1 && !(await waits()), 20_000)
      // Sent, and gone to another chat at once: it goes once, and nothing waits.
      await wait(600); const now = await bubbles()
      await ann.button('Record a voice message').click()
      await ann.page.getByText('Recording', { exact: true }).waitFor(); await wait(1500)
      await ann.button('Send voice message').click(); await go(pair); await wait(4000)
      await go(second); await wait(2500)
      const twice = (await bubbles()) - now, left = await waits()
      return { there: !kept || !went || elsewhere > 0 || twice !== 1 || left > 0, seen: { before, elsewhere, kept, went: Boolean(went), twice, left } }
    },
  },
  B138: {
    words: 'Someone who is mentioned in a draft, or written out without the list, isn’t told; and after an edit the mention is gone',
    async run({ ann, ben, second }, c) {
      // One of its own: another test takes Ben out of the group that all have in common.
      const group = await c.together(ann.owner, [ben.owner], 'Named here')
      const box = ann.page.getByRole('textbox', { name: /^Message/ })
      const go = (room) => ann.page.locator(`[data-room="${room}"]`).click()
      const mark = `m${Date.now() % 10000}`
      const named = (text) => until(() => ben.page.evaluate((text) => {
        const one = [...document.querySelectorAll('.bubble')].findLast((one) => one.textContent.includes(text))
        return one && { marked: [...one.querySelectorAll('.mention')].map((one) => one.textContent) }
      }, text), 15_000)
      await ben.enter(group); await ann.enter(group)
      // Picked, and left as a draft.
      await box.pressSequentially('@Be'); await ann.page.locator('.suggestions button').first().click()
      await box.pressSequentially(`one ${mark}`); await go(second); await wait(800); await go(group); await wait(800)
      const draft = await box.inputValue()
      await box.press('Enter')
      const one = await named(`one ${mark}`)
      await box.fill(`@ben two ${mark}`); await box.press('Enter')
      const two = await named(`two ${mark}`)
      await wait(1500)
      await ann.page.locator('.bubble', { hasText: `two ${mark}` }).click({ button: 'right' })
      await ann.page.getByRole('menuitem', { name: 'Edit' }).click()
      await box.fill(`@Ben three ${mark}`); await box.press('Enter')
      const three = await named(`three ${mark}`)
      const right = [one, two, three].every((one) => one?.marked.length === 1)
      return { there: !draft.includes('@Ben') || !one || !two || !three ? null : !right, seen: { draft, one, two, three } }
    },
  },
  B139: {
    words: 'Whoever is in the settings, or looks at a picture, can’t answer a call or see what went wrong: that stands behind the window. A video goes on when someone calls',
    async run({ ann, ben, pair }, c) {
      const onTop = (page, selector) => page.evaluate((selector) => {
        const one = document.querySelector(selector); if (!one) return null
        const { x, y, width, height } = one.getBoundingClientRect()
        // What lets presses through isn’t found that way.
        const was = one.style.pointerEvents; one.style.pointerEvents = 'auto'; for (const more of [one.parentElement]) more.style.pointerEvents = 'auto'
        const top = document.elementFromPoint(x + width / 2, y + height / 2); one.style.pointerEvents = was; one.parentElement.style.pointerEvents = ''
        return one.contains(top)
      }, selector)
      await ann.home(); await settings(ann, 'Account')
      // What the app says meanwhile.
      await ben.enter(pair); await ben.button('Voice call').first().click()
      await ann.page.getByTestId('incoming').waitFor({ timeout: 20_000 }); await wait(1500)
      await ben.button('Leave the call').first().click()
      const told = await until(async () => (await ann.look()).toasts.length > 0, 25_000, 100)
      await wait(400); const shown = told ? await ann.page.locator('.toasts').evaluate((one) => one.matches(':popover-open')) : null
      await until(async () => !(await ben.look()).call, 15_000); await wait(1500)
      await ben.button('Voice call').first().click()
      await ann.page.getByTestId('incoming').waitFor({ timeout: 20_000 }); await wait(1500)
      const open = (await ann.look()).dialogs
      const reach = await onTop(ann.page, '[data-testid=incoming]')
      // Whoever is typing there doesn’t decline with a space.
      await ann.page.keyboard.press('Space'); await wait(400)
      const rings = await ann.page.getByTestId('incoming').count()
      const answered = await ann.button('Answer').click({ timeout: 5000 }).then(() => true, () => false)
      const inCall = answered && await until(async () => (await ann.look()).call, 20_000)
      const big = inCall && await until(() => onTop(ann.page, 'section.call'), 5000)
      await ann.home().catch(() => {}); await ann.button('Leave the call').first().click({ timeout: 4000 }).catch(() => {}); await ben.button('Leave the call').first().click({ timeout: 4000 }).catch(() => {})
      await until(async () => !(await ann.look()).call && !(await ben.look()).call, 15_000)
      return { there: !shown || !reach || !rings || !inCall || !big, seen: { told: Boolean(told), shown, open, reach, rings, answered, inCall: Boolean(inCall), big: Boolean(big) } }
    },
  },
  B140: {
    words: 'Whoever presses a notification while the settings are open, or in a call, sees nothing: the chat opens behind that',
    async run({ ann, ben, pair, second }, c) {
      await ann.enter(second)
      await ann.page.evaluate(() => {
        window.notes = []
        window.Notification = class {
          static permission = 'granted'
          static requestPermission = async () => 'granted'
          constructor(title, { body }) { Object.assign(this, { body }); window.notes.push(this) }
          close() {}
        }
      })
      const look = async () => { const { title, dialogs, call } = await ann.look(); return { title, dialogs, covered: await ann.page.locator('section.call').count(), call: Boolean(call) } }
      const pressed = async (text) => {
        const had = await ann.page.evaluate(() => { document.hasFocus = () => false; return window.notes.length })
        await c.move(ben, 'say', { room: pair, text })
        const came = await until(() => ann.page.evaluate((had) => window.notes.length > had, had), 15_000)
        await ann.page.evaluate(() => { document.hasFocus = () => true; window.notes.at(-1)?.onclick() }); await wait(1200)
        return { came, ...await look() }
      }
      await settings(ann, 'Account')
      const settled = await pressed('Are you there?')
      await ann.home(); await ann.enter(second); await ann.button('Voice call').first().click()
      await ann.page.locator('section.call').waitFor({ timeout: 15_000 }); await wait(2500)
      const inCall = await pressed('And now?')
      await ann.button('Leave the call').first().click(); await until(async () => !(await ann.look()).call, 10_000)
      const right = [settled, inCall].every((one) => one.title === 'Ben' && !one.dialogs.length && !one.covered) && inCall.call
      return { there: !settled.came || !inCall.came ? null : !right, seen: { settled, inCall } }
    },
  },
  B142: {
    words: 'A slip in a new password goes through unseen, for a new account and for one that’s there. Nobody can sign in with it later on, and there’s no way back',
    async run({ ann: g }, c) {
      const seen = {}
      const nils = c.people.nils?.gadgets[0] ?? (await c.blank('nils')).gadgets[0]
      if ((await nils.look()).heading !== 'home') {
        const { page } = nils
        await page.getByLabel('Server').fill(nils.engine.line.url)
        await page.getByLabel('Your name').fill('Nils')
        await page.getByLabel('Username').fill('nilsnew')
        await page.getByLabel('Password').fill('long enough 123')
        if (!(await page.getByLabel('Again').count())) return { there: true, seen: { asked: 'once, for a new account' } }
        await page.getByLabel('Again').fill('long enough 132')
        await nils.button('Create account').click()
        seen.made = await page.getByText('The two passwords aren’t the same.').waitFor({ timeout: 5000 }).then(() => 'said', () => 'nothing said')
        await page.getByLabel('Again').fill('long enough 123')
        await nils.button('Create account').click()
        await nils.button('Create recovery key').click({ timeout: 60_000 })
        await c.keep(nils)
      }
      await g.home(); await settings(g, 'Account')
      const box = g.page.locator('.settings'), now = g.owner.password ?? PASSWORD
      await box.getByLabel('Password now').fill(now)
      await box.getByLabel('New password').fill('a longer phrase 1')
      if (!(await box.getByLabel('Again').count())) return { there: true, seen: { ...seen, asked: 'once, for the new password' } }
      await box.getByLabel('Again').fill('a longer phrase 2')
      await g.button('Change password').click()
      seen.changed = await g.page.getByText('The two passwords aren’t the same.').waitFor({ timeout: 5000 }).then(() => 'said', () => 'nothing said')
      // The one from before still counts.
      await box.getByLabel('New password').fill(now)
      await box.getByLabel('Again').fill(now)
      await g.button('Change password').click()
      seen.old = await until(async () => (await g.page.getByText('Your password is changed').count()) ? 'still counts' : (await g.page.getByText('That isn’t your password.').count()) ? 'gone' : null, 30_000)
      return { there: seen.made === 'nothing said' || seen.changed !== 'said' || seen.old !== 'still counts', seen }
    },
  },
  B143: {
    words: 'Whoever writes an address with a capital letter, as a phone does by itself, or pastes it as a link, finds nobody or can’t start the chat; and someone’s name is missing beside a right address',
    async run({ ann }, c) {
      const nils = c.people.nils?.gadgets[0] ?? (await c.blank('nils')).gadgets[0]
      if ((await nils.look()).heading !== 'home') {
        const { page } = nils
        await page.getByLabel('Server').fill(nils.engine.line.url)
        await page.getByLabel('Your name').fill('Nils')
        await page.getByLabel('Username').fill('nilsnew')
        await page.getByLabel('Password').fill('long enough 123')
        if (await page.getByLabel('Again').count()) await page.getByLabel('Again').fill('long enough 123')
        await nils.button('Create account').click()
        await nils.button('Create recovery key').click({ timeout: 60_000 })
        await c.keep(nils)
      }
      const user = await nils.page.evaluate(() => window.ear.run('app.state').then((state) => state.user_id))
      const seen = {}
      for (const typed of [user, user.replace('@n', '@N'), user.slice(1), `https://matrix.to/#/${user}`]) {
        seen[typed] = await ann.page.evaluate((query) => window.ear.run('people.search', { query }).then(({ people }) => people.map((one) => `${one.user_id} ${one.name}`).join()), typed)
      }
      return { there: Object.values(seen).some((one) => one !== `${user} Nils`), seen }
    },
  },
  B144: {
    words: 'Someone reads the news at the end and scrolls up again: the button to the end still says “2”, as if there were more',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Up again')
      for (let n = 1; n < 25; n++) await c.move(ann, 'say', { room, text: `line ${n}\nand another\nand one more` })
      await ann.enter(room)
      await until(async () => (await ann.messages()).every((one) => !one.own || one.state === 'sent'), 60_000)
      const up = async () => { await ann.page.locator('.timeline').hover(); await ann.page.mouse.wheel(0, -900); await wait(800) }
      const badge = ann.page.locator('.to-end .badge')
      await up()
      const news = async () => { for (const text of ['news one', 'news two']) await c.move(ben, 'say', { room, text }); await until(async () => (await badge.innerText().catch(() => '')) === '2', 20_000) }
      await news()
      const first = await badge.innerText().catch(() => null)
      await ann.page.locator('.to-end').click(); await wait(800); await up()
      const pressed = await badge.innerText({ timeout: 1000 }).catch(() => 'none')
      await ann.page.mouse.wheel(0, 9000); await wait(800); await up()
      const scrolled = await badge.innerText({ timeout: 1000 }).catch(() => 'none')
      await ann.home()
      return { there: first === '2' ? pressed !== 'none' || scrolled !== 'none' : null, seen: { first, pressed, scrolled } }
    },
  },
  B145: {
    words: 'Someone changes their password while the phone goes to another network: the app says that the password is wrong, and it’s changed all the same',
    async run({ ben: g }) {
      const ask = (command, args) => g.page.evaluate(([command, args]) => window.ear.run(command, args).then(() => 'done', (error) => error.code ?? error.message), [command, args])
      let now = g.owner.password ?? PASSWORD
      const seen = []
      for (const after of [40, 100, 160, 220, 280, 340, 400]) {
        const next = `the words of ${after}`
        const said = ask('account.change_password', { old: now, new: next, sign_out_others: false })
        await wait(after); g.engine.line.set('moved')
        const word = await said
        const counts = await ask('account.prove', { password: next }) === 'done' ? 'new' : 'old'
        seen.push(`${after} ms: ${word}, the ${counts} one counts`)
        if (counts === 'new') g.owner.password = now = next
      }
      return { there: seen.some((one) => !/done, the new/.test(one)), seen }
    },
  },
  B146: {
    words: 'Someone writes, closes the computer at once, and app lock is on: what they wrote last is gone when they unlock it',
    async run({ ann, pair }) {
      await ann.page.evaluate(() => window.ear.run('app.set_passcode', { passcode: '271828' }))
      const seen = []
      for (const pause of [0, 100, 300]) {
        await ann.enter(pair); await ann.field.fill(''); await wait(1200)
        await ann.field.click(); await ann.page.keyboard.type(`Before I go ${pause}`)
        await wait(pause)
        // It wakes up an hour later, and looks at the clock before anything else.
        await ann.page.evaluate(() => { const now = Date.now; Date.now = () => now() + 3_600_000; document.dispatchEvent(new Event('visibilitychange')) })
        if (!await until(async () => (await ann.look()).heading === 'Locked.', 6000)) return { there: null, seen: 'It didn’t lock' }
        await ann.page.getByLabel('Passcode').fill('271828'); await ann.button('Unlock').click()
        await until(async () => (await ann.look()).heading === 'home', 20_000); await ann.enter(pair)
        await until(async () => (await ann.look()).draft !== null, 10_000)
        seen.push((await ann.look()).draft)
      }
      await ann.field.fill(''); await wait(900)
      await ann.page.evaluate(() => window.ear.run('app.set_passcode', { passcode: null, current: '271828' }))
      await ann.reload()
      return { there: seen.some((one, index) => one !== `Before I go ${[0, 100, 300][index]}`), seen }
    },
  },
  B147: {
    words: 'Someone drags a second photo into the window with the first one, and only the second goes out. And a photo that’s dropped while a message is being changed goes out as an answer to it, and the change is gone',
    async run({ ann, ben, pair }) {
      const drop = (name) => ann.page.evaluate((name) => {
        const data = new DataTransfer(); data.items.add(new File([new Uint8Array(200).fill(name.length)], name, { type: 'application/x-thing' }))
        const to = document.querySelector('dialog[open]') ?? document.querySelector('.conversation')
        to.dispatchEvent(new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: data }))
      }, name)
      const mark = Date.now() % 10000
      await ann.enter(pair)
      // A slow machine shows the chat a moment before it takes files.
      await wait(1500); await drop(`one ${mark}.bin`); await ann.page.getByRole('dialog').waitFor({ timeout: 5000 }); await wait(500); await drop(`two ${mark}.bin`); await wait(500)
      const shown = await ann.page.locator('.file-previews figure b').allTextContents()
      await ann.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click()
      await ann.page.getByRole('dialog').waitFor({ state: 'detached', timeout: 20_000 })
      await ann.field.fill(`to be changed ${mark}`); await ann.page.keyboard.press('Enter'); await settled(ann); await wait(500)
      await ann.page.locator('.bubble', { hasText: `to be changed ${mark}` }).click({ button: 'right' })
      await ann.page.getByRole('menuitem', { name: 'Edit' }).click()
      await ann.field.fill(`it was changed ${mark}`)
      await drop(`three ${mark}.bin`); await wait(500)
      await ann.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click()
      await ann.page.getByRole('dialog').waitFor({ state: 'detached', timeout: 20_000 }); await wait(500)
      const stays = await box(ann)
      if (stays === `it was changed ${mark}`) await ann.button('Save').click()
      const all = () => ben.page.evaluate((room) => window.ear.run('timeline.open', { room }).then(({ items }) => items.map((one) => ({ text: one.text, file: one.file?.name, reply: Boolean(one.reply) }))), pair)
      const came = await until(async () => { const list = await all(); return list.some((one) => one.file === `three ${mark}.bin`) && list }, 20_000)
      await wait(1500)
      const mine = (await all()).filter((one) => `${one.text} ${one.file}`.includes(String(mark)))
      await ann.field.fill(''); await ann.home()
      return { there: !came ? null : shown.length !== 2 || !mine.some((one) => one.file === `one ${mark}.bin`) || mine.some((one) => one.reply) || stays !== `it was changed ${mark}`, seen: { shown, stays, mine } }
    },
  },
  B148: {
    words: 'A long screenshot, of a whole chat or a receipt, arrives so small that nobody can read it, and there’s no way to look at a picture more closely',
    async run({ ann, ben, pair }) {
      await ann.enter(pair); await ben.enter(pair)
      await ann.page.evaluate(async () => {
        const one = document.createElement('canvas'); one.width = 1080; one.height = 9000
        const pen = one.getContext('2d'); pen.fillStyle = '#fff'; pen.fillRect(0, 0, 1080, 9000); pen.fillStyle = '#111'; pen.font = '34px sans-serif'
        for (let y = 60; y < 9000; y += 60) pen.fillText(`Line at ${y}: the train leaves at 7:15`, 40, y)
        const blob = await new Promise((done) => one.toBlob(done, 'image/png'))
        const data = new DataTransfer(); data.items.add(new File([blob], 'the whole chat.png', { type: 'image/png' }))
        document.querySelector('.conversation').dispatchEvent(new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: data }))
      })
      await ann.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click()
      const came = ben.page.getByRole('button', { name: /^Open photo the whole chat/ }).last()
      await came.waitFor({ timeout: 40_000 }); await wait(1000)
      await came.click()
      const picture = ben.page.locator('.viewer img'); await picture.waitFor({ timeout: 20_000 }); await wait(500)
      const look = () => picture.evaluate((one) => ({ width: Math.round(one.getBoundingClientRect().width), points: one.naturalWidth, window: innerWidth }))
      const before = await look()
      await picture.click(); await wait(500)
      const close = await until(look, 1000).catch(() => null)
      const back = close && await picture.click().then(() => wait(500)).then(look).catch(() => null)
      if (await ben.page.locator('.viewer').count()) await ben.page.locator('.viewer').getByRole('button', { name: 'Close' }).click()
      return { there: before.points < 1000 || !close || close.width < Math.min(close.points, close.window) * 0.9 || back?.width !== before.width, seen: { before, close, back } }
    },
  },
  B149: {
    words: 'During a call, on a phone, the small call lies over what stands in place of the text box, like “Start a new one” or a warning with its buttons',
    async run({ ben, pair }, c) {
      // Other tests have a chat of Ben and Cleo already.
      const sol = (await c.add(`sol${Date.now() % 10000}`, ['desktop'])).gadgets[0]
      const left = await c.together(ben.owner, [sol.owner])
      await ben.enter(left); await sol.page.evaluate((room) => window.ear.run('rooms.leave', { room }), left)
      const button = ben.button('Start a new one')
      await button.waitFor({ timeout: 20_000 })
      await ben.enter(pair); await ben.button('Voice call').first().click()
      await ben.page.locator('section.call').waitFor({ timeout: 20_000 }); await wait(1500)
      await ben.button('Make the call small').click(); await ben.page.getByTestId('small-call').waitFor({ timeout: 5000 })
      await ben.enter(left); await button.waitFor({ timeout: 10_000 }); await wait(800)
      const seen = await ben.page.evaluate(() => {
        const box = (one) => { const { top, bottom } = one.getBoundingClientRect(); return [Math.round(top), Math.round(bottom)] }
        const small = document.querySelector('[data-testid=small-call]'), text = document.querySelector('.blocked')
        const button = [...text.querySelectorAll('button')].at(-1), { x, y, width, height } = button.getBoundingClientRect()
        return { small: box(small), text: box(text), reached: button.contains(document.elementFromPoint(x + width / 2, y + height / 2)) }
      })
      await ben.page.getByTestId('small-call').getByRole('button', { name: 'Leave the call' }).click(); await ben.home()
      return { there: !seen.reached || seen.small[1] > seen.text[0], seen }
    },
  },
  B150: {
    words: 'What was written without a connection, while the friend was between two phones, stays “Not sent” for ever',
    async run({ ann }, c) {
      const pam = (c.people.pam ?? await c.add('pam', ['phone'])).gadgets[0]
      const room = (c.pams ??= await c.together(ann.owner, [pam.owner]))
      await ann.enter(room)
      const state = () => ann.page.locator('.bubble', { hasText: 'are you there' }).last().evaluate((bubble) => bubble.closest('.message, article, li')?.innerText ?? bubble.innerText)
      ann.engine.line.set('cut'); await wait(1500)
      await ann.move('say', { room, text: 'are you there' }); await wait(1000)
      await pam.home()
      await pam.button('Settings').last().click()
      await pam.page.locator('.settings .row', { hasText: 'Sign out' }).click(); await wait(400)
      await pam.button('Sign out').last().click()
      await pam.button('Create account').waitFor({ timeout: 30_000 }); await wait(2000)
      ann.engine.line.set('good')
      const refused = await until(async () => /Not sent/.test(await state()) && await state(), 60_000)
      await c.signIn(pam); await wait(500); await pam.home()
      const came = await until(() => pam.page.locator(`[data-room="${room}"]`, { hasText: 'are you there' }).count(), 40_000)
      const after = await state()
      return { there: !refused ? null : !came || /Not sent/.test(after), seen: { refused, came: Boolean(came), after } }
    },
  },
  B151: {
    words: 'Whoever signs out right after a time without a connection can never open what came meanwhile, not even with the recovery key',
    async run({ ann }, c) {
      const rae = (c.people.rae ?? await c.add('rae', ['phone'])).gadgets[0]
      const room = (c.raes ??= await c.together(ann.owner, [rae.owner]))
      await rae.home(); rae.engine.line.set('cut'); await wait(1500)
      // A new key for each, as after a while.
      await ann.enter(room); await ann.move('say', { room, text: 'the key is under the pot' }); await wait(3000)
      rae.engine.line.set('good')
      await rae.page.evaluate(() => window.ear.run('account.logout'))
      await rae.reload(); await c.signIn(rae); await wait(500); await rae.home(); await rae.enter(room)
      const read = await until(() => rae.page.locator('.bubble', { hasText: 'under the pot' }).count(), 25_000)
      const shows = (await rae.page.locator('.bubble').allInnerTexts()).slice(-3)
      return { there: !read, seen: { shows } }
    },
  },
  B152: {
    words: 'Signing out deletes messages that haven’t been sent yet, and doesn’t say so',
    async run({ ann, pair }) {
      const says = async () => {
        await ann.button('Settings').last().click()
        await ann.page.locator('.settings .row', { hasText: 'Sign out' }).click()
        const asks = ann.page.getByRole('dialog', { name: 'Sign out?' }).or(ann.page.getByRole('alertdialog', { name: 'Sign out?' })).last()
        await asks.waitFor(); await wait(500)
        const text = await asks.innerText()
        await asks.getByRole('button', { name: 'Cancel' }).click(); await ann.home()
        return text
      }
      await ann.home(); const before = await says()
      ann.engine.line.set('cut'); await wait(1000)
      await ann.move('say', { room: pair, text: 'only here so far' }); await wait(1000)
      const after = await says()
      ann.engine.line.set('good')
      const lost = /hasn’t been sent yet/
      return { there: lost.test(before) || !lost.test(after), seen: { before, after } }
    },
  },
  B153: {
    words: 'With large letters on a small phone the chat’s name isn’t shown, the buttons of a call lie over who is calling, and one reaction and one colour are outside the screen',
    async run({ ann, ben, pair }) {
      const { page } = ben, before = await page.evaluate(() => ({ width: innerWidth, height: innerHeight }))
      const outside = (what) => page.locator(what).evaluateAll((all) => all.filter((one) => { const { left, right } = one.getBoundingClientRect(); return left < -1 || right > innerWidth + 1 }).map((one) => one.textContent || one.ariaLabel))
      const size = async (value) => { await ben.button('Settings').last().click(); await wait(400); await page.locator('.settings .row', { hasText: 'Appearance' }).click(); await wait(400); await page.locator('.settings input[type=range]').fill(value); await wait(300) }
      const seen = {}
      try {
        await ann.enter(pair); await ann.move('say', { room: pair, text: 'to react to' })
        await ben.home(); await page.setViewportSize({ width: 320, height: 640 }); await size('1.4')
        seen.colours = await outside('.settings .choices button')
        await ben.home(); await ben.enter(pair); await wait(500)
        seen.name = await page.locator('.conversation-title b').evaluate((one) => Math.round(one.getBoundingClientRect().width))
        await page.locator('.bubble').last().click({ button: 'right' }); await page.locator('.quick button').first().waitFor(); await wait(300)
        seen.reactions = await outside('.quick button')
        await page.keyboard.press('Escape'); await ben.home()
        await ann.enter(pair); await ann.button('Voice call').first().click()
        await page.getByTestId('incoming').waitFor({ timeout: 20_000 }); await wait(900)
        seen.call = await page.getByTestId('incoming').evaluate((box) => {
          const name = box.querySelector('b').getBoundingClientRect(), range = document.createRange()
          range.selectNodeContents(box.querySelector('b').parentElement)
          const words = [...range.getClientRects()]
          const over = [...box.querySelectorAll('button')].some((one) => { const b = one.getBoundingClientRect(); return words.some((w) => w.width && w.left < b.right && w.right > b.left && w.top < b.bottom && w.bottom > b.top) })
          return { name: Math.round(name.width), over }
        })
      } finally {
        await ann.button('Leave the call').first().click().catch(() => {}); await wait(800)
        await page.setViewportSize(before); await ben.home().then(() => size('1')).catch(() => {}); await ben.home().catch(() => {})
      }
      return { there: Boolean(seen.colours.length || seen.reactions.length || seen.name < 40 || seen.call.name < 40 || seen.call.over), seen }
    },
  },
  B154: {
    words: 'On a small phone a page of the settings opens in its middle, where the list before it stood',
    async run({ ben }) {
      const { page } = ben, before = await page.evaluate(() => ({ width: innerWidth, height: innerHeight }))
      const at = () => page.locator('.dialog-content').last().evaluate((one) => [Math.round(one.scrollTop), one.scrollHeight - one.clientHeight])
      try {
        await ben.home(); await page.setViewportSize({ width: 360, height: 560 })
        await ben.button('Settings').last().click(); await wait(400)
        await page.locator('.dialog-content').last().evaluate((one) => one.scrollTo(0, one.scrollHeight)); await wait(200)
        const list = await at()
        await page.locator('.settings .row', { hasText: 'Account' }).click(); await wait(500)
        const next = await at()
        await ben.button('Back to settings').click(); await wait(300)
        const back = await at()
        return { there: list[0] < 40 || next[1] < 40 ? null : next[0] > 0 || back[0] !== list[0], seen: { list, next, back } }
      } finally { await page.setViewportSize(before); await ben.home().catch(() => {}) }
    },
  },
  B155: {
    words: 'On a slow line: whoever closes “New chat”, or accepts an invitation, and writes in another chat meanwhile, is taken away in the middle of a word when the answer comes',
    async run({ ann, second }, c) {
      const one = (await c.add(`una${Date.now() % 10000}`, ['desktop'])).gadgets[0], two = (await c.add(`ugo${Date.now() % 10000}`, ['desktop'])).gadgets[0]
      const seen = {}
      const known = () => ann.page.locator('[data-room]').count()
      try {
        await ann.enter(second); const before = await known()
        await ann.button('New chat').first().click(); await ann.page.getByLabel('Find people').fill(one.owner.user)
        const person = ann.page.locator('.dialog .person', { hasText: one.owner.user }); await person.waitFor({ timeout: 20_000 })
        ann.engine.line.set('slow'); await person.click(); await wait(100); await ann.page.keyboard.press('Escape'); await wait(200)
        await ann.field.fill(''); await ann.page.keyboard.type('for Cl')
        seen.made = Boolean(await until(async () => (await known()) > before, 40_000)); await until(async () => (await ann.look()).title !== 'Cleo', 12_000); await ann.page.keyboard.type('eo'); await wait(300)
        seen.after = [await box(ann), (await ann.look()).title]
        ann.engine.line.set('good'); await ann.field.fill('')
        await two.page.evaluate((user) => window.ear.run('rooms.start_chat', { user }), ann.owner.user)
        // Another test can have left one, and another one can come meanwhile.
        const invite = ann.page.getByTestId('invite').filter({ hasText: two.owner.user }); await invite.waitFor({ timeout: 20_000 })
        ann.engine.line.set('slow'); await invite.getByRole('button', { name: 'Accept' }).click()
        await ann.field.click(); await ann.page.keyboard.type('for Cl')
        seen.accepted = Boolean(await until(async () => !(await invite.count()), 40_000)); await until(async () => (await ann.look()).title !== 'Cleo', 12_000); await ann.page.keyboard.type('eo'); await wait(300)
        seen.then = [await box(ann), (await ann.look()).title]
      } finally { ann.engine.line.set('good'); await ann.field.fill('').catch(() => {}) }
      return { there: !seen.made || !seen.accepted ? null : `${seen.after} ${seen.then}` !== 'for Cleo,Cleo for Cleo,Cleo', seen }
    },
  },
  B156: {
    words: 'On a slow line: whoever deletes a chat and goes on to another one meanwhile finds that one closed when the answer comes',
    async run({ ann, pair }, c) {
      const vic = (await c.add(`vic${Date.now() % 10000}`, ['desktop'])).gadgets[0]
      const room = await c.together(ann.owner, [vic.owner])
      const row = ann.page.locator(`[data-room="${room}"]`)
      let gone, closed
      try {
        await ann.enter(room); await ann.button('Chat details').click(); await wait(400)
        await ann.page.locator('.details .row', { hasText: 'Delete chat' }).click(); await wait(400)
        ann.engine.line.set('slow')
        await ann.page.getByRole('dialog').getByRole('button', { name: 'Delete', exact: true }).click(); await wait(60)
        await ann.page.keyboard.press('Escape'); await ann.page.locator(`[data-room="${pair}"]`).click()
        closed = await until(async () => (await ann.look()).title !== 'Ben', 25_000)
        gone = !(await row.count())
      } finally { ann.engine.line.set('good') }
      return { there: closed ? true : gone ? false : null, seen: { gone, closed: Boolean(closed), title: (await ann.look()).title } }
    },
  },
  B157: {
    words: 'In an app that stays open over midnight, what was written yesterday still stands under “Today”, and the list shows only its time',
    async run({ ann, ben }, c) {
      // A chat of its own: in a long one the line with the day isn't drawn.
      const room = await c.together(ann.owner, [ben.owner], 'Before midnight')
      await ben.enter(room); await ben.move('say', { room, text: 'before midnight' })
      await ann.enter(room); await until(() => ann.page.locator('.bubble', { hasText: 'before midnight' }).count(), 15_000)
      const look = () => ann.page.evaluate((room) => ({ day: [...document.querySelectorAll('.day span')].at(-1)?.textContent, list: document.querySelector(`[data-room="${room}"] time`)?.textContent }), room)
      const before = await until(async () => { const now = await look(); return now.day && now }, 15_000) || await look()
      // Nothing else draws the page anew by now.
      await wait(8000)
      // Five minutes after the next midnight.
      await ann.page.evaluate(() => {
        const Real = Date, next = new Real(); next.setHours(24, 5, 0, 0)
        const ahead = next - Real.now()
        window.Date = class extends Real { constructor(...all) { if (all.length) super(...all); else super(Real.now() + ahead) } static now() { return Real.now() + ahead } }
      })
      const after = (await until(async () => { const now = await look(); return now.day === 'Yesterday' && now.list === 'Yesterday' && now }, 9000)) || await look()
      return { there: before.day !== 'Today' ? null : after.day !== 'Yesterday' || after.list !== 'Yesterday', seen: { before, after } }
    },
  },
  B158: {
    words: 'A double click on a word doesn’t mark the word, to copy it, but begins an answer',
    async run({ ann, ben, pair }) {
      await ben.enter(pair); await ben.move('say', { room: pair, text: 'the number is 4711 today' }); await ann.enter(pair)
      const bubble = ann.page.locator('.bubble', { hasText: '4711' }).last(); await bubble.waitFor({ timeout: 15_000 }); await wait(500)
      const place = await bubble.evaluate((one) => {
        const walk = document.createTreeWalker(one, NodeFilter.SHOW_TEXT); let node
        while ((node = walk.nextNode()) && !node.data.includes('4711'));
        const range = document.createRange(), at = node.data.indexOf('4711'); range.setStart(node, at); range.setEnd(node, at + 4)
        const { x, y, width, height } = range.getBoundingClientRect(); return { x: x + width / 2, y: y + height / 2 }
      })
      await ann.page.mouse.dblclick(place.x, place.y); await wait(400)
      const seen = await ann.page.evaluate(() => ({ marked: getSelection().toString().trim(), answers: Boolean(document.querySelector('.editing')) }))
      await ann.page.keyboard.press('Escape'); await ann.page.mouse.click(5, 400); await wait(400)
      // Beside the words it still answers.
      const at = await bubble.locator('.meta').boundingBox(); await ann.page.mouse.dblclick(at.x + at.width / 2, at.y + at.height / 2); await wait(400)
      seen.beside = await ann.page.evaluate(() => Boolean(document.querySelector('.editing')))
      await ann.page.keyboard.press('Escape')
      return { there: seen.answers || seen.marked !== '4711' || !seen.beside, seen }
    },
  },
  B159: {
    words: 'Whoever marks a part of a message and presses the right button on it can only copy all of it, and a link in a message can’t be copied at all',
    async run({ ann, ben, pair }) {
      await ben.enter(pair); await ben.move('say', { room: pair, text: 'the code is 8823 see https://example.org/way/in?to=8823 please' }); await ann.enter(pair)
      const bubble = ann.page.locator('.bubble', { hasText: 'the code is 8823' }).last(); await bubble.waitFor({ timeout: 15_000 }); await wait(500)
      const middle = (words) => bubble.evaluate((one, words) => {
        const walk = document.createTreeWalker(one, NodeFilter.SHOW_TEXT); let node
        while ((node = walk.nextNode()) && !node.data.includes(words));
        const range = document.createRange(), at = node.data.indexOf(words); range.setStart(node, at); range.setEnd(node, at + words.length)
        const { x, y, width, height } = range.getBoundingClientRect(); return { x: x + width / 2, y: y + height / 2 }
      }, words)
      const pick = async (entry) => {
        const one = ann.page.getByRole('menuitem', { name: entry, exact: true })
        if (!(await until(() => one.count(), 1500))) { await ann.page.keyboard.press('Escape'); return 'no such entry' }
        await one.click(); await wait(300); return ann.page.evaluate(() => window.ear.copied)
      }
      const code = await middle('8823'), link = await middle('example.org')
      await ann.page.mouse.dblclick(code.x, code.y); await wait(300); await ann.page.mouse.click(code.x, code.y, { button: 'right' })
      const seen = { part: await pick('Copy selection') }
      await wait(500); await ann.page.mouse.click(link.x, link.y, { button: 'right' }); seen.link = await pick('Copy link')
      await wait(500); await ann.page.mouse.click(code.x, code.y, { button: 'right' }); seen.all = await pick('Copy text')
      return { there: seen.part !== '8823' || seen.link !== 'https://example.org/way/in?to=8823' || !seen.all?.startsWith('the code is'), seen }
    },
  },
  B160: {
    words: 'Whoever names someone in the middle of a sentence goes on writing at its end',
    async run({ ann, group }) {
      await ann.enter(group); await ann.field.click()
      await ann.page.keyboard.type('Can you ask  about the tent?')
      for (let n = 0; n < 16; n++) await ann.page.keyboard.press('ArrowLeft')
      await ann.page.keyboard.type('@cl'); await ann.page.getByRole('option').or(ann.page.locator('.suggestions button')).first().waitFor({ timeout: 5000 })
      await ann.page.keyboard.press('Enter'); await wait(200); await ann.page.keyboard.type('today')
      const seen = await box(ann); await ann.field.fill('')
      return { there: seen !== 'Can you ask @Cleo today about the tent?', seen }
    },
  },
  B161: {
    words: 'Words that someone drags from a message into the text box don’t arrive there',
    async run({ ann, ben, pair }) {
      await ben.enter(pair); await ben.move('say', { room: pair, text: 'take gate Seventeen tomorrow' }); await ann.enter(pair)
      const bubble = ann.page.locator('.bubble', { hasText: 'gate Seventeen' }).last(); await bubble.waitFor({ timeout: 15_000 }); await wait(500)
      const word = await bubble.evaluate((one) => {
        const walk = document.createTreeWalker(one, NodeFilter.SHOW_TEXT); let node
        while ((node = walk.nextNode()) && !node.data.includes('Seventeen'));
        const range = document.createRange(), at = node.data.indexOf('Seventeen'); range.setStart(node, at); range.setEnd(node, at + 9)
        const { x, y, width, height } = range.getBoundingClientRect(); return { x: x + width / 2, y: y + height / 2 }
      })
      const to = await ann.field.boundingBox(), { mouse } = ann.page
      await mouse.dblclick(word.x, word.y); await wait(600)
      await mouse.move(word.x, word.y); await mouse.down(); await wait(100)
      await mouse.move(word.x + 20, word.y + 20, { steps: 4 }); await mouse.move(to.x + 60, to.y + to.height / 2, { steps: 8 }); await wait(200); await mouse.up(); await wait(500)
      const seen = { box: await box(ann) }
      // Files still go the other way, and a link beside the box doesn't take the window along.
      seen.beside = await ann.page.evaluate(() => {
        const data = new DataTransfer(); data.setData('text/uri-list', 'https://example.org')
        const event = new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: data }); document.querySelector('.timeline').dispatchEvent(event); return event.defaultPrevented
      })
      await ann.field.fill('')
      return { there: seen.box?.trim() !== 'Seventeen' || !seen.beside, seen }
    },
  },
  B163: {
    words: 'A chat that someone opens under “Unread” goes from the list at once, and the next one moves under their finger',
    async run({ ann, group, pair, second }) {
      const rows = () => ann.page.locator('[data-room]').evaluateAll((all) => all.map((one) => one.dataset.room))
      await ann.enter(group)
      for (const room of [pair, second]) await ann.page.evaluate((room) => window.ear.run('rooms.mark_unread', { room, on: true }), room)
      await ann.page.getByRole('tab', { name: 'Unread' }).click()
      const seen = {}
      try {
        seen.before = await until(async () => { const all = await rows(); return all.includes(pair) && all.includes(second) && all }, 10_000)
        await ann.page.locator(`[data-room="${pair}"]`).click()
        seen.read = Boolean(await until(() => ann.page.locator(`[data-room="${pair}"][data-unread="true"]`).count().then((many) => !many), 10_000)); await wait(1000)
        seen.opened = await rows()
        await ann.page.locator(`[data-room="${second}"]`).click(); await wait(500)
        seen.goes = Boolean(await until(async () => !(await rows()).includes(pair), 5000))
        // The one that is open now was read, but it wasn't unread when someone came here.
        await ann.page.getByRole('tab', { name: 'All' }).click(); await wait(500); await ann.page.getByRole('tab', { name: 'Unread' }).click(); await wait(500)
        seen.again = await rows()
      } finally { await ann.page.getByRole('tab', { name: 'All' }).click() }
      return { there: !seen.before || !seen.read ? null : `${seen.opened}` !== `${seen.before}` || !seen.goes || seen.again.includes(second), seen }
    },
  },
  B164: {
    words: 'On a slow line nothing shows that “Decline” was pressed, and “Accept” can still be pressed beside it',
    async run({ ann, group }, c) {
      const zoe = (await c.add(`zoe${Date.now() % 10000}`, ['desktop'])).gadgets[0]
      await ann.enter(group)
      await zoe.page.evaluate((user) => window.ear.run('rooms.start_chat', { user }), ann.owner.user)
      const invite = ann.page.getByTestId('invite').last(); await invite.waitFor({ timeout: 20_000 }); await wait(400)
      let seen
      try {
        ann.engine.line.set('slow'); await invite.getByRole('button', { name: 'Decline' }).click(); await wait(60)
        seen = await invite.evaluate((one) => [...one.querySelectorAll('button')].map((button) => [button.textContent.trim(), button.disabled, Boolean(button.querySelector('.spinner'))])).catch(() => null)
        await invite.waitFor({ state: 'detached', timeout: 30_000 })
      } finally { ann.engine.line.set('good') }
      return { there: seen ? `${seen}` !== 'Decline,true,true,Accept,true,false' : null, seen }
    },
  },
  B165: {
    words: 'On a slow line nothing shows that a new time for disappearing messages, or a new picture of a group, is on its way',
    async run({ ann, group }, c) {
      await ann.enter(group); await ann.button('Chat details').click(); await wait(400)
      const details = ann.page.locator('.details'), seen = {}
      try {
        await details.locator('.row', { hasText: 'Disappearing messages' }).click(); await wait(400)
        ann.engine.line.set('slow')
        const choices = ann.page.getByRole('dialog').getByRole('radio'); await choices.nth(2).click(); await wait(60)
        seen.time = await choices.evaluateAll((all) => all.map((one) => `${one.disabled} ${Boolean(one.querySelector('.spinner'))}`).join())
        await ann.page.getByRole('dialog').waitFor({ state: 'detached', timeout: 30_000 })
        await details.locator('input[type=file]').setInputFiles(file(c, 'photo', 'group165')); await wait(300)
        const camera = details.getByRole('button', { name: 'Change the picture' })
        seen.picture = await camera.evaluate((one) => Boolean(one.querySelector('.spinner')))
        seen.over = Boolean(await until(async () => !(await camera.locator('.spinner').count()), 30_000))
      } finally { ann.engine.line.set('good'); await ann.page.evaluate((room) => window.ear.run('rooms.change', { room, disappearing: 0 }), group); await ann.page.keyboard.press('Escape'); await ann.button('Close details').click().catch(() => {}) }
      return { there: !/^true false,true false,true true(,true false)+$/.test(seen.time) || !seen.picture || !seen.over, seen }
    },
  },
  B166: {
    words: 'The app writes to the disk all the time, also while nobody uses it and nothing comes',
    async run({ ann, group }) {
      await ann.enter(group)
      const written = () => Number(/syscw: (\d+)/.exec(readFileSync(`/proc/${ann.engine.pid()}/io`, 'utf8'))[1])
      // What was on its way comes to its end first.
      const quietest = { times: Infinity }
      await until(async () => { const before = written(); await wait(4000); quietest.times = Math.min(quietest.times, written() - before); return quietest.times < 40 }, 24_000)
      return { there: quietest.times >= 40, seen: quietest }
    },
  },
  B168: {
    words: 'On a slow line nothing shows that “Unblock” was pressed',
    async run({ ann }, c) {
      const name = `val${Date.now() % 10000}`, val = await c.add(name, ['desktop'])
      const user = val.gadgets[0].owner.user, ask = (command, args) => ann.page.evaluate(([command, args]) => window.ear.run(command, args), [command, args])
      await ask('people.block', { user, on: true })
      let seen
      try {
        await settings(ann, 'Blocked'); const row = ann.page.getByRole('dialog').locator('.person', { hasText: user }); await row.waitFor({ timeout: 15_000 }); await wait(400)
        ann.engine.line.set('slow'); await row.click(); await ann.page.getByRole('dialog', { name: 'Unblock?' }).getByRole('button', { name: 'Unblock' }).click()
        // Since blocking works without a connection, it can be done at once.
        seen = { turns: Boolean(await until(async () => (await row.locator('.spinner').count()) || !(await row.count()), 1500, 20)) }
        seen.goes = Boolean(await until(async () => !(await row.count()), 30_000))
      } finally { ann.engine.line.set('good'); await ann.home() }
      return { there: !seen.turns || !seen.goes, seen }
    },
  },
  B169: {
    words: 'A phone in someone’s pocket moves only once when a call comes, however long it rings',
    async run({ ann, ben, pair }) {
      await ben.page.evaluate(() => { window.moved = []; navigator.vibrate = (what) => { window.moved.push(what === 0 ? 'stop' : 'go'); return true } })
      await ben.enter(pair); await ben.home(); await ann.enter(pair)
      await ann.button('Voice call').click()
      await ben.page.locator('.incoming').waitFor({ timeout: 20_000 }); await wait(5500)
      await ann.button('Leave the call').click(); await ben.page.locator('.incoming').waitFor({ state: 'detached', timeout: 20_000 }); await wait(500)
      const seen = await ben.page.evaluate(() => window.moved)
      return { there: seen.filter((one) => one === 'go').length < 3 || seen.at(-1) !== 'stop', seen }
    },
  },
  B170: {
    words: 'Whoever shows something with the camera at the back of their phone sees it the wrong way round',
    async run({ ann, ben, pair }) {
      // The test's cameras don't say where they are.
      await ben.page.evaluate(() => {
        const media = window.matchMedia.bind(window)
        window.matchMedia = (what) => (what.includes('coarse') ? { matches: true } : media(what))
        let facing = 'user'
        const [ask, about] = [navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices), MediaStreamTrack.prototype.getSettings]
        navigator.mediaDevices.getUserMedia = (what) => { const wanted = what?.video?.facingMode; facing = wanted?.ideal ?? wanted?.exact ?? wanted ?? facing; return ask(what) }
        MediaStreamTrack.prototype.getSettings = function () { return { ...about.call(this), ...(this.kind === 'video' ? { facingMode: facing } : {}) } }
      })
      const seen = {}
      try {
        await ben.enter(pair); await ben.button('Video call').click(); await ann.page.locator('.incoming').waitFor({ timeout: 20_000 }); await ann.button('Answer').click()
        const own = ben.page.locator(`.tile[data-user="${ben.owner.user}"] video`); await own.waitFor({ timeout: 20_000 })
        const mirrored = () => own.evaluate((one) => getComputedStyle(one).scale.startsWith('-1'))
        seen.front = await mirrored()
        await ben.button('Switch camera').click(); await wait(2500); seen.back = await mirrored()
        await ben.button('Switch camera').click(); await wait(2500); seen.again = await mirrored()
      } finally { await ben.button('Leave the call').click().catch(() => {}); await ann.home() }
      return { there: !seen.front || seen.back || !seen.again, seen }
    },
  },
  B171: {
    words: 'Signing out takes three seconds longer than it has to, and so does deleting an account',
    async run(_, c) {
      // Nobody whom another test signs in.
      const g = c.people.priya?.gadgets[0] ?? (await c.blank('priya')).gadgets[0]
      const { url } = g.engine.line, took = {}
      for (const way of ['logout', 'delete']) {
        await g.page.evaluate(([server, username, password]) => window.ear.run('account.register', { server, username, password, name: 'Priya' }), [url, `priya${Date.now().toString(36)}`, PASSWORD])
        await wait(4000)
        took[way] = await g.page.evaluate(async ([way, password]) => {
          const from = Date.now()
          await window.ear.run(`account.${way}`, { password })
          return Date.now() - from
        }, [way, PASSWORD])
      }
      // What still held the account was waited for that long before the answer came.
      return { there: Object.values(took).some((ms) => ms > 3000), seen: took }
    },
  },
  B172: {
    words: 'Whoever opens the list of microphones during a call and plugs in a headset then doesn’t see it there',
    async run({ ann, ben, pair }) {
      try {
        await ann.enter(pair); await ann.button('Voice call').first().click()
        await ben.button('Answer').first().click({ timeout: 30_000 })
        await ann.page.locator('section.call[data-status=on]').waitFor({ timeout: 40_000 })
        await ann.button('Microphone, camera and speaker').click()
        const list = ann.page.locator('.dialog select').first(); await list.waitFor({ timeout: 8000 })
        const names = () => list.locator('option').allTextContents()
        const before = await names()
        await ann.page.evaluate(() => {
          const media = navigator.mediaDevices, all = media.enumerateDevices.bind(media)
          media.enumerateDevices = async () => { const now = await all(); return [...now, { deviceId: 'headset', groupId: 'headset', kind: 'audioinput', label: 'Headset', toJSON() {} }] }
          media.dispatchEvent(new Event('devicechange'))
        })
        const there = await until(async () => (await names()).includes('Headset'), 4000)
        return { there: !before.length ? null : !there, seen: { before, after: await names() } }
      } finally {
        await ann.button('Done').click().catch(() => {}); await wait(500)
        await ann.button('Leave the call').click().catch(() => {}); await ann.home(); await ann.reload()
      }
    },
  },
  B173: {
    words: 'A locked app hears of no messages and calls, and doesn’t say so: on Android its notice even says that they can reach you',
    async run({ ben }) {
      // What the phone's own part hears.
      await ben.page.addInitScript(() => {
        if (sessionStorage.getItem('android')) window.NacreScreen = { ready() {}, dark() {}, shield() {}, copySecret() {}, expects() {}, ring() {}, keep(_, connected) { window.reaches = connected } }
      })
      await ben.page.evaluate(() => sessionStorage.setItem('android', '1'))
      const code = '271828', reaches = (what) => until(() => ben.page.evaluate((what) => window.reaches === what, what), 8000)
      const says = async () => (await ben.page.locator('.settings').last().innerText()).includes('no messages or calls reach this device')
      let on = false
      try {
        await ben.reload(); await until(async () => (await ben.look()).heading === 'home', 15_000)
        const open = Boolean(await reaches(true))
        await settings(ben, 'App lock'); const before = await says()
        await ben.page.getByLabel('Passcode', { exact: true }).fill(code); await ben.page.getByLabel('Again').fill(code); await ben.button('Turn on').click()
        await ben.button('Lock now').waitFor(); on = true
        const after = await says()
        await ben.button('Lock now').click(); await until(async () => (await ben.look()).heading === 'Locked.', 15_000)
        const locked = Boolean(await reaches(false))
        await unlock(ben, code)
        const again = Boolean(await reaches(true))
        return { there: open ? !before || !after || !locked || !again : null, seen: { open, before, after, locked, again } }
      } finally {
        await ben.page.evaluate(() => sessionStorage.removeItem('android'))
        if ((await ben.look()).heading === 'Locked.') await unlock(ben, code)
        if (on) {
          await settings(ben, 'App lock'); await ben.button('Turn app lock off').click()
          await ben.page.getByLabel('Your passcode').fill(code); await ben.button('Turn off').click(); await wait(1500)
        }
        await ben.home(); await ben.reload()
      }
    },
  },
  B174: {
    words: 'Whoever taps a notification while the app is locked ends up in the list of chats after unlocking, and not in that chat',
    async run({ ann, ben, pair }) {
      const code = '271828'
      let on = false
      try {
        await ann.home()
        await ann.page.evaluate(() => {
          window.notes = []; window.looked = { permission: 0, focus: 0 }
          window.Notification = class {
            static get permission() { window.looked.permission++; return 'granted' }
            static requestPermission = async () => 'granted'
            constructor(title, { body }) { Object.assign(this, { body }); window.notes.push(this) }
            close() {}
          }
          document.hasFocus = () => { window.looked.focus++; return false }
        })
        await ben.enter(pair); await ben.move('say', { room: pair, text: 'for the notification' })
        const sent = Date.now(), wire = until(async () => (await ann.rooms())?.find((one) => one.id === pair)?.unread, 45_000).then(() => Date.now() - sent)
        const came = Boolean(await until(() => ann.page.evaluate(() => window.notes.length), 45_000)), took = Date.now() - sent, onWire = await wire; if (took > 10_000) console.warn(`B174: ${took} ms until the notification, ${onWire} ms until the list`)
        await ann.page.evaluate(() => { document.hasFocus = () => true })
        if (!came) return { there: null, seen: { chat: await lastOf(pair, ann, ben), look: await ann.look(), rows: await ann.rooms(), kept: await ann.page.evaluate(() => ({ ...localStorage, title: document.title, looked: { ...window.looked }, hidden: document.hidden, permission: window.Notification.permission })) } }
        await settings(ann, 'App lock')
        await ann.page.getByLabel('Passcode', { exact: true }).fill(code); await ann.page.getByLabel('Again').fill(code); await ann.button('Turn on').click()
        await ann.button('Lock now').waitFor(); on = true
        await wait(400); await ann.button('Lock now').click(); await until(async () => (await ann.look()).heading === 'Locked.', 15_000)
        await ann.page.evaluate(() => window.notes.at(-1).onclick()); await wait(500)
        await unlock(ann, code)
        const shows = Boolean(await until(async () => (await texts(ann)).includes('for the notification'), 10_000))
        return { there: came ? !shows : null, seen: { came, shows, said: (await ann.page.locator('.conversation').innerText().catch(() => '')).slice(0, 200) } }
      } finally {
        if ((await ann.look()).heading === 'Locked.') await unlock(ann, code)
        if (on) {
          await settings(ann, 'App lock'); await ann.button('Turn app lock off').click()
          await ann.page.getByLabel('Your passcode').fill(code); await ann.button('Turn off').click(); await wait(1500)
        }
        await ann.home()
      }
    },
  },
  B175: {
    words: 'From a group there’s no way to write to one of its people alone: one has to know their address and look for them',
    async run({ ann, group }) {
      await ann.enter(group); await ann.button('Chat details').click(); await wait(400)
      await ann.page.locator('.details .person', { hasText: 'Cleo' }).click()
      const entry = ann.page.getByRole('menuitem', { name: 'Send a message' })
      const offered = Boolean(await until(() => entry.count(), 3000))
      if (offered) { await wait(400); await entry.click() } else await ann.page.keyboard.press('Escape')
      const there = offered && Boolean(await until(async () => (await ann.look()).title === 'Cleo', 15_000))
      return { there: !there, seen: { offered, there, title: (await ann.look()).title } }
    },
  },
  B176: {
    words: 'Someone reacts to a message or changes one without a connection, and may not send when it’s back, because an identity changed: it looks done here, and the others never get it, also after “it’s fine”',
    async run(_, c) {
      const one = (await c.add(`kim${Date.now() % 10000}`, ['desktop'])).gadgets[0], two = (await c.add(`lou${Date.now() % 10000}`, ['desktop'])).gadgets[0]
      const room = await c.together(one.owner, [two.owner], 'Changed identity')
      const ask = (g, command, args = {}) => g.page.evaluate(([a, b]) => window.ear.run(a, b), [command, args])
      const items = async (g) => (await ask(g, 'timeline.open', { room })).items.filter((item) => item.event && item.text)
      const find = async (g, text) => (await items(g)).find((item) => item.text === text)
      for (const text of ['first', 'second']) await ask(one, 'timeline.send', { room, text, mentions: [] })
      if (!(await until(async () => (await find(one, 'second')) && (await find(two, 'second')), 20_000))) return { there: null, seen: 'the messages didn’t come' }
      one.engine.line.set('cut'); await wait(300)
      await ask(two, 'trust.start_over', { password: PASSWORD })
      await ask(one, 'timeline.react', { room, event: (await find(one, 'second')).event, key: '👍' })
      await ask(one, 'timeline.edit', { room, event: (await find(one, 'first')).event, text: 'first, changed', mentions: [] })
      one.engine.line.set('good')
      await one.enter(room); const fine = one.button('I asked them, it’s fine'); await fine.waitFor({ timeout: 20_000 }); await wait(4000)
      await fine.click()
      const got = async () => [Boolean(await find(two, 'first, changed')), (await find(two, 'second'))?.reactions.length === 1]
      await until(async () => (await got()).every(Boolean), 20_000)
      const [changed, reaction] = await got()
      return { there: !changed || !reaction, seen: { changed, reaction } }
    },
  },
  B177: {
    words: 'Someone begins to change a message that is still on its way, and is done when it has arrived: “Event not found in timeline”, and the change is gone',
    async run({ ann, group: room }) {
      const ask = (command, args = {}) => ann.page.evaluate(([a, b]) => window.ear.run(a, b), [command, args])
      const text = `on its way ${Date.now() % 100000}`, find = async (text) => (await ask('timeline.open', { room })).items.find((item) => item.text === text)
      ann.engine.line.set('slow')
      try {
        await ask('timeline.open', { room }); await ask('timeline.send', { room, text, mentions: [] })
        const { transaction } = await until(async () => { const item = await find(text); return item?.transaction && item }, 5000) || {}
        ann.engine.line.set('good')
        await until(async () => (await find(text))?.event, 20_000)
        // So does a chat in which very much arrives at once.
        await ask('timeline.close', { room }); await ask('timeline.open', { room })
        const said = await ask('timeline.edit', { room, transaction, text: `${text}, changed`, mentions: [] }).then(() => 'fine', (error) => error.message)
        const changed = Boolean(await until(() => find(`${text}, changed`), 5000))
        return { there: !transaction ? null : !changed, seen: { said: said.slice(0, 200), changed } }
      } finally { ann.engine.line.set('good') }
    },
  },
  B178: {
    words: 'On a slow line: whoever looks for one person under “New chat” still sees the others under the name that they typed, and taps the wrong one',
    async run({ ann, pair }) {
      try {
        await ann.enter(pair)
        await ann.button('New chat').first().click()
        const people = () => ann.page.locator('.dialog .person').allInnerTexts()
        if (!(await until(async () => (await people()).length > 1, 8000))) return { there: null, seen: 'nobody stands there' }
        const before = await people()
        ann.engine.line.set('hang')
        await ann.page.getByLabel('Find people').fill('cleo'); await wait(1500)
        const friend = await people()
        await ann.page.getByLabel('Find people').fill('nobody-of-that-name'); await wait(1500)
        const nobody = await people(), says = await ann.page.locator('.dialog').innerText()
        ann.engine.line.set('good')
        await ann.page.getByLabel('Find people').fill('cleo')
        const found = await until(async () => (await people()).some((one) => /cleo/i.test(one)), 40_000)
        return { there: friend.length !== 1 || !/cleo/i.test(friend[0]) || nobody.length > 0 || /Nobody found/.test(says) || !found, seen: { before, friend, nobody, found: Boolean(found) } }
      } finally { ann.engine.line.set('good'); await ann.page.keyboard.press('Escape'); await ann.home() }
    },
  },
  B179: {
    words: 'Whoever writes “@” and the last name of someone in the group, or the name in their address, isn’t offered them',
    async run({ ann, cleo, group }) {
      const was = await cleo.page.evaluate(() => window.ear.run('account.profile').then(({ name }) => name))
      await cleo.page.evaluate(() => window.ear.run('account.set_profile', { name: 'Philippa Marchetti' }))
      try {
        await ann.enter(group)
        const field = ann.field, offered = () => ann.page.locator('.suggestions [role=option]').allInnerTexts()
        const ask = async (word) => { await field.fill(''); await field.click(); await ann.page.keyboard.type(`and @${word}`, { delay: 30 }); return Boolean(await until(async () => (await offered()).some((one) => one.includes('Philippa')), 12_000)) }
        const first = await ask('phil'), last = await ask('march'), address = await ask('cle')
        await field.fill('')
        return { there: !first ? null : !last || !address, seen: { first, last, address } }
      } finally { await cleo.page.evaluate((name) => window.ear.run('account.set_profile', { name }), was); await ann.field.fill('').catch(() => {}); await wait(2500) }
    },
  },
  B180: {
    words: 'What someone reads without a connection still counts as unread in the list, and for ever when the app locks or closes before there’s one again',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'In the tunnel')
      const run = (command, args = {}) => ben.page.evaluate(([command, args]) => window.ear.run(command, args).then((answer) => answer ?? 'done', (error) => ({ error: error.message })), [command, args])
      const unread = async () => (await ben.rooms())?.find((one) => one.id === room)?.unread
      const passcode = 'long enough 8'
      await run('app.set_passcode', { passcode })
      try {
        await ben.home()
        for (const n of [1, 2, 3]) await ann.move('say', { room, text: `stop ${n}` })
        if (!(await until(async () => (await unread()) === 3, 15_000))) return { there: null, seen: `${await unread()} unread at first` }
        ben.engine.line.set('cut'); await wait(1500)
        await ben.enter(room); await wait(1500); await ben.home()
        const without = await until(async () => (await unread()) === 0, 3000)
        await run('app.lock'); await until(async () => (await ben.look()).heading === 'Locked.', 10_000)
        await run('app.unlock', { passcode }); await until(async () => (await ben.look()).state === 'ready', 20_000)
        const later = await until(async () => (await unread()) === 0, 3000)
        ben.engine.line.set('good')
        const after = await until(async () => (await ann.page.evaluate((room) => window.ear.run('timeline.open', { room }), room)).items.some((one) => one.text === 'stop 3' && one.read_by?.length), 45_000)
        await ann.move('say', { room, text: 'stop 4' })
        const next = await until(async () => (await unread()) === 1, 15_000)
        return { there: !without || !later || !after || !next, seen: { without: Boolean(without), later: Boolean(later), after: Boolean(after), next: next ? 1 : await unread() } }
      } finally { ben.engine.line.set('good'); await run('app.set_passcode', { passcode: null, current: passcode }) }
    },
  },
  B181: {
    words: 'Whoever comes back to a chat with many new messages isn’t shown where they begin: it opens at its end, and all of them count as read',
    async run({ ann, cleo, second }, c) {
      const room = await c.together(ann.owner, [cleo.owner], 'A long afternoon')
      const unread = async () => (await cleo.rooms())?.find((one) => one.id === room)?.unread
      const line = () => cleo.page.evaluate(() => {
        const line = document.querySelector('.new-line'), view = document.querySelector('.timeline')
        const from = line?.getBoundingClientRect().top - view.getBoundingClientRect().top
        return { next: line?.nextElementSibling?.querySelector('.bubble')?.innerText.split('\n')[0] ?? null, seen: from >= 0 && from < view.clientHeight, left: Math.round(view.scrollHeight - view.scrollTop - view.clientHeight), button: document.querySelector('.to-end')?.getAttribute('aria-label') ?? null }
      })
      const write = async (word, count) => { for (let n = 1; n <= count; n++) await ann.page.evaluate(([room, text]) => window.ear.run('timeline.send', { room, text }), [room, `${word} ${n}`]) }
      await write('before', 5); await until(async () => (await unread()) === 5, 15_000); await cleo.enter(room); await until(async () => (await unread()) === 0, 10_000); await cleo.enter(second)
      await write('new', 60)
      if (!(await until(async () => (await unread()) === 60, 30_000))) return { there: null, seen: `${await unread()} unread` }
      await cleo.enter(room); await wait(1200)
      const many = await line(), still = await unread()
      const end = cleo.page.locator('.to-end'); if (await end.count()) await end.click()
      const over = Boolean(await until(async () => (await unread()) === 0, 10_000)); await cleo.enter(second)
      await write('two', 2); await until(async () => (await unread()) === 2, 15_000)
      await cleo.enter(room); await wait(800); const few = await line()
      // The chat stays open, and someone works in another window.
      await cleo.page.evaluate(() => { document.hasFocus = () => false }); await write('away', 3)
      await until(async () => (await line()).next === 'away 1', 6000); const away = await line()
      await cleo.page.evaluate(() => { delete document.hasFocus })
      const good = many.next === 'new 1' && many.seen && still > 30 && over && few.next === 'two 1' && few.left < 60 && away.next === 'away 1'
      return { there: !good, seen: { many, still, over, few, away } }
    },
  },
  B182: {
    words: 'After a new name or picture is saved, the settings still show the old one until they’re opened again',
    async run({ ben }) {
      const was = await ben.page.evaluate(() => window.ear.run('account.profile').then(({ name }) => name))
      const row = () => ben.page.locator('.settings .profile-row b').innerText()
      await ben.home(); await ben.button('Settings').last().click(); await until(async () => (await row()) === was, 5000)
      await ben.page.locator('.settings .profile-row').click(); await wait(400)
      const field = ben.page.getByLabel('Name', { exact: true })
      await until(async () => (await field.inputValue()) === was, 5000); await field.fill('Benedetto')
      await ben.button('Save').click(); await until(async () => ben.button('Save').isDisabled(), 8000); await wait(500)
      await ben.button('Back to settings').click()
      const now = Boolean(await until(async () => (await row()) === 'Benedetto', 3000)), shows = await row()
      await ben.page.evaluate((name) => window.ear.run('account.set_profile', { name }), was); await ben.home()
      return { there: !now, seen: { shows } }
    },
  },
  B183: {
    words: 'After someone is unblocked on a bad line, or right before the app closes, what they changed or deleted meanwhile never comes: a deleted message stays readable',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], 'Back again')
      const says = async (g, command, args) => g.page.evaluate(([command, args]) => window.ear.run(command, args).then((answer) => answer ?? 'done', (error) => ({ error: error.message })), [command, args])
      const shows = async () => ((await says(ben, 'timeline.open', { room })).items ?? []).map((one) => one.text)
      const block = (on) => says(ben, 'people.block', { user: ann.owner.user, on })
      for (const text of ['the old address', 'a secret', 'nothing else']) await says(ann, 'timeline.send', { room, text })
      if (!(await until(async () => (await shows()).includes('nothing else'), 15_000))) return { there: null, seen: 'the messages didn’t arrive' }
      const mine = (await says(ann, 'timeline.open', { room })).items, of = (text) => mine.find((one) => one.text === text)?.event
      const seen = {}
      for (const how of ['line', 'closed']) {
        await block(true); await wait(1500)
        if (how === 'line') await says(ann, 'timeline.edit', { room, event: of('the old address'), text: 'the new address' })
        else await says(ann, 'timeline.delete', { room, event: of('a secret') })
        // With this, the server goes on: what it left out before never comes.
        await says(cleo, 'timeline.send', { room, text: `from someone else ${how}` })
        if (!(await until(async () => (await shows()).includes(`from someone else ${how}`), 15_000))) return { there: null, seen: `nothing of others came: ${how}` }
        ben.engine.line.set('nohistory'); await block(false); await wait(2500)
        if (how === 'closed') await ben.crash()
        ben.engine.line.set('good')
        seen[how] = Boolean(await until(async () => { const now = await shows(); return how === 'line' ? now.includes('the new address') : now.length && !now.includes('a secret') }, 40_000))
      }
      return { there: !seen.line || !seen.closed, seen }
    },
  },
  B184: {
    words: 'A photo or a video that is sent on has no small picture: whoever gets it sees an empty box until they load all of it',
    async run({ ann, ben, pair }, c) {
      const to = await c.together(ann.owner, [ben.owner], 'Sent on')
      // Asked on the other device, because the window that has the chat open would hear no more news.
      const files = async (room) => (await ben.page.evaluate((room) => window.ear.run('timeline.open', { room }), room)).items.filter((one) => one.file)
      const seen = {}
      for (const kind of ['photo', 'video']) {
        const before = (await files(pair)).length, there = (await files(to)).length
        await ann.enter(pair)
        await ann.page.getByTestId('files').setInputFiles(file(c, kind, `on${kind}`)); await wait(600)
        await ann.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click()
        const one = await until(async () => (await files(pair)).slice(before).find((one) => one.event), 30_000)
        if (!one?.file.info?.thumbnail_file) return { there: null, seen: `${kind}: ${JSON.stringify(one?.file?.info ?? null)}` }
        await ann.menu(one.event, 'Forward'); await wait(400)
        await ann.page.getByRole('dialog').getByLabel('Search chats').fill('Sent on')
        await ann.page.getByRole('dialog').locator('.person', { hasText: 'Sent on' }).first().click()
        const info = (await until(async () => (await files(to)).slice(there).find((one) => one.event), 30_000))?.file.info
        seen[kind] = info ? { small: Boolean(info.thumbnail_file), same: info.w === one.file.info.w && info.h === one.file.info.h } : null
      }
      if (!seen.photo || !seen.video) return { there: null, seen }
      return { there: ![seen.photo, seen.video].every((one) => one.small && one.same), seen }
    },
  },
  B185: {
    words: 'On an iPhone nobody can pin, mute or archive a chat, because holding it does nothing there; and holding a message opens no menu when the finger moves a little',
    async run({ ann, ben, pair }, c) {
      await c.move(ann, 'say', { room: pair, text: 'hold me' })
      // An iPhone tells of the finger only, and never of a right click.
      const holds = (selector, far) => ben.page.evaluate(async ([selector, far]) => {
        const target = [...document.querySelectorAll(selector)].at(-1), { left, top, width, height } = target.getBoundingClientRect()
        const [x, y] = [left + width / 2, top + height / 2]
        const tell = (type, dx) => { const one = new Touch({ identifier: 1, target, clientX: x + dx, clientY: y }); return target.dispatchEvent(new TouchEvent(type, { touches: type === 'touchend' ? [] : [one], changedTouches: [one], bubbles: true, cancelable: true })) }
        tell('touchstart', 0); await new Promise((next) => setTimeout(next, 120)); tell('touchmove', far)
        await new Promise((next) => setTimeout(next, 600))
        const menu = [...document.querySelectorAll('[role=menuitem]')].map((one) => one.innerText.trim()).filter(Boolean)
        // Where the app doesn't want a tap to follow, there's none.
        return { menu, taps: tell('touchend', far) }
      }, [selector, far])
      await ben.home(); await wait(500)
      const chat = await holds(`.chat-row[data-room="${pair}"]`, 4); await ben.page.keyboard.press('Escape'); await wait(300)
      const scrolls = await holds(`.chat-row[data-room="${pair}"]`, 40); await ben.page.keyboard.press('Escape')
      await ben.enter(pair); await until(async () => (await ben.messages()).some((one) => one.text === 'hold me'), 10_000); await wait(400)
      const message = await holds('.message .bubble', 4); await ben.page.keyboard.press('Escape')
      const good = chat.menu.includes('Mute') && !chat.taps && !scrolls.menu.length && scrolls.taps && message.menu.includes('Reply')
      return { there: !good, seen: { chat, scrolls, message } }
    },
  },
  B186: {
    words: 'Whoever reads some of many new messages and leaves the chat starts at the first of them again the next time, and the list still counts all of them',
    async run({ ann, cleo, second }, c) {
      const room = await c.together(ann.owner, [cleo.owner], 'Half of it')
      const unread = async () => (await cleo.rooms())?.find((one) => one.id === room)?.unread
      const write = async (word, count) => { for (let n = 1; n <= count; n++) await ann.page.evaluate(([room, text]) => window.ear.run('timeline.send', { room, text }), [room, `${word} ${n}`]) }
      const first = () => cleo.page.evaluate(() => Number(document.querySelector('.new-line')?.nextElementSibling?.querySelector('.bubble')?.innerText.match(/^part (\d+)/)?.[1] ?? 0))
      await write('before', 2); await until(async () => (await unread()) === 2, 15_000)
      await cleo.enter(room); await until(async () => (await unread()) === 0, 10_000); await cleo.enter(second)
      await write('part', 80); if (!(await until(async () => (await unread()) === 80, 30_000))) return { there: null, seen: `${await unread()} unread` }
      await cleo.enter(room); await wait(1500); const began = await first(), some = await unread()
      await cleo.page.evaluate(() => { const view = document.querySelector('.timeline'); view.scrollTop += view.clientHeight }); await wait(2000)
      const more = await unread()
      await cleo.enter(second); await wait(1500); const outside = await unread()
      await cleo.enter(room); await wait(1500); const again = await first()
      // What was read counts at the server too, and not only here.
      const told = Boolean(await until(async () => (await ann.page.evaluate((room) => window.ear.run('timeline.open', { room }), room)).items.some((one) => one.read_by?.length && /^part /.test(one.text)), 8000))
      const good = began === 1 && some < 80 && more < some && more > 0 && outside === more && again === 80 - more + 1 && told
      return { there: !good, seen: { began, some, more, outside, again, told } }
    },
  },
  B187: {
    words: 'Without a connection the settings don’t know the person’s own name and picture, and the box for the name is empty',
    async run({ cleo }) {
      const run = (command, args = {}) => cleo.page.evaluate(([command, args]) => window.ear.run(command, args).then((answer) => answer ?? 'done', (error) => ({ error: error.message })), [command, args])
      const { name: was } = await run('account.profile')
      await run('account.set_profile', { name: 'Cleo of the harbour' }); await run('account.profile')
      const open = async () => {
        await cleo.home(); await cleo.button('Settings').last().click(); await wait(2800)
        const row = await cleo.page.locator('.settings .profile-row b').innerText()
        await cleo.page.locator('.settings .profile-row').click(); await wait(2800)
        const box = await cleo.page.getByLabel('Name', { exact: true }).inputValue(); await cleo.home()
        return [row, box]
      }
      try {
        cleo.engine.line.set('cut'); await wait(800); const cut = await open()
        cleo.engine.line.set('hang'); const hang = await open()
        return { there: [...cut, ...hang].some((one) => one !== 'Cleo of the harbour'), seen: { cut, hang } }
      } finally { cleo.engine.line.set('good'); await wait(500); await run('account.set_profile', { name: was }); await run('account.profile') }
    },
  },
  B188: {
    words: 'On a phone there’s no way to see who gave a reaction in a group, or who has read a message',
    async run({ ann, ben, cleo }, c) {
      const run = (g, command, args = {}) => g.page.evaluate(([command, args]) => window.ear.run(command, args).then((answer) => answer ?? 'done', (error) => ({ error: error.message })), [command, args])
      const room = await c.together(ben.owner, [ann.owner, cleo.owner], 'Who was it')
      await c.move(ben, 'say', { room, text: 'who comes along?' }); await ben.enter(room)
      const event = await until(async () => (await ben.messages()).find((one) => one.text === 'who comes along?')?.event, 10_000)
      for (const g of [ann, cleo]) { await until(async () => (await run(g, 'timeline.open', { room })).items?.some((one) => one.event === event), 15_000); await run(g, 'timeline.react', { room, event, key: '👍' }) }
      const chip = ben.page.locator(`.message[data-event="${event}"] .reactions button`).first()
      if (!(await until(async () => (await chip.count()) && (await chip.innerText()).includes('2'), 15_000))) return { there: null, seen: 'the reactions didn’t come' }
      const menu = () => ben.page.locator('.menu [role=menuitem]').allInnerTexts()
      const lifted = await chip.evaluate(async (target) => {
        const { left, top, width, height } = target.getBoundingClientRect(), one = new Touch({ identifier: 1, target, clientX: left + width / 2, clientY: top + height / 2 })
        const tell = (type) => target.dispatchEvent(new TouchEvent(type, { touches: type === 'touchend' ? [] : [one], changedTouches: [one], bubbles: true, cancelable: true }))
        tell('touchstart'); await new Promise((next) => setTimeout(next, 650)); return tell('touchend')
      })
      const reacted = await menu(); await ben.page.keyboard.press('Escape'); await wait(300)
      for (const g of [ann, cleo]) await run(g, 'timeline.read', { room })
      const readers = ben.page.locator('.readers').last(), read = []
      if (await until(() => readers.count(), 10_000)) { await wait(800); await readers.click({ timeout: 3000 }).catch(() => {}); await wait(300); read.push(...await menu()); await ben.page.keyboard.press('Escape') }
      const both = (all) => all.length === 2 && ['Ann', 'Cleo'].every((name) => all.some((one) => one.includes(name)))
      return { there: !both(reacted) || lifted || !both(read), seen: { reacted, lifted, read } }
    },
  },
  B189: {
    words: 'Whoever changes a message and leaves the chat at once isn’t told that the change didn’t go out, because the app wanted to ask something first',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [cleo.owner], 'Changed in a hurry'), other = await c.together(ann.owner, [cleo.owner], 'Another one')
      await c.move(ann, 'say', { room, text: 'at eight' })
      const event = await until(async () => (await ann.messages()).find((one) => one.text === 'at eight')?.event, 15_000)
      const said = await ann.page.evaluate(([room, user]) => window.ear.run('rooms.invite', { room, user }).then(() => 'done', (error) => error.message), [room, ben.owner.user])
      if (!event || said !== 'done') return { there: null, seen: { event, said } }
      await wait(2500)
      // The engine takes a moment to answer, as it does when it has to ask the server who is in the group.
      await ann.page.addInitScript(() => {
        const { set } = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(WebSocket.prototype), 'onmessage'), send = WebSocket.prototype.send
        const slow = new Set()
        WebSocket.prototype.send = function (text) { const { id, command } = JSON.parse(typeof text === 'string' ? text : '{}'); if (command === 'timeline.edit') slow.add(id); send.call(this, text) }
        Object.defineProperty(WebSocket.prototype, 'onmessage', { set(heard) { set.call(this, (event) => (typeof event.data === 'string' && slow.has(JSON.parse(event.data).id) ? (window.letGo = () => { window.lateEdit = 'came'; heard(event) }) : heard(event))) } })
      })
      await ann.crash(100); await ann.enter(room)
      await until(async () => (await ann.messages()).some((one) => one.event === event), 15_000)
      await ann.menu(event, 'Edit')
      // On a slow machine the old words get into the box only after the menu has closed.
      await until(async () => (await ann.look()).draft === 'at eight', 10_000)
      await ann.field.fill('at nine'); await until(async () => (await ann.look()).draft === 'at nine', 3000); const box = (await ann.look()).draft
      await ann.button('Save').click(); await ann.enter(other)
      // Only now, however long the machine took for that.
      const gone = !(await ann.page.evaluate(() => window.lateEdit)), came = await until(() => ann.page.evaluate(() => { window.letGo?.(); return window.lateEdit }), 15_000)
      const told = await until(async () => (await ann.look()).toasts.some((one) => one.text.includes('wasn’t sent')), 3000, 50)
      const { toasts, dialogs } = await ann.look()
      return { there: gone && came ? !told : null, seen: { gone, came, box, toasts, dialogs } }
    },
  },
  B190: {
    words: 'What someone read without a connection is told to the others afterwards, though they switched read receipts off meanwhile',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Not your business')
      try {
        await ben.home()
        await ann.move('say', { room, text: 'did you see this?' })
        const unread = async () => (await ben.rooms())?.find((one) => one.id === room)?.unread
        if (!(await until(async () => (await unread()) === 1, 15_000))) return { there: null, seen: 'it didn’t arrive' }
        ben.engine.line.set('cut'); await wait(1500)
        await ben.enter(room); await wait(1500); await ben.home()
        await settings(ben, 'Notifications')
        const receipts = ben.page.getByRole('switch', { name: /Read receipts/ }); await wait(500)
        await receipts.click(); await wait(500)
        const off = (await receipts.getAttribute('aria-checked')) === 'false'
        ben.engine.line.set('good'); await ben.home()
        // The own devices hear of it. When the server has it, the others would have it too.
        const known = await until(() => ben.page.evaluate(async (room) => { const { items } = await window.ear.run('timeline.open', { room }); return items.length > 0 }, room), 45_000)
        await wait(12_000)
        const seen = await ann.page.evaluate((room) => window.ear.run('timeline.open', { room }).then(({ items }) => items.find((one) => one.text === 'did you see this?')?.read_by), room)
        return { there: off && known ? Boolean(seen?.length) : null, seen: { off, known, seen, unread: await unread() } }
      } finally { ben.engine.line.set('good'); await wait(1000); await ask(ben, 'account.set_receipts', { on: true }); await ben.page.evaluate(() => localStorage.removeItem('read-receipts')); await ben.reload() }
    },
  },
  B191: {
    words: 'On an iPhone with iOS 16.0 to 16.3 the window stays empty, and where the system is too old for the app nothing says so',
    async run({ ann }) {
      const errors = [], note = (error) => errors.push(error.message.slice(0, 120)), files = /\/assets\/index-[^/]*\.js/
      const drawn = () => until(() => ann.page.locator('.home, .start').count(), 10_000).then(Boolean)
      ann.page.on('pageerror', note)
      try {
        // Safari before 16.4 refuses such a pattern, when it's made and not before.
        await ann.page.addInitScript(() => {
          if (!sessionStorage.oldSystem) return
          const refuse = (pattern) => { if (/\(\?<[=!]/.test(String(pattern))) throw new SyntaxError('Invalid regular expression: invalid group specifier name') }
          window.RegExp = new Proxy(RegExp, { apply: (made, self, args) => (refuse(args[0]), Reflect.apply(made, self, args)), construct: (made, args) => (refuse(args[0]), Reflect.construct(made, args)) })
        })
        await ann.page.evaluate(() => (sessionStorage.oldSystem = 'yes')); await ann.reload()
        const began = await drawn()
        await ann.page.evaluate(() => sessionStorage.removeItem('oldSystem'))
        // And a system that can't read the app's code at all.
        await ann.page.route(files, (route) => route.fulfill({ contentType: 'text/javascript', body: 'const = 1' }))
        await ann.reload()
        const words = ann.page.getByText('Nacre can’t start'), early = await words.isVisible().catch(() => false)
        const said = Boolean(await until(() => words.isVisible(), 18_000, 500))
        return { there: !began || early || !said, seen: { began, early, said, errors } }
      } finally { ann.page.off('pageerror', note); await ann.page.unroute(files); await ann.page.evaluate(() => sessionStorage.removeItem('oldSystem')); await ann.reload(); await drawn() }
    },
  },
  B194: {
    words: 'A file that the server refuses because someone has filled their share of its disk says “Not sent.” and no more',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'So many photos')
      await ann.enter(room)
      ann.engine.line.set('fullshare')
      try {
        await ann.page.getByTestId('files').setInputFiles(file(c, 'photo', 'fullshare1'))
        await ann.button('Send').last().click()
        const failed = ann.page.locator('.message .failed')
        if (!(await until(async () => (await failed.count()) === 1, 30_000))) return { there: null, seen: 'it didn’t fail' }
        const words = await failed.innerText()
        ann.engine.line.set('good')
        await failed.getByRole('button', { name: 'Try again' }).click()
        const went = Boolean(await until(async () => (await ann.messages()).some((one) => one.file && one.state === 'sent'), 30_000))
        return { there: !/Try again tomorrow/.test(words) || !went, seen: { words, went } }
      } finally { ann.engine.line.set('good') }
    },
  },
  B192: {
    words: '“Delete for everyone” does nothing for a message that the server has forgotten, as it does after 30 days, and says nothing',
    async run({ ann, ben, cleo }, c) {
      const run = (g, command, args = {}) => g.page.evaluate(([command, args]) => window.ear.run(command, args).then((answer) => answer ?? 'done', (error) => ({ error: error.message })), [command, args])
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], 'Long ago')
      // Cleo is no admin, so the server wants to see the message before it lets her delete it.
      const words = ['a word too much', 'and one more']
      await c.move(ann, 'say', { room, text: words[0] }); await c.move(cleo, 'say', { room, text: words[1] })
      const items = async (g) => (await run(g, 'timeline.open', { room })).items ?? [], has = async (g) => (await items(g)).filter((one) => words.includes(one.text)).map((one) => one.text)
      if (!(await until(async () => (await Promise.all([ann, ben, cleo].map(has))).every((all) => all.length === 2), 20_000))) return { there: null, seen: 'the messages didn’t come' }
      const events = Object.fromEntries((await items(ben)).filter((one) => one.text).map((one) => [one.text, one.event]))
      await run(cleo, 'timeline.send', { room, text: 'who is in?' })
      const asks = async (g) => (await items(g)).find((one) => one.text === 'who is in?')
      const asked = await until(async () => (await asks(ben))?.event, 10_000)
      await run(cleo, 'timeline.react', { room, event: asked, key: '👍' })
      if (!(await until(async () => (await asks(ann))?.reactions?.length, 10_000))) return { there: null, seen: 'the reaction didn’t come' }
      // So old that the app thinks of it.
      await wait(31_000)
      await c.move(ben, 'say', { room, text: 'time goes by' })
      if (!(await c.world.forget(room))) return { there: null, seen: 'the server didn’t forget' }
      const said = [await run(ann, 'timeline.delete', { room, event: events[words[0]] }), await run(cleo, 'timeline.delete', { room, event: events[words[1]] })]
      const gone = await until(async () => (await Promise.all([ann, ben, cleo].map(has))).every((all) => !all.length), 20_000)
      const left = await Promise.all([ann, ben, cleo].map(has))
      said.push(await run(cleo, 'timeline.react', { room, event: asked, key: '👍' }))
      const still = async () => (await Promise.all([ann, ben, cleo].map(asks))).map((one) => one?.reactions?.length ?? 0)
      const taken = await until(async () => (await still()).every((one) => !one), 15_000)
      await ben.home(); await wait(500)
      const row = (await ben.rooms()).find((one) => one.id === room)
      const odd = (await items(ben)).filter((one) => !['message', 'member', 'state', 'profile', 'deleted'].includes(one.kind)).map((one) => one.kind)
      return { there: !gone || !taken, seen: { said, left, reactions: await still(), unread: row?.unread, preview: row?.preview?.content, odd } }
    },
  },
  B193: {
    // Everyone's clock jumps by weeks, but the media server's. No call goes through after that.
    last: true,
    words: 'A device that was away for longer than the server keeps messages doesn’t say that some may be missing',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Back from the desert')
      const texts = async () => (await ben.messages()).map((one) => one.text)
      await c.move(ann, 'say', { room, text: 'have a good time' }); await ben.enter(room)
      if (!(await until(async () => (await texts()).includes('have a good time'), 15_000))) return { there: null, seen: 'it didn’t come' }
      ben.engine.line.keeps = 30
      // The app writes down that it was here.
      await ben.reload(); await ben.enter(room); await wait(1500)
      await ben.home(); ben.engine.line.set('cut'); await wait(500)
      const days = 40
      c.world.clock(days * 86_400); c.book.ahead += days * 86_400_000
      for (const g of Object.values(c.people).flatMap((one) => one.gadgets)) { g.skew += days * 86_400; await g.page.evaluate((skew) => window.shiftClock(skew), g.skew * 1000).catch(() => {}) }
      await wait(1500)
      await c.move(ann, 'say', { room, text: 'are you back?' })
      ben.engine.line.set('good')
      await ben.enter(room)
      const came = await until(async () => (await texts()).includes('are you back?'), 40_000)
      const note = ben.page.getByText('Messages may be missing here')
      const said = came && (await until(async () => (await note.count()) === 1, 8000)) ? await note.innerText() : ''
      // Between the two messages, and still there after a new start.
      const placed = said && await ben.page.evaluate(() => {
        const [note] = [...document.querySelectorAll('.timeline .note')].filter((one) => one.textContent.startsWith('Messages may')), rows = [...document.querySelectorAll('.message')]
        const behind = (row) => Boolean(note.compareDocumentPosition(row) & Node.DOCUMENT_POSITION_FOLLOWING)
        return rows.filter((row) => /good time|back\?/.test(row.textContent)).map(behind).join() === 'false,true'
      })
      await ben.crash(100); await ben.enter(room)
      const again = Boolean(await until(async () => (await note.count()) === 1, 15_000))
      ben.engine.line.keeps = 0
      return { there: came ? !said || !placed || !again : null, seen: { came: Boolean(came), said, placed, again } }
    },
  },
  B196: {
    words: 'When someone asks to compare pictures, the window for it takes the keyboard away from whoever is writing at that moment',
    async run({ ann, ben: joins, cleo }, c) {
      const lena = c.people.leo ?? await c.add('leo', ['desktop']), ben = lena.gadgets[0]
      const room = await c.together(ann.owner, [lena], null)
      await ann.enter(room); await ann.field.fill('')
      await ben.enter(room); await ben.button('Chat details').click()
      const verify = ben.page.locator('.details').getByRole('button', { name: 'Verify' }); await verify.waitFor({ timeout: 10_000 })
      const text = 'I write this without looking at the screen, because I know it by heart'
      const asked = wait(1500).then(() => verify.click())
      await ann.field.focus()
      for (const letter of text) { await ann.page.keyboard.type(letter); await wait(70) }
      await asked
      const { draft } = await ann.look()
      const shown = await until(async () => (await ann.look()).dialogs.length > 0, 12_000)
      await ann.tidy(); await ben.tidy(); await ann.field.fill('')
      // The same for the question whether a change may go to someone new: it comes when the server has answered.
      const group = await c.together(ann.owner, [cleo.owner], 'Not in the middle of a word')
      await c.move(ann, 'say', { room: group, text: 'at eight' })
      const event = await until(async () => (await ann.messages()).find((one) => one.text === 'at eight')?.event, 15_000)
      await ann.page.evaluate(([room, user]) => window.ear.run('rooms.invite', { room, user }), [group, joins.owner.user]); await wait(2500)
      await ann.menu(event, 'Edit'); await until(async () => (await ann.look()).draft === 'at eight', 10_000)
      // On a fast machine the question would be there before anyone can write a letter.
      await ann.page.evaluate(() => { window.ear.behind = 1200 })
      await ann.field.fill('at nine'); await ann.button('Save').click(); await until(async () => !(await ann.look()).editing, 3000)
      await ann.field.focus()
      for (const letter of text) { await ann.page.keyboard.type(letter); await wait(50) }
      await ann.page.evaluate(() => { window.ear.behind = null })
      const { draft: second } = await ann.look()
      const send = ann.page.getByRole('dialog', { name: /^Send it to/ }).getByRole('button', { name: 'Send' })
      const asked2 = await send.click({ timeout: 12_000 }).then(() => true, () => false)
      const changed = await until(async () => (await ann.messages()).some((one) => one.text === 'at nine'), 10_000)
      await ann.field.fill('')
      return { there: draft !== text || (shown && asked2 ? second !== text || !changed : null), seen: { draft, second, shown: Boolean(shown), asked: asked2, changed: Boolean(changed) } }
    },
  },
  B197: {
    words: 'On a slow line the list of chats goes back to an older state: a new message, or how many are unread, is gone from it until something else happens',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Old news')
      await ben.move('say', { room, text: 'the first one' })
      const row = async () => (await ann.page.locator('.chat-row', { hasText: 'Old news' }).allInnerTexts()).join().replace(/\s+/g, ' ')
      await ann.home(); await until(async () => (await row()).includes('the first one'), 15_000)
      // The engine makes the list at once, and its answer takes a moment longer than its news.
      await ann.page.addInitScript(() => {
        if (!localStorage.getItem('slow list')) return
        const { set } = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(WebSocket.prototype), 'onmessage'), send = WebSocket.prototype.send
        const slow = new Set()
        WebSocket.prototype.send = function (text) { const { id, command } = JSON.parse(typeof text === 'string' ? text : '{}'); if (command === 'rooms.list') slow.add(id); send.call(this, text) }
        Object.defineProperty(WebSocket.prototype, 'onmessage', { set(heard) { set.call(this, (event) => (typeof event.data === 'string' && slow.has(JSON.parse(event.data).id) ? setTimeout(() => { window.lateList = (window.lateList ?? 0) + 1; heard(event) }, 6000) : heard(event))) } })
      })
      try {
        await ann.page.evaluate(() => localStorage.setItem('slow list', '1')); await ann.reload(); await wait(1500)
        await ben.move('say', { room, text: 'the newest one' })
        const came = await until(async () => (await row().catch(() => '')).includes('the newest one'), 4000, 50)
        const early = !(await ann.page.evaluate(() => window.lateList))
        await until(() => ann.page.evaluate(() => window.lateList), 10_000); await wait(700)
        const after = await row()
        return { there: came && early ? !after.includes('the newest one') : null, seen: { came: Boolean(came), early, after } }
      } finally { await ann.page.evaluate(() => localStorage.removeItem('slow list')); await ann.reload() }
    },
  },
  B199: {
    words: 'Whether to block someone who invited them a second time is asked only when the server has answered: on a slow line half a minute later, over whatever they do then',
    async run({ ann, cleo }, c) {
      await ann.page.addInitScript(() => {
        if (!localStorage.getItem('slow leave')) return
        const { set } = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(WebSocket.prototype), 'onmessage'), send = WebSocket.prototype.send
        const slow = new Set()
        WebSocket.prototype.send = function (text) { const { id, command } = JSON.parse(typeof text === 'string' ? text : '{}'); if (command === 'rooms.leave') slow.add(id); send.call(this, text) }
        Object.defineProperty(WebSocket.prototype, 'onmessage', { set(heard) { set.call(this, (event) => (typeof event.data === 'string' && slow.has(JSON.parse(event.data).id) ? setTimeout(() => heard(event), 8000) : heard(event))) } })
      })
      const invite = async (name) => {
        const said = await cleo.page.evaluate(([name, user]) => window.ear.run('rooms.start_group', { name, people: [user] }).then(() => 'done', (error) => error.message), [name, ann.owner.user])
        const card = ann.page.getByTestId('invite').filter({ hasText: name }); await card.waitFor({ timeout: 20_000 }); return [said, card]
      }
      try {
        await ann.page.evaluate(() => localStorage.setItem('slow leave', '1')); await ann.reload(); await ann.home()
        const [first, one] = await invite('Come here'); await one.getByRole('button', { name: 'Decline' }).click()
        await one.waitFor({ state: 'detached', timeout: 20_000 }); await wait(9000)
        const early = (await ann.look()).dialogs
        const [second, two] = await invite('Come here now'); await two.getByRole('button', { name: 'Decline' }).click()
        const from = Date.now(), asked = await until(async () => (await ann.look()).dialogs.some((one) => /^Block/.test(one)), 14_000, 50), took = Date.now() - from
        await ann.button('Cancel').click({ timeout: 2000 }).catch(() => {})
        const over = await until(async () => !(await ann.page.getByTestId('invite').filter({ hasText: 'Come here now' }).count()), 15_000)
        return { there: asked && !early.length && over ? took > 3000 : null, seen: { first, second, early, took, over: Boolean(over) } }
      } finally { await ann.page.evaluate(() => localStorage.removeItem('slow leave')); await ann.reload() }
    },
  },
  B200: {
    words: 'Whoever looks for someone without a connection sees nothing at all, and has to type the name again once there is one',
    async run({ ann }, c) {
      // Someone whom nobody here has a chat with. Those who have one are found without a connection.
      if (!c.people.zara) await c.add('zara', ['desktop'])
      const page = ann.page, list = page.locator('.dialog .people')
      try {
        await ann.home(); ann.engine.line.set('cut'); await wait(1500)
        await ann.button('New chat').first().click(); await page.getByLabel('Find people').fill('Zara O')
        const said = await until(async () => (await list.innerText()).trim(), 25_000)
        ann.engine.line.set('good')
        const found = await until(async () => (await list.locator('.person', { hasText: '@zara' }).count()) > 0, 40_000)
        return { there: !/didn’t work/.test(said ?? '') || !found, seen: { said, found: Boolean(found) } }
      } finally { ann.engine.line.set('good'); await ann.tidy() }
    },
  },
  B201: {
    words: 'Whoever joins a group while a device waits for a slow answer to “who is in it?” can’t open what that device writes from then on',
    async run({ ann, ben, cleo }, c) {
      const line = ben.engine.line
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => error.message), [command, args])
      const say = (who, room, text) => ask(who, 'timeline.send', { room, text, mentions: [] })
      const many = async (room, letter) => {
        for (let k = 1; k <= 30; k++) await say(ann, room, letter + k)
        await until(async () => (await ask(ann, 'timeline.open', { room })).items?.some((one) => one.text === `${letter}30` && one.event), 30_000)
      }
      try {
        const room = await c.together(ann.owner, [ben.owner], 'Who is in it')
        await say(ben, room, 'hello'); await wait(3000)
        // Ben's device misses something, so it doesn't know who is in the group.
        line.set('nonews'); await many(room, 'a')
        line.late = { path: /\/members(\?|$)/, ms: 25_000 }; line.set('good')
        await until(async () => (await ben.rooms()).find((one) => one.id === room)?.preview?.content?.text === 'a30', 30_000)
        // It asks, and the answer takes long. Meanwhile Cleo joins, and that's in the next thing it misses.
        const first = say(ben, room, 'the first one'); await wait(1500)
        line.set('nonews')
        const joined = [await ask(ann, 'rooms.invite', { room, user: cleo.owner.user })]
        await until(async () => (await cleo.rooms()).some((one) => one.id === room && one.invited), 20_000)
        joined.push(await ask(cleo, 'rooms.accept', { room }))
        await many(room, 'b')
        line.set('good')
        await wait(27_000); line.late = null; await first
        await say(ben, room, 'the second one'); await wait(1000)
        await cleo.enter(room)
        const opened = await until(async () => (await cleo.messages()).some((one) => one.text === 'the second one'), 25_000)
        const shown = (await cleo.messages()).map((one) => one.text).slice(-6)
        return { there: opened ? false : /doesn’t have the key|around the time you were added/.test(shown.at(-1)) || null, seen: { joined: joined.map((one) => one?.room ? 'done' : one), shown } }
      } finally { line.late = null; line.set('good') }
    },
  },
  B202: {
    words: 'Messages that disappeared before anyone read them still count as unread in the list, until the chat is opened and nothing new is there',
    async run({ ann, ben }, c) {
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => error.message), [command, args])
      const room = await c.together(ann.owner, [ben.owner], 'Soon gone')
      const row = async () => (await ben.rooms()).find((one) => one.id === room)
      try {
        await ask(ann, 'timeline.send', { room, text: 'stays', mentions: [] }); await wait(1500)
        await ben.enter(room); await wait(1500); await ben.home()
        await ask(ann, 'rooms.change', { room, disappearing: 30 }); await wait(1500)
        const before = (await row()).unread
        for (const text of ['one', 'two']) await ask(ann, 'timeline.send', { room, text, mentions: [] })
        const came = await until(async () => (await row()).unread === 2, 20_000)
        // Ann's device is off when their time comes, so the server still has them.
        await wait(1500); await ann.engine.kill()
        const gone = await until(async () => (await row()).preview?.content?.text === 'stays', 60_000)
        await wait(3000)
        const { unread } = await row()
        return { there: before === 0 && came && gone ? unread > 0 : null, seen: { before, came: Boolean(came), gone: Boolean(gone), unread } }
      } finally { await ann.engine.up(); await ann.reload() }
    },
  },
  B203: {
    words: 'On a slow line, the name that someone types in their profile is replaced by the old one when the server answers',
    async run({ ann }) {
      const page = ann.page
      await page.addInitScript(() => {
        if (!localStorage.getItem('slow profile')) return
        const { set } = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(WebSocket.prototype), 'onmessage'), send = WebSocket.prototype.send
        const slow = new Set()
        WebSocket.prototype.send = function (text) { const { id, command } = JSON.parse(typeof text === 'string' ? text : '{}'); if (command === 'account.profile') slow.add(id); send.call(this, text) }
        Object.defineProperty(WebSocket.prototype, 'onmessage', { set(heard) { set.call(this, (event) => (typeof event.data === 'string' && slow.has(JSON.parse(event.data).id) ? setTimeout(() => { window.lateProfile = (window.lateProfile ?? 0) + 1; heard(event) }, 5000) : heard(event))) } })
      })
      try {
        await page.evaluate(() => localStorage.setItem('slow profile', '1')); await ann.reload(); await ann.home()
        await settings(ann); await wait(6000); await page.locator('.profile-row').click()
        const box = page.getByLabel('Name', { exact: true }), before = await page.evaluate(() => window.lateProfile ?? 0)
        await box.fill('Ann of the harbour'); await wait(1000)
        const typed = await box.inputValue(), early = await page.evaluate(() => window.lateProfile ?? 0)
        await until(async () => await page.evaluate(() => window.lateProfile ?? 0) > early, 15_000); await wait(500)
        const after = await box.inputValue()
        return { there: early === before && typed === 'Ann of the harbour' ? after !== typed : null, seen: { before, early, typed, after } }
      } finally { await page.evaluate(() => localStorage.removeItem('slow profile')); await ann.reload() }
    },
  },
  B239: {
    words: 'With Windows’ own colors for people who see badly the chat shows through a call, and a switch looks the same whether it’s on or off',
    async run({ ann, cleo }, c) {
      const room = await c.together(ann.owner, [cleo.owner], 'Few colors'), { page } = ann
      const ground = (what) => page.evaluate((what) => { const one = document.querySelector(what); return one && getComputedStyle(one).backgroundColor }, what)
      const clear = (color) => !color || color === 'transparent' || /, 0(\.\d+)?\)$/.test(color)
      try {
        await page.emulateMedia({ forcedColors: 'active' })
        await ann.enter(room); await ann.button('Voice call').first().click(); await page.locator('section.call').waitFor()
        const call = await ground('section.call'); await ann.button('Leave the call').first().click(); await wait(500)
        await settings(ann, 'Notifications')
        const one = page.getByRole('switch', { name: 'Show notifications' }), look = () => one.evaluate((one) => getComputedStyle(one.querySelector('.switch')).backgroundColor)
        const colors = new Set([await look()]); await one.click(); await wait(600); colors.add(await look()); await one.click(); await wait(600)
        const dialog = await ground('.dialog-body')
        return { there: clear(call) || clear(dialog) || colors.size < 2, seen: { call, dialog, colors: [...colors] } }
      } finally { await page.emulateMedia({ forcedColors: null }); await ann.tidy(); if ((await ann.look()).call) await ann.button('Leave the call').first().click().catch(() => {}) }
    },
  },
  B241: {
    words: 'Someone shares their screen right when a call begins, or while the connection breaks: nothing is shared, and they have to choose it again',
    async run({ ann, cleo }, c) {
      const wide = (g) => g.page.evaluate(() => [...document.querySelectorAll('.call video.contain')].some((video) => video.videoWidth > 0))
      for (const g of [ann, cleo]) await g.app.evaluate(({ session, desktopCapturer }) => session.defaultSession.setDisplayMediaRequestHandler((_, done) => desktopCapturer.getSources({ types: ['screen'] }).then(([screen]) => done({ video: screen }))))
      const room = await c.together(ann.owner, [cleo.owner], 'Shared at once'), seen = {}
      try {
        await ann.enter(room); await cleo.enter(room); await ann.button('Voice call').first().click()
        if (!(await until(async () => (await cleo.look()).incoming, 20_000))) return { there: null, seen: 'it didn’t ring' }
        // Pressed at the first moment at which the button is there.
        await cleo.page.evaluate(() => {
          const press = () => { const button = [...document.querySelectorAll('section.call button')].find((one) => one.getAttribute('aria-label') === 'Share your screen'); if (button && !button.disabled) return void button.click(); requestAnimationFrame(press) }
          press()
        })
        await cleo.button('Answer').click()
        seen.atOnce = Boolean(await until(() => wide(ann), 15_000))
        if (seen.atOnce) { await cleo.button('Stop sharing').click(); await until(async () => !(await wide(ann)), 10_000) }
        await until(async () => (await ann.look()).call === 'on', 10_000)
        // The connection ends with the message that says that a screen is coming.
        await ann.page.evaluate(() => {
          const send = WebSocket.prototype.send
          document.querySelector('section.call button[aria-label="Share your screen"]').addEventListener('click', () => {
            WebSocket.prototype.send = function (data) { if (!/\/rtc/.test(this.url)) return send.call(this, data); WebSocket.prototype.send = send; window.brokeIt = true; this.close() }
          }, { capture: true, once: true })
        })
        // Every track of the screen that there is, copies too: as long as one lives, the system says that the screen is seen.
        await ann.page.evaluate(() => {
          const all = (window.seenTracks = []), choose = navigator.mediaDevices.getDisplayMedia.bind(navigator.mediaDevices), clone = MediaStreamTrack.prototype.clone
          navigator.mediaDevices.getDisplayMedia = async (want) => { const stream = await choose(want); all.push(...stream.getTracks()); return stream }
          MediaStreamTrack.prototype.clone = function () { const copy = clone.call(this); if (all.includes(this)) all.push(copy); return copy }
        })
        await ann.button('Share your screen').click(); await wait(1500); seen.broke = await ann.page.evaluate(() => window.brokeIt === true)
        seen.afterBreak = Boolean(await until(() => wide(cleo), 60_000)); seen.toasts = (await ann.look()).toasts.map((one) => one.text)
        const living = () => ann.page.evaluate(() => window.seenTracks.filter((one) => one.readyState === 'live').length)
        seen.sharing = await living(); await ann.button('Stop sharing').click().catch(() => {}); await until(async () => !(await living()), 5000); seen.left = await living()
        return { there: seen.broke ? !seen.atOnce || !seen.afterBreak || seen.left > 0 : null, seen }
      } finally { for (const g of [ann, cleo]) if ((await g.look()).call) await g.button('Leave the call').first().click().catch(() => {}) }
    },
  },
  B242: {
    words: 'Someone is still choosing what to share when the call ends, and what they choose goes to the people of their next call',
    async run({ ann, ben, cleo, pair }, c) {
      const wide = (g) => g.page.evaluate(() => [...document.querySelectorAll('.call video.contain')].some((video) => video.videoWidth > 0))
      await ann.app.evaluate(({ session, desktopCapturer }) => session.defaultSession.setDisplayMediaRequestHandler((_, done) => desktopCapturer.getSources({ types: ['screen'] }).then(([screen]) => done({ video: screen }))))
      const room = await c.together(ann.owner, [cleo.owner], 'The first call')
      try {
        await ann.page.evaluate(() => {
          const was = navigator.mediaDevices.getDisplayMedia.bind(navigator.mediaDevices)
          window.asItWas = () => { navigator.mediaDevices.getDisplayMedia = was }
          navigator.mediaDevices.getDisplayMedia = async (want) => { const stream = await was(want); window.handed = stream.getTracks(); await new Promise((done) => { window.choose = done }); return stream }
        })
        await ann.enter(room); await ann.button('Voice call').first().click()
        if (!(await until(async () => (await cleo.look()).incoming, 20_000))) return { there: null, seen: 'it didn’t ring' }
        await cleo.button('Answer').click(); await until(async () => (await ann.look()).call === 'on', 20_000); await wait(1500)
        await ann.button('Share your screen').click()
        if (!(await until(() => ann.page.evaluate(() => Boolean(window.choose)), 5000))) return { there: null, seen: 'the picker didn’t open' }
        await ann.button('Leave the call').first().click(); await until(async () => !(await ann.look()).call, 10_000); await cleo.button('Leave the call').first().click({ timeout: 3000 }).catch(() => {})
        await ann.enter(pair); await ann.button('Voice call').first().click()
        if (!(await until(async () => (await ben.look()).incoming, 20_000))) return { there: null, seen: 'the second call didn’t ring' }
        await ben.button('Answer').first().click(); await until(async () => (await ann.look()).call === 'on', 20_000); await wait(1500)
        await ann.page.evaluate(() => window.choose())
        const shown = Boolean(await until(() => wide(ben), 6000)), shares = (await ann.button('Stop sharing').count()) > 0
        const ended = await ann.page.evaluate(() => window.handed.every((track) => track.readyState === 'ended'))
        return { there: shown || shares || !ended, seen: { shown, shares, ended } }
      } finally { await ann.page.evaluate(() => window.asItWas?.()); for (const g of [ann, ben, cleo]) if ((await g.look()).call) await g.button('Leave the call').first().click().catch(() => {}) }
    },
  },
  B243: {
    words: 'In an Arabic or Hebrew message with an English word the parts of the sentence stand in the wrong order, and the list of chats shows the end of a long one instead of its beginning',
    async run({ ann, cleo }, c) {
      const text = 'هل رأيت Nacre 2.0؟ نعم!', long = 'هذه رسالة طويلة جدا لا تتسع في سطر واحد من قائمة المحادثات، ولذلك يجب أن تظهر بدايتها هناك وليس نهايتها كما كان يحدث من قبل في التطبيق'
      const room = await c.together(ann.owner, [cleo.owner], 'From the right')
      // Where a letter of the text stands on the screen, in the last bubble or in the list.
      const at = (where, word) => ann.page.evaluate(([where, word]) => {
        const box = [...document.querySelectorAll(where)].at(-1), walk = document.createTreeWalker(box, NodeFilter.SHOW_TEXT)
        for (let node = walk.nextNode(); node; node = walk.nextNode()) {
          const from = node.data.indexOf(word); if (from < 0) continue
          const range = document.createRange(); range.setStart(node, from); range.setEnd(node, from + word.length)
          const { left, right } = range.getBoundingClientRect(), edge = box.getBoundingClientRect()
          return { left, right, shown: left >= edge.left - 1 && right <= edge.right + 1 }
        }
        return null
      }, [where, word])
      await ann.enter(room); await ann.field.fill(text)
      await ann.button('Send').click(); await until(() => at('.bubble .body', 'Nacre'), 8000); await wait(500)
      const first = await at('.bubble .body', 'هل'), middle = await at('.bubble .body', 'Nacre'), last = await at('.bubble .body', '!')
      await ann.field.fill(long); await ann.button('Send').click(); await until(() => at('.bubble .body', 'هذه'), 8000); await wait(800)
      const list = `.chat-row[aria-current] .preview`, begins = await at(list, 'هذه'), ends = await at(list, 'التطبيق')
      await ann.field.fill('Plain (English) words!'); await ann.button('Send').click(); await until(() => at('.bubble .body', 'Plain'), 8000)
      const plain = (await at('.bubble .body', 'Plain')).left < (await at('.bubble .body', '!')).left
      const right = first.left > middle.right - 1 && middle.left > last.right - 1
      return { there: !right || !begins?.shown || ends?.shown || !plain, seen: { right, begins, ends, plain } }
    },
  },
  B244: {
    words: 'A message that is written before its sender’s app knows of a new member stays closed for them, and says only that the device doesn’t have the key, as if something were broken',
    async run({ ann, ben, cleo }, c) {
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => ({ error: error.message })), [command, args])
      const room = await c.together(ann.owner, [ben.owner], 'Just added')
      try {
        await ask(ben, 'timeline.send', { room, text: 'before anybody new', mentions: [] }); await wait(1000)
        // Ben's app can send, but hears nothing new.
        ben.engine.line.set('nonews'); await wait(400)
        await ask(ann, 'rooms.invite', { room, user: cleo.owner.user })
        if (!(await until(async () => (await cleo.rooms())?.some((one) => one.id === room && one.invited), 20_000))) return { there: null, seen: 'no invitation came' }
        await ask(cleo, 'rooms.accept', { room }); const said = await ask(ben, 'timeline.send', { room, text: 'hello everyone', mentions: [] })
        await until(() => cleo.enter(room), 10_000)
        const words = () => cleo.page.evaluate(() => [...document.querySelectorAll('.bubble.quiet .body')].map((one) => one.textContent.trim()))
        const shown = await until(async () => { const all = await words(); return all.length && all }, 20_000)
        return { there: !shown ? null : !shown.some((one) => /around the time you were added/.test(one)), seen: { said, shown } }
      } finally { ben.engine.line.set('good') }
    },
  },
  B251: {
    words: '“Mark as read” on the chat that is open: from then on nothing new shows there, not even what the person writes',
    async run({ ann, ben, group }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Read from outside')
      await ben.enter(room); await ann.enter(group)
      for (let n = 1; n <= 20; n++) await ben.page.evaluate(([room, n]) => window.ear.run('timeline.send', { room, text: `note ${n}\n`.repeat(6), mentions: [] }), [room, n])
      if (!(await until(async () => (await ann.rooms())?.find((one) => one.id === room)?.unread >= 20, 30_000))) return { there: null, seen: (await ann.rooms())?.find((one) => one.id === room) }
      await ann.enter(room); await wait(1500)
      const count = async () => (await ann.rooms()).find((one) => one.id === room)?.unread
      // On a slow machine it opens at its end, and then everything counts as read.
      if (!(await count())) {
        await ann.page.locator('.timeline').hover(); await ann.page.mouse.wheel(0, -2500); await wait(800)
        await ben.page.evaluate((room) => window.ear.run('timeline.send', { room, text: 'one more', mentions: [] }), room); await until(count, 10_000)
      }
      const unread = await count()
      await ann.page.locator(`.chat-list [data-room="${room}"]`).click({ button: 'right' }); const entry = ann.page.locator('.menu').getByText('Mark as read')
      if (!(await entry.count())) return { there: null, seen: { unread, menu: await ann.page.locator('.menu').innerText() } }
      await entry.click(); await wait(1000)
      await ben.page.evaluate((room) => window.ear.run('timeline.send', { room, text: 'after the menu', mentions: [] }), room); await wait(3000)
      await ann.page.locator('.to-end').click({ timeout: 2000 }).catch(() => {}); await wait(1000)
      await ann.field.fill('my own after it'); await ann.button('Send').click()
      const has = (text) => ann.page.locator('.bubble', { hasText: text }).count()
      const [theirs, mine] = [await until(() => has('after the menu'), 8000), await until(() => has('my own after it'), 8000)]
      return { there: !theirs || !mine, seen: { unread, theirs: Boolean(theirs), mine: Boolean(mine) } }
    },
  },
  B252: {
    words: 'The microphone of a headset takes a moment, someone presses the button again, and a second recording goes on for ever',
    async run({ ann, pair }) {
      await ann.enter(pair)
      await ann.page.evaluate(() => {
        const was = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices); window.micAsItWas = () => { navigator.mediaDevices.getUserMedia = was }
        window.mics = []; navigator.mediaDevices.getUserMedia = async (want) => { await new Promise((done) => setTimeout(done, 1500)); const stream = await was(want); window.mics.push(...stream.getTracks()); return stream }
      })
      try {
        const mic = ann.button('Record a voice message'); await mic.click(); await wait(600); await mic.click(); await wait(2500)
        await ann.button('Throw away').click(); await wait(800)
        const seen = await ann.page.evaluate(() => ({ asked: window.mics.length, live: window.mics.filter((one) => one.readyState === 'live').length }))
        return { there: seen.asked ? seen.live > 0 : null, seen }
      } finally { await ann.page.evaluate(() => { window.micAsItWas(); window.mics.forEach((one) => one.stop()) }) }
    },
  },
  B253: {
    words: 'Someone in a call presses the phone or the camera above the same chat to get back to it, and the call ends for both',
    async run({ ann, ben, pair }) {
      const room = pair
      try {
        await ann.enter(room); await ann.button('Voice call').first().click()
        if (!(await until(async () => (await ben.look()).incoming, 20_000))) return { there: null, seen: 'it didn’t ring' }
        await ben.button('Answer').click(); if (!(await until(async () => (await ann.look()).call === 'on', 20_000))) return { there: null, seen: 'no call' }
        await wait(1000)
        // What the page asks for: each new start of a call is one, and it ends the last.
        await ann.page.evaluate(() => {
          const send = WebSocket.prototype.send; window.joins = 0; window.sendAsItWas = () => { WebSocket.prototype.send = send }
          WebSocket.prototype.send = function (data) { if (/\/engine/.test(this.url) && JSON.parse(data).command === 'calls.join') window.joins++; return send.call(this, data) }
        })
        const above = (name) => ann.page.locator('.conversation > header').getByRole('button', { name }).click(), seen = {}
        await ann.button('Make the call small').click(); await wait(500); await above('Voice call'); await wait(1500)
        seen.large = await ann.page.locator('section.call').count() > 0
        await ann.button('Make the call small').click().catch(() => {}); await wait(500); await above('Video call'); await wait(1500)
        seen.camera = await ann.button('Turn the camera off').count() > 0; seen.joins = await ann.page.evaluate(() => { window.sendAsItWas(); return window.joins })
        return { there: seen.joins > 0 || !seen.large || !seen.camera, seen }
      } finally { for (const g of [ann, ben]) if ((await g.look()).call) await g.button('Leave the call').first().click().catch(() => {}) }
    },
  },
  B254: {
    words: 'After a window has closed, what someone types next is lost, because the keyboard belongs to nothing',
    async run({ ann, pair }) {
      await ann.enter(pair); await ann.field.click()
      const focused = () => ann.page.evaluate(() => document.activeElement?.tagName), seen = {}
      await ann.page.evaluate(async () => {
        const canvas = Object.assign(document.createElement('canvas'), { width: 60, height: 40 }); canvas.getContext('2d').fillRect(0, 0, 30, 30)
        const blob = await new Promise((done) => canvas.toBlob(done)), data = new DataTransfer(); data.items.add(new File([blob], 'pasted.png', { type: 'image/png' }))
        document.activeElement.dispatchEvent(new ClipboardEvent('paste', { clipboardData: data, bubbles: true, cancelable: true }))
      })
      if (!(await until(() => ann.page.locator('dialog[open]').count(), 8000))) return { there: null, seen: 'no window for the picture' }
      await wait(400); await ann.page.keyboard.press('Enter'); await until(async () => !(await ann.page.locator('dialog[open]').count()), 10_000); await wait(400)
      seen.afterSending = await focused()
      await ann.button('Settings').click(); await ann.page.locator('dialog[open]').waitFor(); await wait(300); await ann.page.keyboard.press('Escape'); await until(async () => !(await ann.page.locator('dialog[open]').count()), 5000); await wait(300)
      seen.afterSettings = await ann.page.evaluate(() => document.activeElement?.getAttribute('aria-label') ?? document.activeElement?.tagName)
      return { there: seen.afterSending === 'BODY' || seen.afterSettings === 'BODY', seen }
    },
  },
  B255: {
    words: 'On a slow line someone hangs up and presses the phone again a few times: the other phone rings, says “Missed call”, and rings again',
    async run({ ann, ben, pair }) {
      const room = pair
      try {
        await ann.enter(room); await ann.button('Voice call').first().click()
        if (!(await until(async () => (await ben.look()).incoming, 20_000))) return { there: null, seen: 'it didn’t ring' }
        await ben.button('Answer').click(); if (!(await until(async () => (await ann.look()).call === 'on', 20_000))) return { there: null, seen: 'no call' }
        await wait(1000)
        // The goodbye takes 3 seconds, and what the page asks for is counted.
        await ann.page.evaluate(() => {
          const send = WebSocket.prototype.send; window.joins = 0; window.sendAsItWas = () => { WebSocket.prototype.send = send }
          WebSocket.prototype.send = function (data) {
            const { command } = /\/engine/.test(this.url) ? JSON.parse(data) : {}
            if (command === 'calls.join') window.joins++
            if (command === 'calls.leave') return void setTimeout(() => send.call(this, data), 3000)
            return send.call(this, data)
          }
        })
        await ann.button('Leave the call').first().click()
        for (let n = 0; n < 4; n++) { await wait(500); await ann.page.locator('.conversation > header').getByRole('button', { name: 'Voice call' }).click({ timeout: 1000 }).catch(() => {}) }
        await wait(6000); const joins = await ann.page.evaluate(() => { window.sendAsItWas(); return window.joins })
        return { there: joins ? joins > 1 : null, seen: { joins } }
      } finally { for (const g of [ann, ben]) { const now = await g.look(); if (now.incoming) await g.button('Decline').click().catch(() => {}); if (now.call) await g.button('Leave the call').first().click().catch(() => {}) } }
    },
  },
  B256: {
    words: 'Someone picks “Edit” while they speak a voice message: it goes out as an answer to their own message, and the change is gone',
    async run({ ann, pair }) {
      await ann.enter(pair); const text = `to be changed ${Date.now()}`
      await ann.field.fill(text); await ann.button('Send').click(); const bubble = ann.page.locator('.bubble', { hasText: text }); await bubble.waitFor(); await wait(1500)
      await ann.button('Record a voice message').click(); await until(() => ann.button('Send voice message').count(), 8000); await wait(1200)
      await bubble.click({ button: 'right' }); await ann.page.locator('.menu').getByText('Edit', { exact: true }).click(); await wait(300)
      await ann.button('Send voice message').click(); await wait(2500)
      const seen = await ann.page.evaluate(() => { const last = [...document.querySelectorAll('.bubble')].at(-1); return { voice: Boolean(last.querySelector('.sound')), quote: Boolean(last.querySelector('.quoted')), box: document.querySelector('.composer textarea')?.value ?? null } })
      await ann.page.keyboard.press('Escape')
      return { there: seen.voice ? seen.quote || seen.box !== text : null, seen }
    },
  },
  B257: {
    words: 'A phone comes back after a while and the app lock goes on: the account that it closed goes on in the background, and locking takes 3 seconds',
    async run({ cleo: g }) {
      const ask = (command, args = {}) => g.page.evaluate(([command, args]) => window.ear.run(command, args).then(() => 'done', (error) => error.message), [command, args])
      const held = () => readFileSync(g.engine.log, 'utf8').split('Something still holds the account').length - 1
      const before = held(), took = []
      await ask('app.set_passcode', { passcode: 'a passcode' })
      try {
        for (let n = 0; n < 8; n++) {
          await wait(1200); const from = Date.now()
          // The page asks for both at the same moment.
          await g.page.evaluate(() => Promise.allSettled([window.ear.run('app.wake', {}), window.ear.run('app.lock', {})])); took.push(Date.now() - from)
          await ask('app.unlock', { passcode: 'a passcode' })
        }
      } finally { await ask('app.set_passcode', { passcode: null, current: 'a passcode' }) }
      return { there: held() > before, seen: { held: held() - before, took } }
    },
  },
  B258: {
    words: 'The answer to a new chat gets lost and the line stays away for a while: a second tap makes a second chat with the same person',
    async run(_, c) {
      const [ann, ben] = [c.people.uma ?? await c.add('uma', ['phone']), c.people.vik ?? await c.add('vik', ['phone'])]
      const g = ann.gadgets[0], chats = () => g.rooms()
      const start = () => g.page.evaluate((user) => window.ear.run('rooms.start_chat', { user }).then((made) => made.room, (error) => ({ error: error.message })), ben.user)
      await g.page.evaluate((user) => window.ear.run('people.search', { query: user }).catch(() => {}), ben.user)
      // The server makes the chat, and then the line is gone.
      g.engine.line.set('unheard'); const lost = g.engine.line.counts.unheard ?? 0
      const first = start(); await until(async () => (g.engine.line.counts.unheard ?? 0) > lost, 10_000, 20); g.engine.line.set('cut')
      const said = await first; await wait(3000); g.engine.line.set('good')
      const second = await start(); await wait(6000)
      const list = await chats(), invites = (await ben.gadgets[0].rooms()).filter((one) => one.invited)
      return { there: said && invites.length ? list.length !== 1 || !list[0].direct || invites.length > 1 : null, seen: { said, second, chats: list.map(({ name, direct, contact }) => ({ name, direct, contact })), invites: invites.length } }
    },
  },
  B259: {
    words: 'Search in a group where someone who is blocked wrote the word often: it finds nothing, though others wrote it too',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], 'Words of the sea'), word = `harbour${Date.now()}`
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args), [command, args])
      const search = async () => ask(ann, 'timeline.search', { query: word })
      await ask(ben, 'timeline.send', { room, text: `${word} from Ben`, mentions: [] }); await until(async () => (await search()).results.length === 1, 20_000)
      // More than a search shows at once.
      await sayMany(cleo, room, word, 210)
      const full = await until(async () => { const now = await search(); return now.more && now }, 150_000, 1500); await wait(3000)
      const all = await search()
      await ask(ann, 'people.block', { user: cleo.owner.user, on: true })
      try {
        await wait(1500); const { results, more } = await search()
        return { there: full ? results.length !== 1 : null, seen: { full: full?.results.length, before: all.results.length, moreBefore: all.more, results: results.length, more } }
      } finally { await ask(ann, 'people.block', { user: cleo.owner.user, on: false }) }
    },
  },
  B260: {
    words: 'A drawing (SVG) or a scan (TIFF) arrives as a photo that no device shows, and can’t be saved',
    async run({ ann, ben, pair }) {
      await ben.enter(pair); await ann.enter(pair); const name = `logo ${Date.now()}.svg`
      await ann.page.locator('[data-testid="files"]').setInputFiles({ name, mimeType: 'image/svg+xml', buffer: Buffer.from('<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40"><rect width="40" height="40"/></svg>') })
      await ann.page.locator('dialog[open]').waitFor(); await wait(500); await ann.page.locator('dialog[open]').getByRole('button', { name: 'Send', exact: true }).click()
      const anyway = ann.button('Send anyway'); await until(async () => await anyway.count() || !(await ann.page.locator('dialog[open]').count()), 5000); if (await anyway.count()) await anyway.click()
      const last = () => ben.page.evaluate(() => { const one = [...document.querySelectorAll('.bubble')].at(-1); return { text: one?.innerText.replace(/\n/g, ''), picture: Boolean(one?.querySelector('.picture-button')) } })
      if (!(await until(async () => { const now = await last(); return now.picture || now.text?.includes(name) }, 15_000))) return { there: null, seen: await last() }
      await wait(1500); const seen = await last()
      return { there: seen.picture || !seen.text.includes(name), seen }
    },
  },
  B262: {
    words: 'Someone answers on a slow line, and the other one has hung up before they’re connected: they hear it ring for ever, alone in the call',
    async run({ ann, cleo }, c) {
      const { room } = await cleo.page.evaluate((user) => window.ear.run('rooms.start_chat', { user }), ann.owner.user)
      await until(async () => (await ann.rooms())?.find((one) => one.id === room), 15_000)
      if ((await ann.rooms()).find((one) => one.id === room)?.invited) await ann.page.evaluate((room) => window.ear.run('rooms.accept', { room }), room)
      await cleo.enter(room); await ann.enter(room)
      const slow = (ms) => ann.app.evaluate(({ session }, ms) => session.defaultSession.webRequest.onBeforeRequest(ms ? { urls: ['ws://*/rtc*', 'http://*/rtc*'] } : null, ms ? (_, go) => setTimeout(() => go({}), ms) : null), ms)
      try {
        await slow(5000); await cleo.button('Voice call').first().click()
        if (!(await until(async () => (await ann.look()).incoming, 20_000))) return { there: null, seen: 'it didn’t ring' }
        await ann.button('Answer').click(); await wait(2000)
        await cleo.button('Leave the call').first().click(); await wait(4000)
        const over = await until(async () => !(await ann.look()).call, 15_000)
        return { there: !over, seen: { over: Boolean(over), call: (await ann.look()).call } }
      } finally { await slow(0); for (const g of [ann, cleo]) if ((await g.look()).call) await g.button('Leave the call').first().click().catch(() => {}) }
    },
  },
  B263: {
    words: 'With app lock on, the app locks within a second after a long call, and whoever calls back after a break isn’t heard',
    async run({ ann, cleo }, c) {
      const room = await c.together(cleo.owner, [ann.owner], 'A long call')
      await ann.page.evaluate(() => window.ear.run('app.set_passcode', { passcode: '271828' }))
      const skip = (ms) => ann.page.evaluate((ms) => { const now = Date.now; Date.now = () => now() + ms }, ms)
      await settings(ann, 'App lock'); await ann.page.getByLabel('Lock after').selectOption('1'); await ann.home(); await ann.enter(room); await cleo.enter(room)
      try {
        await cleo.button('Voice call').first().click(); if (!(await until(async () => (await ann.look()).incoming, 20_000))) return { there: null, seen: 'it didn’t ring' }
        await ann.button('Answer').click(); if (!(await until(async () => (await ann.look()).call === 'on', 20_000))) return { there: null, seen: 'no call' }
        // A minute and a half goes by for the app, bit by bit.
        for (let n = 0; n < 12; n++) { await skip(7000); await wait(1100) }
        await ann.page.evaluate(() => document.querySelector('section.call button[aria-label="Leave the call"]').click())
        await wait(5000); const open = (await ann.look()).heading !== 'Locked.'
        // Without any of that it locks.
        for (let n = 0; n < 10; n++) { await skip(7000); await wait(1100) }
        const locks = await until(async () => (await ann.look()).heading === 'Locked.', 6000)
        return { there: !open || !locks, seen: { open, locks: Boolean(locks) } }
      } finally {
        if ((await ann.look()).heading === 'Locked.') { await ann.page.getByLabel('Passcode').fill('271828'); await ann.button('Unlock').click(); await until(async () => (await ann.look()).heading !== 'Locked.', 20_000) }
        await ann.page.evaluate(() => window.ear.run('app.set_passcode', { passcode: null, current: '271828' })); await ann.reload()
        if ((await cleo.look()).call) await cleo.button('Leave the call').first().click().catch(() => {})
      }
    },
  },
  B264: {
    words: 'After a break the same newest message is announced again and again, with sound, each time that some of the missed ones come',
    async run({ ann, ben }, c) {
      const room = await c.together(ben.owner, [ann.owner], 'After the tunnel'), other = await c.together(ben.owner, [ann.owner], 'Somewhere else')
      await settings(ann, 'Notifications')
      await ann.page.evaluate(() => { window.notes = []
        window.Notification = class { static permission = 'granted'; static requestPermission = async () => 'granted'; constructor(title, { body }) { Object.assign(this, { body, closed: false }); window.notes.push(this) } close() { this.closed = true } } })
      await wait(500); const one = ann.page.getByRole('switch').first(); if (await one.getAttribute('aria-checked') !== 'true') { await one.click(); await wait(800) }
      await ann.home(); await ann.enter(other); await ann.page.evaluate(() => { document.hasFocus = () => false }); ann.engine.line.set('cut')
      try {
        for (let n = 1; n <= 70; n++) await ben.page.evaluate(([room, n]) => window.ear.run('timeline.send', { room, text: `missed ${n}`, mentions: [] }), [room, n])
        ann.engine.line.set('good'); await ann.page.evaluate(() => dispatchEvent(new Event('online')))
        const all = await until(async () => (await ann.rooms())?.find((one) => one.id === room)?.unread >= 70, 60_000); await wait(3000)
        const notes = await ann.page.evaluate(() => window.notes.map((one) => one.body)), counts = {}
        for (const body of notes) counts[body] = (counts[body] ?? 0) + 1
        return { there: notes.length ? notes.length > 6 || Object.entries(counts).some(([body, count]) => body !== 'New message' && count > 1) : null, seen: { all: Boolean(all), counts } }
      } finally { ann.engine.line.set('good'); await ann.reload() }
    },
  },
  B268: {
    words: 'The answer to “Create account” gets lost, and the server says at the second press that there were too many tries: the third one says that the username is taken',
    async run(_, c) {
      const g = (await c.blank('lena')).gadgets[0], name = `twice${Date.now() % 100000}`, said = []
      const make = () => g.page.evaluate(([server, username]) => window.ear.run('account.register', { server, username, password: 'long enough 123', name: 'Lena' }).then(() => 'made', (error) => error.message), [g.engine.line.url, name])
      g.engine.line.set('unheard'); const lost = g.engine.line.counts.unheard ?? 0
      const first = make(); await until(async () => (g.engine.line.counts.unheard ?? 0) > lost, 10_000, 20); g.engine.line.set('cut'); said.push(await first)
      g.engine.line.set('busy'); said.push(await make()); g.engine.line.set('good'); said.push(await make())
      return { there: said[0] === 'made' ? null : /taken/.test(said[2]), seen: { said } }
    },
  },
  B269: {
    words: 'The clock of a computer is seven minutes late: it never shows that a contact wants to compare pictures',
    async run({ ann, ben, pair }) {
      const late = async (seconds) => { await ben.engine.kill(); ben.engine.clock(seconds); await ben.engine.up(); await ben.reload(); await until(async () => (await ben.look()).heading === 'home', 60_000) }
      try {
        await late(-420)
        await ben.enter(pair); await ann.enter(pair); await wait(1500)
        await ann.page.evaluate((user) => window.ear.run('trust.verify', { user }), ben.owner.user)
        const asked = await until(() => ben.button('Start').count(), 15_000)
        return { there: !asked, seen: { asked: Boolean(asked) } }
      } finally { await late(0); for (const g of [ann, ben]) { await g.page.keyboard.press('Escape'); await g.tidy().catch(() => {}) } }
    },
  },
  B270: {
    words: 'The line breaks right after the server took the password at a sign-in: each further press leaves another unknown device on the account',
    async run({ cleo }, c) {
      const g = (await c.blank('mei')).gadgets[0]
      const sign = () => g.page.evaluate(([server, username, password]) => window.ear.run('account.login', { server, username, password }).then(() => 'in', (error) => error.message), [g.engine.line.url, cleo.owner.user.slice(1).split(':')[0], cleo.owner.password ?? PASSWORD])
      const devices = async () => (await cleo.page.evaluate(() => window.ear.run('trust.devices'))).devices.length, before = await devices()
      const said = []
      try {
        for (let n = 0; n < 2 && !said.includes('in'); n++) {
          g.engine.line.heard = (request) => { if (/\/login(\?|$)/.test(request.url) && request.method === 'POST') g.engine.line.set('cut') }
          said.push(await sign()); g.engine.line.heard = undefined
          // Once more while the line is still away, and then it's back.
          said.push(await sign()); g.engine.line.set('good')
        }
        if (!said.includes('in')) said.push(await sign())
        await wait(3000); const now = await devices()
        return { there: said[0] !== 'in' && said.includes('in') ? now !== before + 1 : null, seen: { said, before, now } }
      } finally { await g.page.evaluate(() => window.ear.run('account.logout')).catch(() => {}) }
    },
  },
  B271: {
    words: 'Someone wants to compare pictures with a person who has just added a second device: that one never asks, or says that the check was stopped once the first one goes on with it',
    async run({ ann }, c) {
      const kofi = c.people.kofi ?? await c.add('kofi', ['phone', 'desktop']), [one, two] = kofi.gadgets
      const room = await c.together(ann.owner, [kofi]); await wait(3000)
      await ann.page.evaluate((user) => window.ear.run('trust.verify', { user }), kofi.user)
      const start = (g) => g.button('Start')
      if (!(await until(async () => await start(one).count() && await start(two).count(), 20_000))) return { there: true, seen: { room, one: await start(one).count(), two: await start(two).count() } }
      await wait(500); await start(one).click(); await wait(4000)
      const seen = { other: await two.page.evaluate(() => [...document.querySelectorAll('dialog[open]')].map((dialog) => dialog.innerText.slice(0, 200))) }
      for (const g of [ann, one, two]) for (let n = 0; n < 3 && await g.page.locator('dialog[open]').count(); n++) { await g.page.keyboard.press('Escape'); await wait(400) }
      return { there: seen.other.some((words) => /stopped/.test(words)), seen }
    },
  },
  B274: {
    words: '“Mark as read” on another chat: the one on the screen no longer comes first at the server, and after a break most of what was loaded in it is gone',
    async run({ ann, ben, pair }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Looked at'), send = (room, text) => ben.page.evaluate(([room, text]) => window.ear.run('timeline.send', { room, text, mentions: [] }), [room, text])
      await ann.enter(room)
      for (let n = 1; n <= 40; n++) await send(room, `line ${n}`)
      if (!(await until(async () => (await ann.messages()).some((one) => one.text === 'line 40'), 30_000))) return { there: null, seen: 'the messages didn’t come' }
      await send(pair, 'look here'); await until(async () => (await ann.rooms()).find((one) => one.id === pair)?.unread, 15_000)
      await ann.page.locator(`.chat-list [data-room="${pair}"]`).click({ button: 'right' }); await ann.page.locator('.menu').getByText('Mark as read').click(); await wait(2500)
      const loaded = () => ann.page.evaluate((room) => window.ear.run('timeline.need', { room }).catch(() => {}).then(() => document.querySelectorAll('.message').length), room)
      await ann.page.locator('.timeline').hover(); await ann.page.mouse.wheel(0, -900); await wait(1200)
      const before = await loaded(), drops = await ann.page.evaluate(() => { window.fewest = 1e9; window.watching = setInterval(() => (window.fewest = Math.min(window.fewest, document.querySelectorAll('.message').length)), 5); return true })
      ann.engine.line.set('cut'); for (let n = 1; n <= 6; n++) await send(room, `while away ${n}`)
      await wait(1500); ann.engine.line.set('good')
      await until(async () => (await ann.page.locator('.chat-list').innerText()).includes('while away 6'), 40_000); await wait(3000)
      const fewest = await ann.page.evaluate(() => { clearInterval(window.watching); return window.fewest })
      return { there: before > 20 && drops ? fewest < before - 5 : null, seen: { before, fewest } }
    },
  },
  B276: {
    words: 'One own message couldn’t be sent and stays at the end: what the others write then is never marked as read, though the chat is open',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'One that failed'); await ann.enter(room)
      ann.engine.line.set('toolarge'); await ann.field.fill('this one is refused'); await ann.button('Send').click()
      const failed = await until(() => ann.page.getByLabel('Not sent').count(), 20_000); ann.engine.line.set('good')
      if (!failed) return { there: null, seen: 'nothing failed' }
      await ann.page.bringToFront()
      for (const text of ['one', 'two', 'three']) { await ben.page.evaluate(([room, text]) => window.ear.run('timeline.send', { room, text, mentions: [] }), [room, text]); await wait(300) }
      await until(async () => (await ann.messages()).some((one) => one.text === 'three'), 15_000); await wait(4000)
      const unread = (await ann.rooms()).find((one) => one.id === room)?.unread
      return { there: unread > 0, seen: { unread } }
    },
  },
  B277: {
    words: 'Someone answers a call while nine files are being sent: the rest is neither sent nor kept, and nothing says so',
    async run({ ann, ben, pair }) {
      await ann.enter(pair)
      const made = Array.from({ length: 9 }, (_, n) => ({ name: `during-${n}.txt`, mimeType: 'text/plain', buffer: Buffer.from(`file ${n} ${Date.now()} `.repeat(200)) }))
      await ben.enter(pair)
      // Each file takes a moment.
      await ann.page.evaluate(() => { const { send } = WebSocket.prototype; window.sendAsItWas = () => { WebSocket.prototype.send = send }; WebSocket.prototype.send = function (text) { typeof text === 'string' && text.includes('timeline.send_file') ? setTimeout(() => send.call(this, text), 1500) : send.call(this, text) } })
      try {
        await ann.page.getByTestId('files').setInputFiles(made); await ann.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click()
        await ben.button('Voice call').click(); const call = ann.page.getByTestId('incoming')
        if (!(await until(() => call.count(), 15_000, 50))) return { there: null, seen: 'no call' }
        const going = await ann.page.locator('dialog[open]:not(.incoming)').count()
        await call.getByRole('button', { name: 'Answer', exact: true }).first().click()
        await wait(1500); const closed = going && !(await ann.page.locator('dialog[open]:not(.incoming)').count())
        await wait(10_000); await ben.button('Leave the call').first().click(); await wait(6000)
        const came = new Set((await ben.messages()).map((one) => one.file).filter((name) => name?.includes('during-'))).size
        return { there: closed ? came < 9 : null, seen: { came, going } }
      } finally { await ann.page.evaluate(() => window.sendAsItWas()) }
    },
  },
  B278: {
    words: 'A tap on the quote of a message that isn’t shown any more, like one from a blocked person, loads the whole chat back to its beginning',
    async run({ ann, ben, cleo, group }) {
      const run = (g, command, args) => g.page.evaluate(([command, args]) => window.ear.run(command, args), [command, args]), text = `from cleo ${Date.now()}`
      await ann.enter(group); await ben.enter(group); await run(cleo, 'timeline.open', { room: group }); await run(cleo, 'timeline.send', { room: group, text, mentions: [] })
      const event = await until(async () => (await ben.messages()).find((one) => one.text === text)?.event, 15_000)
      await run(ben, 'timeline.send', { room: group, text: 'an answer to cleo', reply_to: event, mentions: [] })
      const quote = ann.page.locator('.message', { hasText: 'an answer to cleo' }).last().locator('.quoted')
      if (!(await until(() => quote.count(), 15_000))) return { there: null, seen: { event } }
      await run(ann, 'people.block', { user: cleo.owner.user, on: true })
      try {
        await until(async () => !(await ann.page.locator('.message', { hasText: text }).filter({ hasNotText: 'an answer' }).count()), 10_000); await wait(500)
        await quote.click(); const said = await until(async () => (await ann.look()).toasts.map((one) => one.text).find((text) => /isn’t shown/.test(text)), 3000)
        return { there: !said, seen: { said } }
      } finally { await run(ann, 'people.block', { user: cleo.owner.user, on: false }); await wait(1000) }
    },
  },
  B279: {
    words: '“Mark as unread”, and then opened right away: the chat stands there as unread again a moment later',
    async run({ ann, pair }) {
      await ann.home()
      const [marked] = await ann.page.evaluate(async (room) => {
        const { run } = window.ear; await run('timeline.open', { room }); await run('timeline.read', { room, quietly: false }); await new Promise((next) => setTimeout(next, 2500))
        await run('rooms.mark_unread', { room, on: true }); await run('timeline.read', { room, quietly: false }); await new Promise((next) => setTimeout(next, 4000))
        return [(await run('rooms.list')).rooms.find((one) => one.id === room)?.marked_unread]
      }, pair)
      // On a slow line the server hasn't even answered to the first one.
      ann.engine.line.set('slow')
      const slowly = await ann.page.evaluate(async (room) => {
        const { run } = window.ear, first = run('rooms.mark_unread', { room, on: true }); await new Promise((next) => setTimeout(next, 100))
        await run('timeline.read', { room, quietly: false }); await first; await new Promise((next) => setTimeout(next, 6000))
        return (await run('rooms.list')).rooms.find((one) => one.id === room)?.marked_unread
      }, pair)
      ann.engine.line.set('good')
      if (marked || slowly) await ann.page.evaluate((room) => window.ear.run('rooms.mark_unread', { room, on: false }), pair)
      return { there: marked || slowly, seen: { marked, slowly } }
    },
  },
  B280: {
    words: 'Someone changes a long message, looks into another chat for a moment, and what they changed is gone',
    async run({ ann, pair, group }) {
      await ann.enter(pair); await ann.field.fill('the first words'); await ann.button('Send').click(); await until(async () => (await ann.messages()).some((one) => one.text === 'the first words' && one.event), 10_000)
      const edit = async () => { await ann.page.locator('.bubble', { hasText: 'the first words' }).last().click({ button: 'right' }); await ann.page.locator('.menu').getByText('Edit').click(); await wait(300) }
      await edit(); await ann.field.fill('the first words, and very many more'); await wait(300)
      await ann.page.locator(`.chat-list [data-room="${group}"]`).click(); await wait(800); await ann.page.locator(`.chat-list [data-room="${pair}"]`).click(); await wait(1000)
      await edit(); const now = await ann.field.inputValue()
      await ann.page.keyboard.press('Escape'); await wait(300)
      return { there: !now.includes('many more'), seen: { now } }
    },
  },
  B281: {
    words: 'Escape at a question in the settings closes the settings too, and so does closing the system’s window for picking a picture',
    async run({ ann }) {
      const open = () => ann.page.locator('dialog[open]').count(), seen = {}
      await ann.button('Settings').click(); await ann.page.locator('dialog[open]').waitFor(); await wait(400)
      await ann.page.locator('dialog[open]').getByText('Sign out', { exact: true }).last().click(); await until(async () => (await open()) === 2, 3000); seen.asked = await open()
      await ann.page.keyboard.press('Escape'); await wait(600); seen.afterEscape = await open()
      if (!seen.afterEscape) { await ann.button('Settings').click(); await ann.page.locator('dialog[open]').waitFor() }
      seen.input = await ann.page.evaluate(() => { const [one] = document.querySelectorAll('dialog[open] input'); const input = one ?? document.querySelector('dialog[open] .dialog-body'); return Boolean(input?.dispatchEvent(new Event('cancel', { bubbles: true }))) }); await wait(500)
      seen.afterPicker = await open(); await ann.tidy()
      return { there: seen.asked === 2 ? !seen.afterEscape || !seen.afterPicker : null, seen }
    },
  },
  B283: {
    words: 'Half a message is written in a chat: after a new start the list no longer says “Draft”',
    async run({ ann, pair, group }) {
      await ann.enter(pair); await ann.field.fill('half a sentence'); await ann.enter(group); await wait(1500)
      const says = async () => (await ann.page.locator(`.chat-list [data-room="${pair}"]`).innerText()).includes('half a sentence')
      const before = await says(); await ann.reload(); await until(async () => (await ann.look()).heading === 'home', 30_000)
      const after = await until(says, 6000); await ann.enter(pair); await ann.field.fill('')
      return { there: before ? !after : null, seen: { before, after: Boolean(after) } }
    },
  },
  B284: {
    words: 'Someone writes and leaves the chat right away: they can’t be blocked, and nothing shows their address',
    async run({ ann }, c) {
      // Nobody who has a chat with her already.
      const eve = c.people.gus ?? await c.add('gus', ['phone'])
      const room = await c.together(eve, [ann.owner]); await eve.gadgets[0].page.evaluate((room) => window.ear.run('timeline.send', { room, text: 'something nasty', mentions: [] }), room); await wait(1500)
      await eve.gadgets[0].page.evaluate((room) => window.ear.run('rooms.leave', { room }), room); await wait(3000)
      await ann.enter(room); await ann.button('Chat details').click(); await wait(1500)
      const words = await ann.page.locator('.details').innerText(); await ann.button('Close details').click()
      return { there: !/Block /.test(words) || !words.includes(eve.user), seen: { words: words.replace(/\n+/g, ' | ').slice(0, 300) } }
    },
  },
  B285: {
    words: '“New chat” with someone who is blocked: they get an invitation to a chat in which nobody can write',
    async run({ ann, cleo }) {
      const user = cleo.owner.user, run = (command, args) => ann.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => error.message), [command, args])
      await run('people.block', { user, on: true }); await wait(1500)
      try {
        const said = await run('rooms.start_chat', { user })
        return { there: !/blocked/.test(String(said)), seen: { said } }
      } finally { await run('people.block', { user, on: false }); await wait(1000) }
    },
  },
  B286: {
    words: 'On a Mac the menu for someone in a group opens in the corner of the window, far from the person',
    async run({ ann, group }) {
      await ann.enter(group); await ann.button('Chat details').click(); await wait(1200)
      // A click gives the focus to nobody there.
      await ann.page.evaluate(() => { window.unfocused = (event) => event.preventDefault(); addEventListener('mousedown', window.unfocused, true) })
      const row = ann.page.locator('.details .person', { hasNotText: ann.owner.user }).first(), at = await row.boundingBox(); await row.click(); await wait(400)
      const menu = await ann.page.locator('.menu').boundingBox(); await ann.page.evaluate(() => removeEventListener('mousedown', window.unfocused, true))
      await ann.page.keyboard.press('Escape'); await wait(200); await ann.button('Close details').click().catch(() => {})
      return { there: Math.abs(menu.y - (at.y + at.height)) > 60, seen: { row: at.y + at.height, menu: menu.y } }
    },
  },
  B287: {
    words: 'On a slow line someone renames a group, closes the window and opens it again: the first answer closes it, and the new name is lost',
    async run({ ann, group }) {
      await ann.enter(group); await ann.button('Chat details').click(); await wait(1200)
      const field = () => ann.page.locator('dialog[open] input'), was = (await ann.look()).title
      try {
        await ann.button('Rename').click(); await field().fill(`${was}!`); ann.engine.line.set('hang')
        await ann.page.locator('dialog[open]').getByRole('button', { name: 'Save' }).click(); await wait(300); await ann.page.keyboard.press('Escape'); await wait(400)
        await ann.button('Rename').click(); await field().fill('something else entirely'); ann.engine.line.set('cut'); await wait(300); ann.engine.line.set('good')
        await wait(9000)
        return { there: !(await field().count()), seen: { open: await field().count(), toasts: (await ann.look()).toasts.map((one) => one.text) } }
      } finally { ann.engine.line.set('good'); await ann.page.keyboard.press('Escape'); await wait(300); await ann.button('Close details').click().catch(() => {}); await ann.page.evaluate(([room, name]) => window.ear.run('rooms.change', { room, name }), [group, was]).catch(() => {}) }
    },
  },
  B288: {
    words: 'Enter in the search, and then Escape before anything was found: the first chat of the list opens by itself',
    async run({ ann }) {
      await ann.home(); const before = (await ann.look()).room
      const field = ann.page.locator('.chat-list input[type=search]'); await field.click(); await field.pressSequentially('zzqqxx', { delay: 5 })
      await ann.page.keyboard.press('Enter'); await ann.page.keyboard.press('Escape'); await wait(1500)
      const now = (await ann.look()).room
      return { there: Boolean(now) && now !== before, seen: { before, now } }
    },
  },
  B289: {
    words: 'Whoever leaves a group reads “You’re no longer in …”, as if someone had taken them out',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Left by choice'); await ann.enter(room); await ann.button('Chat details').click(); await wait(1000)
      await ann.page.locator('.details').getByText('Leave group').click(); await ann.page.locator('dialog[open]').getByRole('button', { name: 'Leave', exact: true }).click()
      const said = await until(async () => (await ann.look()).toasts.map((one) => one.text).find((text) => /no longer/.test(text)), 5000)
      return { there: Boolean(said), seen: { said } }
    },
  },
  B290: {
    words: 'Alt and an arrow key in the settings open another chat behind them',
    async run({ ann, pair, group }) {
      await ann.enter(group); await ann.enter(pair); await ann.button('Settings').click(); await ann.page.locator('dialog[open]').waitFor(); await wait(400)
      const seen = [], at = () => ann.page.evaluate(() => document.querySelector('.chat-list [aria-current=true], .chat-list [aria-current]')?.dataset.room ?? document.querySelector('.chat-list .open, .chat-list [data-open=true]')?.dataset.room)
      seen.push(await at()); await ann.page.keyboard.press('Alt+ArrowDown'); await wait(400); seen.push(await at()); await ann.page.keyboard.press('Alt+ArrowUp'); await wait(100); await ann.page.keyboard.press('Alt+ArrowUp'); await wait(400); seen.push(await at())
      await ann.tidy()
      return { there: seen[0] ? new Set(seen).size > 1 : null, seen }
    },
  },
  B292: {
    words: 'The answer to a message gets lost on the way, and its writer changes the message: nobody else sees the new words, nor any later change',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Lost answers'), run = (command, args) => ann.page.evaluate(([command, args]) => window.ear.run(command, args), [command, args])
      await ann.enter(room); await ben.enter(room); await wait(1500)
      // The keys are there already.
      await run('timeline.send', { room, text: 'before', mentions: [] }); await until(async () => (await ben.messages()).some((one) => one.text === 'before'), 15_000)
      const { line } = ann.engine
      line.set('halfway'); const lost = line.counts.unheard ?? 0
      await ann.field.fill('see you at eight'); await ann.page.keyboard.press('Enter')
      const arrived = await until(async () => (line.counts.unheard ?? 0) > lost && (await ben.messages()).some((one) => one.text === 'see you at eight'), 20_000)
      // The next try gets its answer, and only then the news come again.
      line.set('nonews')
      const event = await until(async () => (await ann.messages()).find((one) => one.text === 'see you at eight')?.event, 60_000)
      if (!arrived || !event) { line.set('good'); return { there: null, seen: { arrived: Boolean(arrived), event } } }
      await run('timeline.edit', { room, event, text: 'see you at nine', mentions: [] }); await wait(1500); line.set('good')
      const first = await until(async () => (await ben.messages()).some((one) => one.text === 'see you at nine'), 15_000)
      await wait(3000); await run('timeline.edit', { room, event, text: 'see you at ten', mentions: [] })
      const second = await until(async () => (await ben.messages()).some((one) => one.text === 'see you at ten'), 15_000)
      const own = (await ann.messages()).find((one) => one.event === event)?.text
      return { there: !first || !second || own !== 'see you at ten', seen: { first: Boolean(first), second: Boolean(second), own } }
    },
  },
  B293: {
    words: 'Two messages couldn’t be sent, and “Try again” is pressed on one: the list of chats says “sending” for the other one until the next start, and shows nothing newer',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Two that failed'); await ann.enter(room)
      ann.engine.line.set('toolarge')
      for (const text of ['the first one', 'the second one']) { await ann.field.fill(text); await ann.button('Send').click(); await wait(500) }
      const failed = await until(async () => (await ann.page.getByLabel('Not sent').count()) >= 2, 20_000); ann.engine.line.set('good')
      if (!failed) return { there: null, seen: 'they didn’t fail' }
      const items = await ann.page.evaluate((room) => window.ear.run('timeline.open', { room }).then(({ items }) => items.filter((one) => one.state === 'failed').map((one) => ({ transaction: one.transaction, text: one.text }))), room)
      await ann.page.evaluate(([room, transaction]) => window.ear.run('timeline.retry', { room, transaction }), [room, items[0].transaction]); await wait(4000)
      await ben.page.evaluate((room) => window.ear.run('timeline.send', { room, text: 'and mine is newer', mentions: [] }), room)
      const row = () => ann.page.locator(`.chat-list [data-room="${room}"]`).innerText()
      const newer = await until(async () => (await row()).includes('and mine is newer'), 10_000)
      return { there: !newer, seen: { items, row: await row() } }
    },
  },
  B299: {
    words: 'Someone hangs up while a call is being repaired and calls someone else: the first call comes back behind it, and everyone there hears them',
    async run({ ann, ben, cleo, pair }, c) {
      const room = await c.together(ann.owner, [cleo.owner], 'Repaired too late'), media = await lines(ann)
      const page = await tamper(ann, { 'calls.ticket': { hold: true } })
      try {
        await ann.enter(room); await ann.button('Voice call').first().click(); await cleo.button('Answer').first().click({ timeout: 30_000 })
        await ann.page.locator('section.call[data-status=on]').waitFor({ timeout: 40_000 })
        await c.world.restartMedia()
        if (!(await until(() => page.held(), 90_000))) return { there: null, seen: 'the call didn’t break' }
        await ann.button('Leave the call').first().click(); await wait(500)
        await ann.enter(pair); await ann.button('Voice call').first().click(); await ben.button('Answer').first().click({ timeout: 30_000 })
        await ann.page.locator('section.call[data-status=on]').waitFor({ timeout: 40_000 })
        await page.honest(); await wait(6000)
        const during = await media.open(); await ann.button('Leave the call').first().click(); await wait(3000)
        return { there: during !== 1 || (await media.open()) > 0, seen: { during, after: await media.open() } }
      } finally { await page.honest(); await media.back(); for (const g of [ann, ben, cleo]) if ((await g.look()).call) await g.button('Leave the call').first().click().catch(() => {}) }
    },
  },
  B300: {
    words: 'Someone hangs up while a call still tries to connect: the device goes into the call a moment later, and nothing shows it',
    async run({ ann, ben, pair }) {
      const media = await lines(ann)
      try {
        // LiveKit tries a second address by itself.
        await ann.enter(pair); await media.fail(1); await ann.button('Voice call').first().click()
        const tried = await until(() => ann.page.evaluate(() => window.media.length), 15_000, 20)
        let hung = false
        for (let n = 0; n < 60 && !hung; n++) {
          if (await ann.page.evaluate(() => window.media.at(-1).readyState === 3)) { await ann.button('Leave the call').first().click(); hung = true } else await wait(50)
        }
        const before = await ann.page.evaluate(() => window.media.length); await wait(6000)
        return { there: tried && hung ? (await media.open()) > 0 : null, seen: { hung, before, now: await ann.page.evaluate(() => window.media.map((one) => one.readyState)) } }
      } finally { await media.back(); if ((await ann.look()).call) await ann.button('Leave the call').first().click().catch(() => {}); await until(async () => !(await ben.look()).incoming, 10_000) }
    },
  },
  B301: {
    words: 'The server ends the sign-in in the middle of a call: the call goes on over “Sign in again”, with the microphone on, and never ends',
    async run({ ann, ben, pair }) {
      const media = await lines(ann), page = await tamper(ann, {})
      try {
        await ann.enter(pair); await ann.button('Voice call').first().click(); await ben.button('Answer').first().click({ timeout: 30_000 })
        await ann.page.locator('section.call[data-status=on]').waitFor({ timeout: 40_000 })
        const state = await ann.page.evaluate(() => window.ear.run('app.state')); await page.say('app.state', { ...state, phase: 'needs_password' })
        const over = await until(async () => !(await media.open()) && !(await ann.page.locator('section.call').count()), 8000)
        return { there: !over, seen: { open: await media.open() } }
      } finally { await page.honest(); await media.back(); await ann.page.evaluate(() => window.ear.run('calls.leave')); await ann.reload(); await until(async () => (await ann.look()).heading === 'home', 20_000); if ((await ben.look()).call) await ben.button('Leave the call').first().click().catch(() => {}) }
    },
  },
  B302: {
    words: 'A computer goes to sleep in the middle of a call and wakes up hours later: the call ends, and the chats stay open although app lock is on',
    async run({ ann, ben, pair }) {
      const passcode = (args) => ann.page.evaluate((args) => window.ear.run('app.set_passcode', args), args)
      await passcode({ passcode: '271828' })
      try {
        await ann.enter(pair); await ann.button('Voice call').first().click(); await ben.button('Answer').first().click({ timeout: 30_000 })
        await ann.page.locator('section.call[data-status=on]').waitFor({ timeout: 40_000 }); await wait(2500)
        await ann.page.evaluate(() => { const { now } = Date; Date.now = () => now() + 5 * 3600_000; window.timeAsItWas = () => { Date.now = now } })
        await wait(4000); const during = (await ann.look()).heading
        // The call can be over by itself then (decision 559).
        await ann.button('Leave the call').first().click({ timeout: 4000 }).catch(() => {})
        const locks = await until(async () => (await ann.look()).heading === 'Locked.', 8000)
        return { there: !locks, seen: { during, locks: Boolean(locks) } }
      } finally {
        await ann.page.evaluate(() => window.timeAsItWas?.())
        if ((await ann.look()).heading === 'Locked.') { await ann.page.getByLabel('Passcode').fill('271828'); await ann.button('Unlock').click(); await until(async () => (await ann.look()).heading !== 'Locked.', 20_000) }
        await passcode({ passcode: null, current: '271828' }); await ann.home(); if ((await ben.look()).call) await ben.button('Leave the call').first().click().catch(() => {})
      }
    },
  },
  B303: {
    words: 'A call can’t ring, because the line breaks at that moment: it stands at “Ringing…” for ever, although nothing rings anywhere',
    async run({ ann, ben, pair }) {
      // As if someone still stood in the call whose app was closed.
      const page = await tamper(ann, { 'calls.join': { with: { started: false, ring: null } }, 'calls.ring': { error: { code: 'offline', message: 'The server can’t be reached.' } } })
      try {
        await ann.enter(pair); await ann.button('Voice call').first().click()
        await ann.page.locator('section.call[data-status=waiting]').waitFor({ timeout: 30_000 })
        const over = await until(async () => !(await ann.look()).call, 65_000)
        return { there: !over, seen: { over: Boolean(over), toasts: (await ann.look()).toasts.map((one) => one.text) } }
      } finally { await page.honest(); if ((await ann.look()).call) await ann.button('Leave the call').first().click().catch(() => {}); await until(async () => !(await ben.look()).incoming, 10_000) }
    },
  },
  B304: {
    words: 'Someone calls, hangs up and calls again: word of the first hang-up comes late and ends the second call, just when it’s answered',
    async run({ ann, ben, pair }) {
      const page = await tamper(ben, {})
      try {
        await ann.enter(pair); await ann.button('Voice call').first().click(); await ben.button('Answer').first().click({ timeout: 30_000 })
        await until(async () => (await ben.look()).call, 5000, 20)
        // The call in Ben's hand has nobody else in it yet.
        for (let n = 0; n < 4; n++) { await page.say('calls.declined', { room: pair, event: '$anearlierring', by: ann.owner.user }); await wait(100) }
        const on = await until(async () => (await ben.look()).call === 'on', 20_000)
        return { there: !on, seen: { on: Boolean(on), toasts: (await ben.look()).toasts.map((one) => one.text) } }
      } finally { await page.honest(); for (const g of [ann, ben]) if ((await g.look()).call) await g.button('Leave the call').first().click().catch(() => {}) }
    },
  },
  B305: {
    words: '“Decline” does nothing for the caller when the chat’s own note about the call isn’t there yet',
    async run({ ann, ben, pair }) {
      try {
        await ann.page.evaluate(() => { const { event } = window.ear; window.declined = []; window.ear.event = (name, data) => { if (name === 'calls.declined') window.declined.push(data); event(name, data) }; window.deaf = () => { window.ear.event = event } })
        const said = await ben.page.evaluate((room) => window.ear.run('calls.decline', { room, event: '$notherefirsttimeever0000000000000000000000' }).then(() => 'done', (error) => error.message), pair)
        const heard = await until(() => ann.page.evaluate(() => window.declined.length), 8000)
        return { there: !heard, seen: { said, heard } }
      } finally { await ann.page.evaluate(() => window.deaf()) }
    },
  },
  B306: {
    words: 'Someone hangs up while the camera is still being opened: its light goes on and stays on for a quarter of a minute',
    async run({ ann, ben, pair }) {
      const { page } = ann
      await page.evaluate(() => {
        const was = navigator.mediaDevices.getUserMedia; window.took = []; window.asked = 0; window.cameraAsItWas = () => { navigator.mediaDevices.getUserMedia = was }
        navigator.mediaDevices.getUserMedia = async (want) => { if (want.video) { window.asked++; await new Promise((next) => setTimeout(next, 3000)) } const stream = await was.call(navigator.mediaDevices, want); if (want.video) window.took.push(...stream.getVideoTracks()); return stream }
      })
      try {
        await ann.enter(pair); await ann.button('Video call').first().click()
        if (!(await until(() => page.evaluate(() => window.asked), 30_000, 50))) return { there: null, seen: 'the camera wasn’t opened' }
        await ann.button('Leave the call').first().click()
        if (!(await until(() => page.evaluate(() => window.took.length), 10_000))) return { there: null, seen: 'the camera didn’t come' }
        await wait(2000); const live = await page.evaluate(() => window.took.filter((one) => one.readyState === 'live').length)
        // And without hanging up it works.
        await page.evaluate(() => window.cameraAsItWas()); await wait(1000); await ann.button('Video call').first().click()
        const shows = await until(() => page.evaluate(() => [...document.querySelectorAll('.call video')].some((one) => one.videoWidth > 0)), 30_000)
        return { there: live > 0 || !shows, seen: { live, shows: Boolean(shows) } }
      } finally { await page.evaluate(() => window.cameraAsItWas()); if ((await ann.look()).call) await ann.button('Leave the call').first().click().catch(() => {}); await until(async () => !(await ben.look()).incoming, 10_000) }
    },
  },
  B307: {
    words: 'Someone wants a new recovery key and opens their older messages first: the app says that the new key is ready, and there is none',
    async run({ ann }) {
      const dialog = ann.page.getByRole('dialog').last()
      const page = await tamper(ann, { 'trust.create_recovery': { error: { code: 'old_backup', message: 'There is an older backup.' } }, 'trust.unlock_recovery': { ok: { restored: 3, locked: false } } })
      try {
        await settings(ann, 'Account'); await ann.button(/Make a new recovery key/).click()
        await dialog.getByLabel('Your password').fill(ann.owner.password ?? PASSWORD); await dialog.getByRole('button', { name: 'Go on' }).click()
        await ann.button('Create recovery key').click(); await ann.page.getByLabel('Recovery key').fill('abcd efgh'); await ann.button('Open them').click()
        const back = await until(async () => (await ann.look()).toasts.some((one) => /messages are back/.test(one.text)), 8000, 50); await wait(500)
        const ready = (await ann.look()).toasts.some((one) => /recovery key is ready/.test(one.text))
        return { there: back ? ready : null, seen: { ready, toasts: (await ann.look()).toasts.map((one) => one.text) } }
      } finally { await page.honest(); await ann.reload(); await until(async () => (await ann.look()).heading === 'home', 20_000) }
    },
  },
  B308: {
    words: 'A server wants an invite code, and whoever corrects its address after that must still give one, although the new server asks for none',
    async run(_, c) {
      const g = (await c.blank('lena')).gadgets[0], page = await tamper(g, { 'account.register': { error: { code: 'needs_invite_code', message: 'This server asks for an invite code.' } } })
      const field = (label) => g.page.getByLabel(label, { exact: true })
      await field('Server').fill('one.example.org'); await field('Username').fill('somebody'); await field('Password').fill(PASSWORD); await field('Again').fill(PASSWORD)
      await g.button('Create account').click()
      if (!(await until(() => g.page.getByLabel('Invite code').count(), 8000))) return { there: null, seen: 'it didn’t ask' }
      await field('Server').fill('two.example.org'); await wait(300)
      const asks = await g.page.getByLabel('Invite code').count(); await page.honest()
      return { there: asks > 0, seen: { asks } }
    },
  },
  B309: {
    words: 'Someone hangs up just when the camera is being shared: its light stays on, and nothing can switch it off',
    async run({ ann, ben, pair }) {
      const { page } = ann, media = await lines(ann)
      await page.evaluate(() => {
        const was = navigator.mediaDevices.getUserMedia; window.took = []; window.cameraAsItWas = () => { navigator.mediaDevices.getUserMedia = was }
        // From the moment that it's open, the media server hears nothing any more.
        navigator.mediaDevices.getUserMedia = async (want) => { const stream = await was.call(navigator.mediaDevices, want); if (want.video) { window.took.push(...stream.getVideoTracks()); window.media.at(-1).send = () => {} } return stream }
      })
      try {
        await ann.enter(pair); await ann.button('Video call').first().click()
        if (!(await until(() => page.evaluate(() => window.took.length), 30_000))) return { there: null, seen: 'the camera didn’t come' }
        await wait(1000); await ann.button('Leave the call').first().click(); await wait(2500)
        const live = await page.evaluate(() => window.took.filter((one) => one.readyState === 'live').length)
        return { there: live > 0, seen: { live } }
      } finally { await page.evaluate(() => { window.cameraAsItWas(); for (const one of window.took) one.stop() }); await media.back(); if ((await ann.look()).call) await ann.button('Leave the call').first().click().catch(() => {}); await until(async () => !(await ben.look()).incoming, 10_000) }
    },
  },
  B310: {
    words: 'Someone turns the camera off and on again while a video call still begins: it stays off, and the app says that it went off',
    async run({ ann, ben, pair }) {
      const { page } = ann
      await page.evaluate(() => {
        const was = navigator.mediaDevices.getUserMedia; window.asked = 0; window.cameraAsItWas = () => { navigator.mediaDevices.getUserMedia = was }
        navigator.mediaDevices.getUserMedia = async (want) => { if (want.video) { window.asked++; await new Promise((next) => setTimeout(next, 3500)) } return was.call(navigator.mediaDevices, want) }
      })
      try {
        await ann.enter(pair); await ann.button('Video call').first().click()
        if (!(await until(() => page.evaluate(() => window.asked), 30_000, 50))) return { there: null, seen: 'the camera wasn’t opened' }
        await ann.button('Turn the camera off').click(); await wait(500); await ann.button('Turn the camera on').click() // within 350 ms it would count as a double click, see taps.ts
        const said = new Set(), heard = async () => (await ann.look()).toasts.forEach((one) => said.add(one.text))
        const shows = await until(async () => { await heard(); return page.evaluate(() => [...document.querySelectorAll('.call video')].some((one) => one.videoWidth > 0)) }, 25_000)
        await wait(1500); const { toasts } = await ann.look(), on = await ann.button('Turn the camera off').count()
        return { there: !shows || !on || toasts.some((one) => /went off/.test(one.text)), seen: { shows: Boolean(shows), on, said: [...said], asked: await page.evaluate(() => window.asked), call: (await ann.look()).call, toasts: toasts.map((one) => one.text) } }
      } finally { await page.evaluate(() => window.cameraAsItWas()); if ((await ann.look()).call) await ann.button('Leave the call').first().click().catch(() => {}); await until(async () => !(await ben.look()).incoming, 10_000) }
    },
  },
  B311: {
    words: 'Someone gives up a call on a bad line, and the other one calls back at once: word of the first call comes late and ends the new one',
    async run({ ann, ben, pair }) {
      const page = await tamper(ann, { 'calls.join': { hold: true } })
      try {
        await ann.enter(pair); await ann.button('Voice call').first().click()
        if (!(await until(() => page.held(), 10_000, 50))) return { there: null, seen: 'the call didn’t begin' }
        await page.say('calls.declined', { room: pair, event: '$gaveitup', by: ben.owner.user }); await wait(300); await page.honest()
        const rings = await until(async () => (await ben.look()).incoming, 15_000), going = (await ann.look()).call
        return { there: !rings || !going, seen: { rings: Boolean(rings), going, toasts: (await ann.look()).toasts.map((one) => one.text) } }
      } finally { await page.honest(); if ((await ann.look()).call) await ann.button('Leave the call').first().click().catch(() => {}); await until(async () => !(await ben.look()).incoming, 10_000) }
    },
  },
  B325: {
    words: 'Someone leaves a group on one device and is let back in, while their other device is away: there, everything from before can still be read',
    async run({ ann, cleo }, c) {
      const { lena, first, away } = await twoDevices(c), room = await c.together(ann.owner, [lena, cleo.owner], 'Left and back')
      await c.move(cleo, 'say', { room, text: 'hello from cleo' }); await c.move(ann, 'say', { room, text: 'said long before' })
      const has = async (g, text) => (await ask(g, 'timeline.open', { room })).items?.some((one) => one.text === text) === true
      if (!(await until(async () => (await has(first, 'said long before')) && (await has(away, 'said long before')), 30_000))) return { there: null, seen: 'the message didn’t come' }
      try {
        away.engine.line.set('cut'); await wait(1500)
        await ask(first, 'rooms.leave', { room }); await wait(1000); await ask(ann, 'rooms.invite', { room, user: lena.user })
        if (!(await until(async () => (await first.rooms())?.find((one) => one.id === room)?.invited, 20_000))) return { there: null, seen: 'nobody asked them back' }
        await ask(first, 'rooms.accept', { room }); await wait(1000); await c.move(ann, 'say', { room, text: 'welcome back' })
        // She heard of all that, but didn't write anything meanwhile.
        await c.move(cleo, 'say', { room, text: 'yes, welcome' })
      } finally { away.engine.line.set('good') }
      const came = await until(async () => (await has(away, 'welcome back')) && (await has(first, 'welcome back')), 40_000)
      const gone = await until(async () => !(await has(away, 'said long before')), 15_000), opens = await until(async () => (await has(away, 'yes, welcome')) && (await has(first, 'yes, welcome')), 15_000)
      return { there: came ? !gone || !opens || !(await has(away, 'welcome back')) : null, seen: { came: Boolean(came), gone: Boolean(gone), opens: Boolean(opens) } }
    },
  },
  B328: {
    words: 'The app is closed before a new recovery key was seen, and another device makes a newer one: the first device asks for a third one all the same, which makes the second worthless',
    async run(_, c) {
      const { lena, first, away } = await twoDevices(c), recovery = async () => (await ask(away, 'trust.protection')).recovery
      for (const g of [first, away]) await ask(g, 'account.prove', { password: PASSWORD })
      const [made] = [await ask(away, 'trust.create_recovery')]
      if (!made.recovery_key || (await recovery())) return { there: null, seen: { made: made.error } }
      await wait(3000); const newer = await ask(first, 'trust.create_recovery'); const kept = await ask(first, 'trust.recovery_kept', { recovery_key: newer.recovery_key })
      if (kept.error) return { there: null, seen: { newer: newer.error, kept } }
      lena.key = newer.recovery_key
      const fine = await until(recovery, 20_000)
      return { there: !fine, seen: { fine: Boolean(fine) } }
    },
  },
  B329: {
    words: 'A change of a message waits for the connection, and meanwhile the person changes it again on another device: later the older words take the place of the newer ones for everyone',
    async run({ ann }, c) {
      const { lena, first, away } = await twoDevices(c), room = await c.together(ann.owner, [lena], 'Changed twice')
      await ask(first, 'timeline.send', { room, text: 'at five' })
      const find = async (g, text) => (await ask(g, 'timeline.open', { room })).items?.find((one) => one.text === text)
      const event = await until(async () => (await find(away, 'at five'))?.event, 30_000)
      if (!event || !(await until(async () => (await find(first, 'at five'))?.event && find(ann, 'at five'), 20_000))) return { there: null, seen: 'the message didn’t come' }
      try {
        away.engine.line.set('cut'); await wait(1500); await ask(away, 'timeline.edit', { room, event, text: 'at six' }); await wait(2500)
        await ask(first, 'timeline.edit', { room, event, text: 'at seven' })
        if (!(await until(() => find(ann, 'at seven'), 20_000))) return { there: null, seen: 'the newer change didn’t come' }
      } finally { away.engine.line.set('good') }
      const older = await until(() => find(ann, 'at six'), 12_000), here = await until(() => find(away, 'at seven'), 12_000)
      return { there: Boolean(older) || !here, seen: { older: Boolean(older), here: Boolean(here) } }
    },
  },
  B330: {
    words: 'Someone declines an invitation, and it stays for ever on their other device that wasn’t used for a while',
    async run({ ann }, c) {
      const { lena, first, away } = await twoDevices(c)
      const made = await ask(ann, 'rooms.start_group', { name: 'No thanks', people: [lena.user] }), stays = await ask(ann, 'rooms.start_group', { name: 'Perhaps', people: [lena.user] })
      const asked = async (g, { room }) => (await g.rooms())?.find((one) => one.id === room)?.invited
      if (!(await until(async () => (await asked(first, made)) && (await asked(away, made)) && asked(away, stays), 30_000))) return { there: null, seen: { made, stays } }
      await wait(1000); await away.engine.kill()
      await ask(first, 'rooms.leave', { room: made.room }); await wait(2000)
      await c.world.stopServer()
      const db = new DatabaseSync(c.world.db); db.prepare('DELETE FROM sliding_sync_connections WHERE user_id = ?').run(lena.user); db.close()
      await c.world.startServer(); await away.engine.up(); await away.reload(); await until(async () => (await away.look()).heading === 'home', 60_000)
      await until(() => asked(away, stays), 20_000)
      const gone = await until(async () => !(await asked(away, made)), 25_000)
      return { there: !gone || !(await asked(away, stays)), seen: { gone: Boolean(gone), other: Boolean(await asked(away, stays)) } }
    },
  },
  B331: {
    words: 'A message wasn’t sent because the contact’s identity had changed. The person compares the pictures on another device, and the message stays “Not sent” all the same',
    async run(_, c) {
      const { lena, first, away } = await twoDevices(c), nils = await c.add(c.people.noel ? 'noor' : 'noel', ['phone']), other = nils.gadgets[0], room = await c.together(lena, [nils])
      await until(async () => (await away.rooms())?.some((one) => one.id === room), 20_000); await away.enter(room); await wait(1000)
      const waits = () => away.page.locator('.warning.failed').count(), verified = async () => (await ask(first, 'trust.contact', { user: nils.user })).verified
      const press = (one, name, ms) => until(async () => (await one.button(name).count()) && one.button(name).first().click({ timeout: 2000 }).then(() => true, () => false), ms)
      try {
        away.engine.line.set('cut'); await wait(400); await away.field.fill('are you there?'); await away.button('Send').click(); await wait(500)
        await ask(other, 'trust.start_over', { password: PASSWORD }); nils.key = (await ask(other, 'trust.create_recovery')).recovery_key; await ask(other, 'trust.recovery_kept', { recovery_key: nils.key })
      } finally { away.engine.line.late = { path: /\/sync\?/, body: /"conn_id":"encryption"/, ms: 1500 }; away.engine.line.set('good'); setTimeout(() => { away.engine.line.late = undefined }, 5000) }
      if (!(await until(waits, 40_000))) return { there: null, seen: { went: (await ask(other, 'timeline.open', { room })).items?.some((one) => one.text === 'are you there?'), shows: (await away.messages()).slice(-2).map((one) => [one.text, one.state]), contact: await ask(away, 'trust.contact', { user: nils.user }), look: (await away.look()).changed } }
      await first.enter(room); await other.enter(room); await wait(1500)
      await first.page.evaluate((user) => window.ear.run('trust.verify', { user }), nils.user); const began = await press(other, 'Start', 30_000)
      const both = await until(async () => (await first.page.getByTestId('emoji').count()) && other.page.getByTestId('emoji').count(), 45_000)
      const pressed = await Promise.all([press(first, 'They match', 20_000), press(other, 'They match', 20_000)])
      if (!(await until(verified, 40_000))) return { there: null, seen: { began: Boolean(began), both: Boolean(both), pressed: pressed.map(Boolean), first: (await first.look()).dialogs, other: (await other.look()).dialogs } }
      const came = await until(async () => (await ask(other, 'timeline.open', { room })).items?.some((one) => one.text === 'are you there?'), 25_000)
      for (const g of [first, other]) await g.button('Done').click({ timeout: 2000 }).catch(() => {})
      return { there: !came, seen: { came: Boolean(came), waits: await waits() } }
    },
  },
  B336: {
    words: 'Someone writes without a connection. Meanwhile the contact signs in on a new device: it can’t open that message, because it goes out before the app has heard of that device',
    async run({ ann }, c) {
      const pia = c.people.pax ?? await c.add('pax', ['phone']), room = await c.together(ann.owner, [pia]), seen = []
      try {
        await ann.enter(room); await many(ann, room, 1, 'before')
        for (const turn of [1, 2]) {
          for (const one of pia.gadgets) one.engine.line.set('good')
          ann.engine.line.set('cut'); await wait(400); await ann.field.fill(`for the new one ${turn}`); await ann.button('Send').click(); await wait(500)
          const other = await c.another(pia, 'small', `pia-new-${turn}-${Date.now() % 1000}`)
          // The other devices would hand the key over later.
          for (const one of pia.gadgets) if (one !== other) one.engine.line.set('cut')
          ann.engine.line.late = { path: /\/sync\?/, body: /"conn_id":"encryption"/, ms: 1500 }; ann.engine.line.set('good')
          const last = async () => (await ask(other, 'timeline.open', { room })).items?.at(-1)
          await until(async () => { const mine = (await ann.messages()).at(-1); return mine?.text === `for the new one ${turn}` && ['sent', 'delivered', 'read'].includes(mine.state) }, 40_000)
          await wait(3000); const got = await last(); seen.push(got?.text ?? got?.kind ?? null)
        }
        return { there: seen.includes(null) ? null : seen.some((one, at) => one !== `for the new one ${at + 1}`), seen }
      } finally { ann.engine.line.late = undefined; for (const one of [ann, ...pia.gadgets]) one.engine.line.set('good') }
    },
  },
  B339: {
    words: 'The connection breaks, and the contact signs in on a new device. Whoever writes as soon as the line is back writes something that the new device can’t open',
    async run({ ben, pair }, c) {
      const quin = c.people.quin ?? await c.add('quin', ['phone']), room = await c.together(ben.owner, [quin])
      // If a message waited in vain in the last half minute, the next one doesn't wait at all.
      await ask(ben, 'timeline.open', { room: pair }); await ask(ben, 'timeline.send', { room: pair, text: 'all is well', mentions: [] }); await wait(1500)
      try {
        // Nothing was said before: the new device would find an older key in the backup.
        await ben.enter(room); await wait(2500)
        ben.engine.line.set('cut')
        const other = await c.another(quin, 'small', `quin-new-${Date.now() % 1000}`)
        for (const one of quin.gadgets) if (one !== other) one.engine.line.set('cut')
        await ben.field.fill('the line is back'); ben.engine.line.late = { path: /\/sync\?/, body: /"conn_id":"encryption"/, ms: 1500 }
        ben.engine.line.set('good'); await wait(50); await ben.button('Send').click(); const pressed = Date.now()
        await until(async () => { const mine = (await ben.messages()).at(-1); return mine?.text === 'the line is back' && ['sent', 'delivered', 'read'].includes(mine.state) }, 40_000, 50)
        const took = Date.now() - pressed
        await wait(3000); const got = (await ask(other, 'timeline.open', { room })).items?.at(-1)
        // No message waits longer than six seconds for the news. On a slow machine they can take longer.
        return { there: got && (got.text === 'the line is back' || took < 5900) ? got.text !== 'the line is back' : null, seen: { got: got?.text ?? got?.kind ?? null, took } }
      } finally { ben.engine.line.late = undefined; for (const one of [ben, ...quin.gadgets]) one.engine.line.set('good') }
    },
  },
  B344: {
    words: 'Someone chooses a new picture, and the server’s answer gets lost: everyone goes on seeing the old one, for good',
    async run({ ann }, c) {
      const { gadgets: [g] } = c.people.wim ?? await c.add('wim', ['phone']), room = await c.together(ann.owner, [g.owner])
      const picture = (words) => ({ picture: Buffer.from(`${words} ${Date.now()}`).toString('base64'), mime: 'image/png' })
      const seen = async () => (await ask(ann, 'rooms.list')).rooms?.find((one) => one.id === room)?.avatar ?? null
      try {
        await ask(g, 'account.set_profile', picture('first')); await ask(g, 'timeline.send', { room, text: 'my first picture' })
        const { avatar: first } = await ask(g, 'account.profile')
        if (!first || !(await until(async () => (await seen()) === first, 20_000))) return { there: null, seen: { first, ann: await seen() } }
        g.engine.line.late = { path: /\/profile\/.*avatar_url/, ms: 100_000 }
        const said = await ask(g, 'account.set_profile', picture('second')); g.engine.line.late = undefined
        if (!said?.error) return { there: null, seen: 'the answer came' }
        await wait(5000); await ask(g, 'timeline.send', { room, text: 'my second picture' }); await wait(4000)
        const { avatar: second } = await ask(g, 'account.profile'), shown = await until(async () => (await seen()) === second, 15_000)
        return { there: second === first ? null : !shown, seen: { first, second, ann: await seen() } }
      } finally { g.engine.line.late = undefined }
    },
  },
  B346: {
    words: 'A group with many unread messages, and as many notes about its name or its people between them, opens at its end, and all of them count as read',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Full of notes')
      try {
        await ben.enter(room); await wait(1500); await ben.home()
        for (let at = 0; at < 110; at++) { await ask(ann, 'rooms.change', { room, name: `Full of notes ${at}` }); await ask(ann, 'timeline.send', { room, text: `news ${at}` }) }
        const unread = async () => (await ask(ben, 'rooms.list')).rooms?.find((one) => one.id === room)?.unread
        if (!(await until(async () => (await unread()) === 110, 30_000))) return { there: null, seen: { unread: await unread() } }
        // Started again: only the newest are there, and the others load.
        await ben.crash(); await until(async () => (await ben.look()).heading === 'home', 20_000); const before = await unread(); await ben.enter(room); await wait(3000)
        const seen = await ben.page.evaluate(() => ({ line: !!document.querySelector('.new-line'), next: document.querySelector('.new-line')?.parentElement?.querySelector('.new-line ~ .message')?.innerText?.slice(0, 30) }))
        return { there: !seen.line, seen: { ...seen, before, unread: await unread(), drawn: await ben.page.locator('.message, .note').count() } }
      } finally { await ben.home().catch(() => {}) }
    },
  },
  B354: {
    words: 'Someone who deleted a group is asked back, and the first message stays closed for good: its key came before the invitation and was thrown away with the old chat',
    async run({ ann, ben }, c) {
      const { gadgets: [g] } = c.people.yuki ?? await c.add('yuki', ['phone'])
      const room = await c.together(ann.owner, [ben.owner, g.owner], 'Asked back'), other = await c.together(ann.owner, [ben.owner, g.owner], 'Another one')
      try {
        await ask(ann, 'timeline.send', { room, text: 'before' }); await wait(2000)
        await ask(g, 'rooms.leave', { room }); await wait(4000)
        // The invitation is on its way for longer than the key.
        g.engine.line.late = { path: /\/sync\?/, body: /"conn_id":"room-list"/, ms: 9000 }
        await ask(ann, 'timeline.send', { room: other, text: 'so that it asks anew' }); await wait(1500); const asked = await ask(ann, 'rooms.invite', { room, user: g.owner.user })
        await ask(ann, 'timeline.send', { room, text: 'welcome back' }); await wait(3000)
        const here = async () => (await ask(g, 'rooms.list')).rooms?.find((one) => one.id === room), early = Boolean(await here())
        // Whatever makes the app look for deleted chats.
        await ask(g, 'rooms.leave', { room: other }); g.engine.line.late = undefined
        if (!(await until(here, 30_000))) return { there: null, seen: { asked, early, came: false } }
        const accepted = await ask(g, 'rooms.accept', { room })
        const read = async () => ((await ask(g, 'timeline.open', { room })).items ?? []).filter((one) => ['message', 'undecryptable'].includes(one.kind)).map((one) => one.text ?? one.kind)
        await until(async () => (await read()).length, 20_000); await wait(3000); const got = await read()
        return { there: early || !got.length ? null : !got.includes('welcome back'), seen: { asked, early, accepted, got } }
      } finally { g.engine.line.late = undefined }
    },
  },
  B355: {
    words: 'A voice message goes on recording through a call in the same chat, a photo dropped meanwhile doesn’t show, and files that were chosen are gone after answering a call',
    async run({ ann, ben, pair }) {
      const drop = (name) => ann.page.evaluate((name) => { const all = new DataTransfer(); all.items.add(new File(['words of a file'], name, { type: 'text/plain' })); document.querySelector('.conversation').dispatchEvent(new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: all })) }, name)
      const files = ann.page.locator('dialog.dialog[open]'), incoming = ann.page.getByTestId('incoming')
      // What another test left in the box would stand in the place of the microphone.
      await ann.enter(pair); await ben.enter(pair); await ann.field.fill('')
      await ann.button('Record a voice message').click(); await ann.page.getByText('Recording', { exact: true }).waitFor(); await wait(1500)
      await drop('while-speaking.txt'); const dropped = Boolean(await until(() => files.count(), 3000))
      if (dropped) { await files.getByRole('textbox', { name: 'Caption' }).fill('for later') }
      const talk = async () => { await ben.button('Voice call').first().click(); if (!(await until(() => incoming.count(), 15_000, 50))) throw new Error('no call'); await wait(600); await incoming.getByRole('button', { name: 'Answer', exact: true }).first().click(); await until(async () => (await ann.look()).call === 'on', 20_000); await wait(1500) }
      await talk(); await ben.button('Leave the call').first().click(); await until(async () => !(await ann.look()).call, 15_000); await wait(1500)
      const caption = dropped && await files.count() ? await files.getByRole('textbox', { name: 'Caption' }).inputValue() : null
      if (await files.count()) await files.getByRole('button', { name: 'Cancel' }).click()
      const still = await ann.page.getByText('Recording', { exact: true }).count(), waits = await ann.page.getByText('Not sent', { exact: true }).count()
      for (const one of ['Throw away']) if (await ann.button(one).count()) await ann.button(one).first().click()
      return { there: !dropped || caption !== 'for later' || still > 0 || waits < 1, seen: { dropped, caption, still, waits } }
    },
  },
  B357: {
    words: 'One file that can’t be read, like a folder, keeps all files after it from being sent, however often someone presses Send',
    async run({ ann, ben, pair }) {
      await ann.enter(pair); await ben.enter(pair); const name = `after-${Date.now()}.txt`
      await ann.page.evaluate((name) => { const all = new DataTransfer(), folder = new File(['x'], 'a folder'); all.items.add(folder); all.items.add(new File(['words'], name, { type: 'text/plain' })); const read = Blob.prototype.arrayBuffer; window.readAsItWas = () => { Blob.prototype.arrayBuffer = read }; Blob.prototype.arrayBuffer = function () { return this.name === 'a folder' ? Promise.reject(new DOMException('no', 'NotFoundError')) : read.call(this) }; document.querySelector('.conversation').dispatchEvent(new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: all })) }, name)
      try {
        const box = ann.page.locator('dialog.dialog[open]')
        await box.getByRole('button', { name: 'Send', exact: true }).click(); await wait(2500)
        const came = await until(async () => (await ben.messages()).some((one) => one.file?.includes(name)), 8000)
        if (await box.count()) await box.getByRole('button', { name: 'Cancel' }).click()
        return { there: !came, seen: { came: Boolean(came) } }
      } finally { await ann.page.evaluate(() => window.readAsItWas()) }
    },
  },
  B364: {
    words: 'The keyboard belongs to nothing: after a click on Send the next space starts a recording, and after declining a call the words get lost. Escape in the pictures also ends the answer',
    async run({ ann, ben, pair }) {
      await ann.enter(pair); await ben.enter(pair); await ann.field.click()
      const has = () => ann.page.evaluate(() => document.activeElement?.getAttribute('aria-label') ?? document.activeElement?.tagName)
      await ann.field.fill('one'); await ann.button('Send').click(); await wait(300)
      const sent = await has(); await ann.page.keyboard.type(' and more'); const records = await ann.page.getByText('Recording', { exact: true }).count(), typed = records ? null : await ann.field.inputValue()
      if (records) await ann.button('Throw away').click()
      await ann.field.fill('half a'); await ann.field.click()
      await ben.button('Voice call').first().click(); const incoming = ann.page.getByTestId('incoming')
      if (!(await until(() => incoming.count(), 15_000, 50))) return { there: null, seen: 'no call' }
      await incoming.getByRole('button', { name: 'Decline' }).click(); await until(async () => !(await incoming.count()), 5000); await wait(300)
      const declined = await has(); await ann.field.fill('')
      await until(async () => !(await ben.look()).call, 15_000)
      await ben.field.fill('to be answered'); await ben.button('Send').click(); await until(async () => (await ann.messages()).at(-1)?.text === 'to be answered', 10_000)
      await ask(ann, 'timeline.typing', { room: pair, on: false })
      const row = ann.page.locator('.message', { hasText: 'to be answered' }).last(); await row.locator('.bubble').click({ button: 'right' }); await ann.page.getByRole('menuitem', { name: 'Reply' }).click()
      await ann.page.getByRole('button', { name: 'Emoji', exact: true }).click(); await ann.page.locator('.emoji-grid button').first().click(); await ann.page.keyboard.press('Escape'); await wait(300)
      const answers = await ann.page.locator('.editing').count(), open = await ann.page.locator('.emoji-picker').count()
      await ann.field.fill(''); await ann.page.keyboard.press('Escape')
      return { there: sent !== 'Message' || typed !== ' and more' || records > 0 || declined !== 'Message' || answers !== 1 || open > 0, seen: { sent, typed, records, declined, answers, open } }
    },
  },
  B374: {
    words: 'Someone with two devices signs in on a third: “Approve” asks the wrong one. Asking again after the app was closed is refused, a call stops the pictures, and “Sign out” there deletes everything without a question',
    async run({ ann }, c) {
      const tova = c.people.tova ?? await c.add('tova', ['desktop', 'phone']), [desk, phone] = tova.gadgets, room = await c.together(ann.owner, [tova])
      const third = await c.another(tova, 'small', `tova-new-${Date.now() % 1000}`, false), seen = {}
      const asks = (g) => g.page.locator('dialog.dialog[open]').last().getByRole('button', { name: 'Start', exact: true }).count()
      const compares = (g) => g.page.getByTestId('emoji').count(), pictures = (g) => g.page.getByTestId('emoji').innerText()
      try {
        await third.button('Sign out').click(); await wait(600)
        seen.question = await third.page.getByText('Your chats go from this device').count(); if (!seen.question) return { there: true, seen }
        await third.button('Cancel').last().click()
        // The new one asks, its app is closed, and it asks once more.
        await third.button('Use another device').click(); seen.asked = Boolean(await until(() => asks(desk), 15_000))
        await third.crash(); await third.page.getByRole('heading', { name: 'Approve this device.' }).waitFor({ timeout: 30_000 })
        await third.button('Use another device').click(); await wait(4000)
        if (seen.again = await asks(desk)) { await desk.button('Start').click(); seen.compares = Boolean(await until(async () => (await compares(desk)) && compares(third), 15_000)) }
        if (await third.page.locator('dialog.dialog[open]').count()) await third.button('Close').last().click()
        for (const g of [desk, phone, third]) for (let n = 0; n < 3 && await g.page.locator('dialog.dialog[open]').count(); n++) { await g.page.locator('dialog.dialog[open]').last().getByRole('button', { name: 'Close' }).first().click().catch(() => {}); await wait(400) }
        // One that is approved asks the new one.
        await settings(desk, 'Devices'); await desk.button('Approve').click(); seen.right = Boolean(await until(() => asks(third), 10_000)); seen.wrong = await asks(phone)
        if (!seen.right) return { there: true, seen }
        await third.button('Start').click(); await until(async () => (await compares(desk)) && compares(third), 15_000)
        await ask(ann, 'timeline.open', { room }); await ann.enter(room); await ann.button('Voice call').first().click(); const call = desk.page.getByTestId('incoming')
        if (!(await until(() => call.count(), 15_000, 50))) return { there: null, seen }
        await call.getByRole('button', { name: 'Answer', exact: true }).first().click(); await until(async () => (await desk.look()).call === 'on', 20_000); await wait(1000)
        await ann.button('Leave the call').first().click(); await until(async () => !(await desk.look()).call, 15_000); await wait(1000)
        seen.after = Boolean(await compares(desk)) && Boolean(await compares(third)) && (await pictures(desk)) === (await pictures(third))
        if (seen.after) { await desk.button('They match').click(); await third.button('They match').click(); seen.approved = Boolean(await until(async () => (await ask(desk, 'trust.devices')).devices?.every((one) => one.approved), 20_000)) }
        return { there: !seen.asked || !seen.compares || seen.wrong > 0 || !seen.after || !seen.approved, seen }
      } finally { await desk.home().catch(() => {}); await phone.home().catch(() => {}) }
    },
  },
  B381: {
    words: 'Someone looks for a word and presses the result: a changed message isn’t found in its chat, the whole chat counts as read, and what was deleted meanwhile still stands in the results',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ben.owner, [ann.owner], 'Bird diary'), other = await c.together(cleo.owner, [ann.owner], 'Not birds'), seen = {}
      const word = `kestrel${Date.now() % 10_000}`, say = (text) => ask(ben, 'timeline.send', { room, text, mentions: [] })
      await ask(ben, 'timeline.open', { room }); await say('The heron is here')
      const first = await until(async () => (await ask(ben, 'timeline.open', { room })).items.filter((one) => one.kind === 'message').at(-1)?.event, 15_000)
      await ask(ben, 'timeline.edit', { room, event: first, item: first, text: `The ${word} is here`, mentions: [] }); await wait(500)
      for (let n = 1; n <= 45; n++) await say(`Nothing to see on day ${n}`)
      await say(`One ${word} too many`)
      const last = await until(async () => (await ask(ben, 'timeline.open', { room })).items.filter((one) => one.kind === 'message').at(-1)?.event, 15_000)
      await ann.home(); await ann.enter(other); const unread = async () => (await ann.rooms())?.find((one) => one.id === room)?.unread
      await until(async () => (await unread()) >= 47, 30_000)
      const field = ann.page.locator('.chat-list input[type=search]'), results = ann.page.locator('.chat-list .chat-row', { hasText: word })
      await field.fill(word); seen.both = Boolean(await until(async () => (await results.count()) === 2, 15_000)); if (!seen.both) { await field.fill(''); return { there: null, seen } }
      await ask(ben, 'timeline.delete', { room, event: last }); seen.gone = Boolean(await until(async () => (await results.count()) === 1, 10_000))
      await results.last().click()
      seen.found = Boolean(await until(() => ann.page.evaluate((event) => { const at = document.querySelector(`[data-event="${event}"]`)?.getBoundingClientRect(); return Boolean(at && at.top > 0 && at.bottom < innerHeight) }, first), 15_000))
      await wait(1500); seen.unread = await unread(); await field.fill('')
      return { there: !seen.gone || !seen.found || seen.unread < 30, seen }
    },
  },
  B390: {
    words: 'Someone taps a quoted message while others write: the chat stays at its end',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ben.owner, [ann.owner], 'Busy evening'), say = (text, reply_to) => ask(ben, 'timeline.send', { room, text, mentions: [], ...(reply_to && { reply_to }) })
      await ask(ben, 'timeline.open', { room }); await say('Where do we meet?')
      const first = await until(async () => (await ask(ben, 'timeline.open', { room })).items.filter((one) => one.kind === 'message').at(-1)?.event, 15_000)
      for (let n = 1; n <= 60; n++) await say(`Idea ${n}`)
      await ann.enter(room); const seen = []
      const visible = () => ann.page.evaluate((event) => { const at = document.querySelector(`[data-event="${event}"]`)?.getBoundingClientRect(); return Boolean(at && at.top > 0 && at.bottom < innerHeight) }, first)
      for (let turn = 1; turn <= 3; turn++) {
        await say(`About that ${turn}`, first); await until(async () => (await ann.messages()).at(-1)?.text === `About that ${turn}`, 15_000); await wait(500)
        const quote = ann.page.locator('.message').last().locator('.quoted'), more = Promise.all([1, 2, 3, 4, 5, 6].map((n) => wait(n * 50).then(() => say(`Quick ${turn} ${n}`))))
        await wait(60); await quote.evaluate((one) => one.click()); await more; seen.push(Boolean(await until(visible, 6000))); await wait(300)
        await ann.button(/go to the end/i).click().catch(() => {}); await wait(700)
      }
      return { there: seen.includes(false), seen }
    },
  },
  B384: {
    words: 'Someone presses the notification of an invitation: an empty chat opens, without “Accept”',
    async run({ ann, cleo, pair }, c) {
      await ann.enter(pair); await settings(ann, 'Notifications'); await listens(ann); await ann.home(); await ann.enter(pair)
      try {
        await ann.page.evaluate(() => { document.hasFocus = () => false })
        await c.move(cleo, 'newgroup', { name: 'Pressed at once', who: [ann.owner.user] })
        const came = await until(() => ann.page.evaluate(() => window.notes.some((one) => one.body === 'New invitation')), 20_000)
        await ann.page.evaluate(() => { document.hasFocus = () => true; window.notes.findLast((one) => one.body === 'New invitation')?.onclick() }); await wait(1500)
        const seen = { came: Boolean(came), room: (await ann.look()).title, accept: await ann.button('Accept').count() }
        return { there: came ? !seen.accept || seen.room === 'Pressed at once' : null, seen }
      } finally { await ann.reload(); await ann.home(); await c.move(ann, 'accept').catch(() => {}) }
    },
  },
  B386: {
    words: 'Someone looks for a contact by the end of their name: the contact stands there for a moment and goes when the server answers',
    async run({ ann, pair }) {
      await ann.enter(pair); await ann.home(); await ann.button('New chat').first().click()
      try {
        await ann.page.getByRole('searchbox', { name: 'Find people' }).fill('en'); const row = ann.page.locator('dialog[open] .person', { hasText: '@ben:' })
        const first = Boolean(await until(() => row.count(), 5000, 30)); await wait(2500)
        return { there: first ? !(await row.count()) : null, seen: { first, later: await row.count() } }
      } finally { await ann.tidy() }
    },
  },
  B387: {
    words: 'The connection breaks while someone types: “typing” stands there until it’s back',
    async run({ ann, ben, pair }) {
      await ann.enter(pair); await ben.enter(pair)
      const box = ben.page.getByRole('textbox', { name: /^Message/ }), writes = () => ann.page.locator('.chat-row .writing').count()
      try {
        await box.pressSequentially('I am still', { delay: 60 }); if (!(await until(writes, 10_000, 50))) return { there: null, seen: 'nobody types' }
        ann.engine.line.set('cut'); await ann.page.evaluate(() => dispatchEvent(new Event('offline')))
        const said = await until(() => ann.page.getByText(/No connection|Connecting|offline/i).count(), 30_000); await wait(1000)
        return { there: said ? (await writes()) > 0 : null, seen: { said: Boolean(said), writes: await writes() } }
      } finally { ann.engine.line.set('good'); await box.fill(''); await ann.page.evaluate(() => dispatchEvent(new Event('online'))) }
    },
  },
  B388: {
    words: 'A missed call: the list doesn’t show it as unread, and its notification stays after it was read on another device',
    async run({ ben }, c) {
      const ulla = c.people.ulla ?? await c.add('ulla', ['desktop', 'phone']), [desk, phone] = ulla.gadgets, room = await c.together(ben.owner, [ulla]), seen = {}
      await settings(desk, 'Notifications'); await listens(desk); await desk.home()
      try {
        await desk.page.evaluate(() => { document.hasFocus = () => false }); await ben.enter(room); await ben.button('Voice call').first().click()
        if (!(await until(() => desk.page.getByTestId('incoming').count(), 20_000))) return { there: null, seen: 'it didn’t ring' }
        await wait(1500); await ben.button('Leave the call').first().click()
        const missed = () => desk.page.evaluate(() => window.notes.filter((one) => one.body === 'Missed call' && !one.closed).length)
        seen.missed = Boolean(await until(missed, 15_000)); if (!seen.missed) return { there: null, seen }
        await wait(2000); seen.stays = await missed()
        const row = desk.page.locator(`.chat-row`, { hasText: 'Missed voice call' }).first(); seen.unread = await row.getAttribute('data-unread')
        await desk.page.locator('.chat-list').getByRole('tab', { name: 'Unread' }).click(); await wait(500); seen.filter = await row.count(); await desk.page.locator('.chat-list').getByRole('tab', { name: 'All' }).click()
        await phone.home(); await phone.enter(room); seen.gone = Boolean(await until(async () => !(await missed()), 15_000))
        return { there: !seen.stays || !seen.filter || !seen.gone, seen }
      } finally { await desk.reload() }
    },
  },
  B392: {
    words: 'Someone is taken out of a group and asked back: no notification comes, and in the open chat they get a text box instead of the question',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ben.owner, [ann.owner, cleo.owner], 'Out and in'), seen = {}
      await ann.enter(room); await ask(ben, 'rooms.remove', { room, user: ann.owner.user })
      seen.out = Boolean(await until(async () => (await ann.rooms())?.find((one) => one.id === room)?.over, 20_000)); await wait(800)
      await settings(ann, 'Notifications'); await listens(ann); await ann.home(); await ann.enter(room)
      try {
        await ann.page.evaluate(() => { document.hasFocus = () => false }); await ask(ben, 'rooms.invite', { room, user: ann.owner.user })
        if (!(await until(async () => (await ann.look()).invites, 20_000))) return { there: null, seen }
        await wait(1000); seen.told = await ann.page.evaluate(() => window.notes.some((one) => one.body === 'New invitation'))
        seen.box = await ann.page.getByRole('textbox', { name: /^Message/ }).count(); seen.accept = await ann.button('Accept').count()
        return { there: seen.out ? !seen.told || seen.box > 0 || !seen.accept : null, seen }
      } finally { await ann.reload(); await ann.home(); await c.move(ann, 'accept').catch(() => {}) }
    },
  },
  B396: {
    words: 'Someone deletes an archived group and is asked back: it lies in the archive again',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ben.owner, [ann.owner, cleo.owner], 'Archived once'), mine = async () => (await ann.rooms())?.find((one) => one.id === room), seen = {}
      await ask(ann, 'rooms.archive', { room, on: true }); if (!(await until(async () => (await mine())?.archived, 15_000))) return { there: null, seen: 'it isn’t in the archive' }
      await ask(ann, 'rooms.leave', { room }); await until(async () => !(await mine()), 15_000); await wait(1500)
      const tags = new DatabaseSync(c.world.db, { readOnly: true }); seen.kept = tags.prepare('SELECT tag FROM room_tags WHERE user_id = ? AND room_id = ?').all(ann.owner.user, room).map((one) => one.tag); tags.close()
      return { there: seen.kept.length > 0, seen }
    },
  },
  B397: {
    words: 'Someone in a group can’t be blocked without a chat with them, and a chat with somebody who is blocked still has its text box',
    async run({ ann, ben, cleo, second: two }, c) {
      const room = await c.together(ben.owner, [ann.owner, cleo.owner], 'Not my friend'), seen = {}
      const menu = async () => { await ann.enter(room); if (!(await ann.page.locator('.details').count())) await ann.button('Chat details').click(); await ann.page.locator('.details .person', { hasText: '@cleo:' }).click(); await wait(300) }
      const item = (name) => ann.page.locator('.menu').getByRole('menuitem', { name, exact: true })
      try {
        await menu(); seen.block = await item('Block').count(); if (!seen.block) return { there: true, seen }
        await item('Block').click(); await ann.page.locator('dialog[open]').getByRole('button', { name: 'Block', exact: true }).click()
        seen.blocked = Boolean(await until(async () => (await ask(ann, 'people.blocked')).people?.includes(cleo.owner.user), 10_000)); await wait(500)
        await ann.button('Close details').click(); await ann.enter(two); seen.says = Boolean(await until(() => ann.page.getByText(/^You blocked /).count(), 8000)); seen.box = await ann.page.getByRole('textbox', { name: /^Message/ }).count()
        await ann.button('Unblock').click(); seen.again = Boolean(await until(() => ann.page.getByRole('textbox', { name: /^Message/ }).count(), 8000))
        return { there: !seen.blocked || !seen.says || seen.box > 0 || !seen.again, seen }
      } finally { await ask(ann, 'people.block', { user: cleo.owner.user, on: false }); await ann.tidy() }
    },
  },
  B398: {
    words: '“Add people” shows nobody and says nothing when the contacts of the last chats are in the group already',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], 'Everyone is here'), others = (await ann.rooms()).filter((one) => one.contact && ![ben.owner.user, cleo.owner.user].includes(one.contact)).length
      await ann.enter(room); await ann.button('Chat details').click(); await ann.page.locator('.details .row', { hasText: 'Add people' }).click(); await wait(800)
      const words = await ann.page.locator('dialog[open] .people').innerText(); await ann.tidy()
      return { there: !words.trim(), seen: { words: words.slice(0, 120), others } }
    },
  },
  B399: {
    words: 'A pinned group that someone was taken out of stands at the top for ever: its menu doesn’t open',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ben.owner, [ann.owner, cleo.owner], 'Pinned and over'), mine = async () => (await ann.rooms())?.find((one) => one.id === room)
      await ask(ann, 'rooms.pin', { room, on: true }); await ask(ben, 'rooms.remove', { room, user: ann.owner.user })
      if (!(await until(async () => { const now = await mine(); return now?.over && now.pinned }, 20_000))) return { there: null, seen: await mine() }
      await ann.home(); await ann.page.locator(`[data-room="${room}"]`).click({ button: 'right' }); await wait(400)
      const entries = await ann.page.locator('.menu [role=menuitem]').allInnerTexts(); if (entries.includes('Unpin')) await ann.page.locator('.menu').getByRole('menuitem', { name: 'Unpin' }).click()
      const down = Boolean(await until(async () => !(await mine())?.pinned, 8000)); await ann.tidy()
      return { there: !down, seen: { entries, down } }
    },
  },
  B400: {
    words: 'The details of a chat are still loading: nothing closes them, and on a phone they cover everything',
    async run({ ben, pair }) {
      await ben.enter(pair)
      await ben.page.evaluate(() => {
        const send = WebSocket.prototype.send; window.realSend = send
        WebSocket.prototype.send = function (what) { return String(what).includes('"rooms.info"') ? undefined : send.call(this, what) }
      })
      try {
        await ben.home(); await ben.enter(pair); await ben.button('Chat details').click(); await wait(600)
        const seen = { open: await ben.page.locator('.details').count(), close: await ben.button('Close details').count() }
        if (seen.close) { await ben.button('Close details').click(); await wait(400); seen.after = await ben.page.locator('.details').count() }
        return { there: seen.open ? !seen.close || seen.after > 0 : null, seen }
      } finally { await ben.reload() }
    },
  },
  B424: {
    words: 'Someone pastes the whole file with their recovery key on a new device, and it says that the key doesn’t fit',
    async run({ ben }, c) {
      const { gadgets: [first], key } = c.people.uli ?? await c.add('uli', ['desktop'])
      const other = await c.another(first.owner, 'phone', 'uli-pasting', false)
      const field = other.page.getByLabel('Recovery key', { exact: true })
      if (!key || !(await until(() => field.count(), 20_000))) return { there: null, seen: { key: Boolean(key), look: (await other.look()).heading } }
      await field.fill(`Nacre recovery key\n\n${key}\n`); await other.button('Approve with the key').click()
      const home = await until(async () => (await other.look()).heading === 'home', 30_000)
      return { there: !home, seen: { home: Boolean(home), problems: (await other.look()).problems, ben: ben.name } }
    },
  },
  B426: {
    words: 'Someone writes an answer and looks into another chat: the words are still there afterwards, but they go out as if they answered nothing',
    async run({ ann, ben, pair, second }) {
      const text = `asked ${Date.now()}`; await ask(ben, 'timeline.send', { room: pair, text, mentions: [] })
      await ann.enter(pair); const row = ann.page.locator('.message', { hasText: text }).last()
      if (!(await until(() => row.count(), 20_000))) {
        const ends = async (g) => ({ items: (await ask(g, 'timeline.open', { room: pair })).items?.slice(-4).map(({ text, kind, state, at }) => [text ?? kind, state, at]), list: (({ preview, unread, archived } = {}) => ({ words: preview?.content?.text, unread, archived }))((await ask(g, 'rooms.list')).rooms?.find((one) => one.id === pair)) })
        return { there: null, seen: { ben: await ends(ben), ann: await ends(ann) } }
      }
      await row.locator('.bubble').click({ button: 'right' }); await ann.page.getByRole('menuitem', { name: 'Reply' }).click(); await ann.page.locator('.editing').waitFor({ timeout: 5000 })
      await type(ann, 'Yes, do'); await wait(1200)
      const answers = async () => (await until(async () => (await ann.page.locator('.editing').innerText().catch(() => '')).includes(text), 5000)) && (await box(ann)) === 'Yes, do'
      await ann.enter(second); await wait(800); await ann.enter(pair); const back = await answers()
      await ann.reload(); await until(async () => (await ann.look()).heading === 'home'); await ann.enter(pair); const later = await answers()
      // And whoever takes the answer back has no answer the next time either.
      await ann.button('Stop').click().catch(() => {}); await wait(1000); await ann.enter(second); await wait(500); await ann.enter(pair); await wait(1000)
      const stays = await ann.page.locator('.editing').count(); await ann.field.fill('')
      return { there: !back || !later || stays > 0, seen: { back: Boolean(back), later: Boolean(later), stays } }
    },
  },
  B432: {
    words: 'Someone writes an answer to a message from long ago, and the app is closed before they send it: afterwards the words are there, and nothing says any more what they answer',
    async run({ ben, pair: room }) {
      const first = `long ago ${Date.now()}`
      await ask(ben, 'timeline.open', { room }); await ask(ben, 'timeline.send', { room, text: first, mentions: [] })
      const its = async () => (await ask(ben, 'timeline.open', { room })).items?.find((one) => one.text === first)
      if (!(await until(async () => (await its())?.event, 20_000))) return { there: null, seen: 'it wasn’t sent' }
      const { event } = await its(); await many(ben, room, 90, 'after that')
      await ask(ben, 'timeline.save_draft', { room, text: `Still true, ${first}`, answers: event })
      await ben.crash(); await until(async () => (await ben.look()).heading === 'home'); await ben.enter(room)
      const shows = await until(async () => ben.page.locator('.editing').innerText().catch(() => ''), 8000)
      await ben.button('Send').click(); await wait(1500)
      const sent = await until(async () => (await ask(ben, 'timeline.open', { room })).items?.findLast((one) => one.text === `Still true, ${first}` && one.event), 20_000)
      return { there: !shows || sent?.reply?.event !== event, seen: { shows, reply: sent?.reply?.event, event } }
    },
  },
  B443: {
    words: 'Someone takes a reaction back on a line that hangs, and what they write next isn’t in the chat for half a minute',
    async run({ ann, pair: room }) {
      const text = `liked ${Date.now()}`; await ann.enter(room); await post(ann, room, text)
      const { event } = (await ann.messages()).findLast((one) => one.text === text)
      await ask(ann, 'timeline.react', { room, event, key: '👍' })
      const own = ann.page.locator('.message', { hasText: text }).last().locator('.reactions button')
      await own.waitFor({ timeout: 15_000 }); await wait(2500)
      ann.engine.line.set('hang')
      try {
        await own.click(); await wait(500)
        await type(ann, 'On my way'); await ann.page.keyboard.press('Enter')
        const since = Date.now(); const shows = await until(async () => (await texts(ann)).includes('On my way'), 12_000)
        return { there: !shows, seen: { after: Date.now() - since } }
      } finally { ann.engine.line.set('good') }
    },
  },
  B444: {
    words: 'Someone writes an answer and repairs an older message in the middle of it: afterwards the words are there, but they answer nothing any more',
    async run({ ann, ben, pair: room }) {
      const mark = Date.now(), asked = `question ${mark}`, older = `my typo ${mark}`
      await ann.enter(room); await post(ann, room, older); await ask(ben, 'timeline.send', { room, text: asked, mentions: [] })
      const row = (text) => ann.page.locator('.message', { hasText: text }).last()
      await row(asked).waitFor({ timeout: 20_000 })
      const menu = async (text, item) => { await row(text).locator('.bubble').click({ button: 'right' }); await ann.page.getByRole('menuitem', { name: item, exact: true }).click(); await wait(600) }
      const bar = () => ann.page.locator('.editing').innerText().catch(() => '')
      await menu(asked, 'Reply'); await type(ann, 'Yes, at nine')
      await menu(older, 'Edit'); await ann.page.keyboard.press('Escape'); await wait(500)
      const stopped = [await bar(), await box(ann)]
      await menu(older, 'Edit')
      // Emptied and saved: it has to say something.
      await ann.field.fill(''); await ann.button('Save').click(); const said = await until(async () => (await ann.look()).toasts?.length, 2000)
      await ann.field.fill(`${older} repaired`); await wait(500); await ann.button('Save').click(); await wait(800)
      const saved = [await bar(), await box(ann)]
      if (saved[1]) await ann.button('Send').click()
      const sent = await until(async () => (await ask(ann, 'timeline.open', { room })).items?.findLast((one) => one.text === 'Yes, at nine' && one.event), 20_000)
      const right = ([bar, words]) => bar.includes(asked) && words === 'Yes, at nine'
      return { there: !right(stopped) || !right(saved) || !said || !sent?.reply, seen: { stopped, saved, said: Boolean(said), reply: sent?.reply?.event } }
    },
  },
  B445: {
    words: 'An answer with a photo or a voice message answers nothing any more once somebody pressed “Cancel” or looked into another chat',
    async run({ ann, ben, pair: room, second }, c) {
      const asked = `show me ${Date.now()}`; await ann.enter(room); await ask(ben, 'timeline.send', { room, text: asked, mentions: [] })
      const row = ann.page.locator('.message', { hasText: asked }).last(); await row.waitFor({ timeout: 20_000 })
      const answer = async () => { await row.locator('.bubble').click({ button: 'right' }); await ann.page.getByRole('menuitem', { name: 'Reply' }).click(); await ann.page.locator('.editing').waitFor({ timeout: 5000 }) }
      const chosen = () => ann.page.getByTestId('files').setInputFiles(file(c, 'photo', 'answer1'))
      const earlier = new Set((await ask(ann, 'timeline.open', { room })).items?.map((one) => one.event))
      const newest = async (kind) => until(async () => (await ask(ann, 'timeline.open', { room })).items?.findLast((one) => one.own && one.type === kind && one.event && !earlier.has(one.event)), 30_000)
      await answer(); await type(ann, 'Yes, see the photo'); await chosen()
      await ann.button('Cancel').click(); await wait(500)
      const cancelled = await ann.page.locator('.editing').count()
      await ann.field.fill('')
      // The chat changes while the window for the photo is open, as after a tap on a notification.
      if (!cancelled) await answer()
      await chosen(); await ann.page.getByRole('dialog').waitFor({ timeout: 5000 })
      await ann.page.evaluate((id) => document.querySelector(`[data-room="${id}"]`).click(), second); await wait(1000)
      await ann.page.evaluate((id) => document.querySelector(`[data-room="${id}"]`).click(), room); await wait(1000)
      const waits = await ann.page.getByRole('dialog').count()
      if (waits) await ann.page.getByRole('dialog').getByRole('button', { name: 'Send' }).click()
      const photo = waits ? await newest('image') : undefined
      await wait(1500)
      if (!(await ann.page.locator('.editing').count())) await answer()
      await ann.button('Record a voice message').click(); await ann.page.getByText('Recording', { exact: true }).waitFor(); await wait(2500)
      await ann.page.locator(`[data-room="${second}"]`).click(); await wait(1200); await ann.page.locator(`[data-room="${room}"]`).click()
      const kept = await until(() => ann.page.getByText('Not sent', { exact: true }).count(), 5000)
      if (!kept) return { there: null, seen: 'the voice message wasn’t kept' }
      await wait(500); await ann.button('Send voice message').click()
      const voice = await newest('voice') ?? await newest('audio')
      return { there: !cancelled || (waits > 0 && !photo?.reply) || !voice?.reply, seen: { cancelled, waits, photo: photo?.reply?.event, voice: voice?.reply?.event } }
    },
  },
  B446: {
    words: 'A message that was read says “Sent” again once a later one has disappeared, and an answer to one that disappeared says “Message deleted”',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Short lived')
      const run = (g, command, args) => ask(g, command, { room, ...args })
      await ann.enter(room); await ben.enter(room)
      await post(ann, room, 'stays'); await until(async () => (await texts(ben)).includes('stays'), 15_000)
      const read = () => ann.page.locator('.message', { hasText: 'stays' }).first().locator('.meta .read').count()
      if (!(await until(read, 20_000))) return { there: null, seen: { never: 'read', ben: await ben.page.evaluate(() => [document.hasFocus(), document.visibilityState]), list: (await ben.rooms())?.find((one) => one.id === room), last: (await run(ben, 'timeline.open')).items?.slice(-2), own: (await run(ann, 'timeline.open')).items?.slice(-1), receipts: await ask(ben, 'account.receipts') } }
      await run(ann, 'rooms.change', { disappearing: 30 }); await until(async () => (await ann.page.locator('.disappears').count()) && (await ben.page.locator('.disappears').count()), 15_000)
      await post(ann, room, 'goes soon'); await until(async () => (await texts(ben)).includes('goes soon'), 15_000)
      const { event } = (await ann.messages()).findLast((one) => one.text === 'goes soon')
      await wait(2500)
      await run(ann, 'rooms.change', { disappearing: 0 }); await until(async () => !(await ben.page.locator('.disappears').count()), 15_000)
      await run(ann, 'timeline.send', { text: 'about that one', mentions: [], reply_to: event }); await until(async () => (await texts(ben)).includes('about that one'), 15_000)
      await until(async () => !(await texts(ann)).includes('goes soon') && !(await texts(ben)).includes('goes soon'), 45_000)
      // The server deletes it a little later, and the devices empty what they have.
      const quote = (g) => g.page.locator('.message', { hasText: 'about that one' }).last().locator('.quoted').innerText()
      const quotes = []
      for (let turn = 0; turn < 8; turn++) { await wait(2500); quotes.push(await quote(ann), await quote(ben)) }
      const still = await read()
      return { there: quotes.some((one) => !/disappeared/.test(one)) || !still, seen: { quotes: [...new Set(quotes)], still } }
    },
  },
  B447: {
    words: 'A message that was read says “Sent” again once the one behind it, which the other person has read too, has disappeared',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Read before')
      await ann.enter(room); await ben.enter(room)
      await post(ann, room, 'stays'); await until(async () => (await texts(ben)).includes('stays'), 15_000)
      const read = () => ann.page.locator('.message', { hasText: 'stays' }).first().locator('.meta .read').count()
      if (!(await until(read, 20_000))) return { there: null, seen: 'it was never read' }
      await ask(ann, 'rooms.change', { room, disappearing: 30 }); await until(async () => ann.page.locator('.disappears').count(), 15_000)
      await post(ann, room, 'goes soon'); await until(async () => (await texts(ben)).includes('goes soon'), 15_000); await wait(3000)
      await until(async () => !(await texts(ann)).includes('goes soon'), 45_000)
      const later = []
      for (let turn = 0; turn < 5; turn++) { later.push(await read()); await wait(1500) }
      return { there: later.includes(0), seen: { later } }
    },
  },
  B448: {
    words: 'In a group with two people of one name nobody sees in the list after “@” who is who, a repaired message names neither of them any more, and the list stays after sending',
    async run({ ann, ben, cleo }, c) {
      const other = cleo ?? Object.values(c.people).find((one) => one.id === 'cleo').gadgets[0]
      const before = await Promise.all([ben, other].map((g) => ask(g, 'account.profile')))
      const room = await c.together(ann.owner, [ben.owner, other.owner], 'Same names')
      try {
        for (const g of [ben, other]) await ask(g, 'account.set_profile', { name: 'Robin' })
        await ann.enter(room)
        const options = () => ann.page.locator('.suggestions button').allInnerTexts()
        const twins = await until(async () => { await ann.field.fill(''); await ann.field.pressSequentially('@Rob'); await wait(700); const all = await options(); return all.length === 2 && all }, 40_000, 2000)
        if (!twins) return { there: null, seen: { twins: await options() } }
        await ann.page.locator('.suggestions button').first().click(); await ann.field.pressSequentially('are you ther')
        await ann.button('Send').click()
        const row = ann.page.locator('.message', { hasText: 'are you ther' }).last(); await row.waitFor(); await settled(ann); await wait(1000)
        await row.locator('.bubble').click({ button: 'right' }); await ann.page.getByRole('menuitem', { name: 'Edit' }).click(); await wait(500)
        await ann.page.keyboard.type('e?'); await ann.button('Save').click(); await wait(1500)
        const named = await ann.page.locator('.message', { hasText: 'are you there?' }).last().locator('.mention').count()
        await ann.field.pressSequentially('thanks @Rob'); await wait(500); await ann.button('Send').click(); await wait(800)
        const stays = (await options()).length
        return { there: twins[0].trim() === twins[1].trim() || !named || stays > 0, seen: { twins, named, stays } }
      } finally { for (const [index, g] of [ben, other].entries()) await ask(g, 'account.set_profile', { name: before[index]?.name ?? '' }) }
    },
  },
  B449: {
    words: 'The address of a link with an umlaut can’t be copied, neither from its menu nor with the words around it',
    async run({ ann, pair: room }) {
      await ann.enter(room); await post(ann, room, 'Look: https://müller.example/a at nine')
      const link = ann.page.locator('.unclear-link').last(); await link.waitFor({ timeout: 10_000 })
      await link.click({ button: 'right' }); await wait(400)
      const copies = await ann.page.getByRole('menuitem', { name: 'Copy link' }).count(); await ann.page.keyboard.press('Escape'); await wait(300)
      const marked = await link.evaluate((one) => { getSelection().selectAllChildren(one.closest('.body')); const words = getSelection().toString(); getSelection().removeAllRanges(); return words })
      return { there: !copies || !marked.includes('müller.example'), seen: { copies, marked } }
    },
  },
  B464: {
    words: 'Someone blocks a person on a line that hangs, and what that person wrote until then counts as unread for ever',
    async run({ ann, ben, second }, c) {
      const other = ben.owner.user
      const chat = await c.together(ann.owner, [ben.owner], 'With one who writes much')
      const unread = async (room) => (await ask(ann, 'rooms.list')).rooms?.find((one) => one.id === room)?.unread
      await ann.enter(chat); await ben.enter(chat); await post(ben, chat, 'the first one'); await until(async () => (await texts(ann)).includes('the first one'), 15_000)
      await ann.enter(second); await wait(1500)
      const seen = []
      for (const turn of [1, 2]) {
        // Those are here already, and unread.
        for (let n = 1; n <= 3; n++) await post(ben, chat, `before ${turn}.${n}`)
        if (!(await until(async () => (await unread(chat)) >= 3, 15_000))) return { there: null, seen: { nothingArrived: turn, seen, unread: await unread(chat), texts: (await ask(ann, 'timeline.open', { room: chat })).items?.slice(-4).map((one) => one.text ?? one.kind) } }
        ann.engine.line.set('hang')
        const sent = []
        for (let n = 1; n <= 5; n++) { await post(ben, chat, `much ${turn}.${n}`); sent.push((await ben.messages()).at(-1).event) }
        for (const event of sent.slice(0, 2)) await ask(ben, 'timeline.delete', { room: chat, event })
        const block = ask(ann, 'people.block', { user: other, on: true })
        // The second time the app ends at that moment.
        if (turn === 1) { await wait(1500); ann.engine.line.set('good'); await block } else { await block; ann.engine.line.set('good'); await ann.crash(); await until(async () => (await ann.look()).heading === 'home') }
        await wait(6000); seen.push(await unread(chat))
        await ann.enter(chat); await wait(2500); await ann.enter(second); await wait(2500); seen.push(await unread(chat))
        await ask(ann, 'people.block', { user: other, on: false }); await wait(2500); seen.push(`unblocked ${await unread(chat)}`)
        await ann.enter(chat); await wait(2000); await ann.enter(second); await wait(1500); seen.push(await unread(chat))
      }
      return { there: seen.some((count) => count === undefined || count > 0), seen: { seen } }
    },
  },
  B427: {
    words: 'Someone types the address of their server, the password is wrong, and the app is closed meanwhile: it has forgotten the address',
    async run(_, c) {
      const g = (await c.blank('lena')).gadgets[0], field = (label) => g.page.getByLabel(label, { exact: true }), { url } = g.engine.line
      await g.button('I already have an account').click(); await field('Server').fill(url); await field('Username').fill('nobody-here'); await field('Password').fill('wrong password')
      await g.button('Sign in').click()
      if (!(await until(async () => g.page.locator('.field-error').count(), 20_000))) return { there: null, seen: { look: await g.look() } }
      await g.reload(); await g.button('Create account').waitFor({ timeout: 20_000 })
      const now = await until(async () => await field('Server').inputValue() || null, 5000) || ''
      return { there: now !== url, seen: { now, url } }
    },
  },
  B428: {
    words: 'Someone looks for a person on another server: they stand in the list like anyone, and then it says that their account can’t receive protected messages',
    async run({ ann }) {
      const said = await ask(ann, 'rooms.start_chat', { user: '@mia:elsewhere.example' })
      return { there: !/on another server/.test(said.error ?? ''), seen: said }
    },
  },
  B429: {
    words: 'Whoever types their whole address as the username, and no name, is called by that address',
    async run(_, c) {
      const g = (await c.blank('mei')).gadgets[0], name = `whole${Date.now() % 100000}`
      const field = (label) => g.page.getByLabel(label, { exact: true })
      await field('Server').fill(g.engine.line.url); await field('Username').fill(`@${name}:pqc.localhost`); await field('Password').fill(PASSWORD); await field('Again').fill(PASSWORD)
      await g.button('Create account').click(); await g.button('Create recovery key').waitFor({ timeout: 60_000 })
      const called = await until(async () => (await ask(g, 'account.profile'))?.name, 10_000)
      return { there: called !== name, seen: { called, profile: await ask(g, 'account.profile') } }
    },
  },
  B332: {
    words: 'Someone starts over without their recovery key and presses “Create recovery key” while the server is still slow: they’re asked for the password again, or read that the device isn’t approved',
    async run(_, c) {
      const { gadgets: [g] } = c.people.otto ?? await c.add('otto', ['phone']); let making
      g.engine.line.heard = (request) => { if (/\/device_signing\/upload/.test(request.url)) making ??= ask(g, 'trust.create_recovery') }
      try {
        const began = await ask(g, 'trust.start_over', { password: PASSWORD }), made = await making
        if (made?.recovery_key) { c.people.otto.key = made.recovery_key; await ask(g, 'trust.recovery_kept', { recovery_key: made.recovery_key }) }
        return { there: began?.error || !making ? null : !made.recovery_key, seen: { began, made: made?.error ?? 'made' } }
      } finally { g.engine.line.heard = undefined }
    },
  },
  B237: {
    words: 'The headset is pulled out in the middle of a call, there’s no other microphone, and the app doesn’t say that nobody hears the person any more',
    async run({ ann, cleo }, c) {
      const room = await c.together(ann.owner, [cleo.owner], 'Pulled out')
      try {
        await ann.enter(room); await cleo.enter(room)
        await cleo.page.evaluate(() => {
          const was = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices)
          window.took = []; window.gone = false; window.asItWas = () => { navigator.mediaDevices.getUserMedia = was }
          navigator.mediaDevices.getUserMedia = async (what) => { if (window.gone) throw new DOMException('Requested device not found', 'NotFoundError'); const stream = await was(what); window.took.push(...stream.getTracks()); return stream }
        })
        await ann.button('Video call').first().click()
        if (!(await until(async () => (await cleo.look()).incoming, 20_000))) return { there: null, seen: 'it didn’t ring' }
        await cleo.button('Answer').click()
        if (!(await until(async () => (await cleo.look()).call === 'on', 20_000))) return { there: null, seen: 'the call didn’t begin' }
        await wait(3000)
        const pull = async (kind, words) => {
          await cleo.page.evaluate((kind) => { window.gone = true; for (const track of window.took) if (track.kind === kind && track.readyState === 'live') { track.stop(); track.dispatchEvent(new Event('ended')) } }, kind)
          const off = await until(async () => (await cleo.button(kind === 'audio' ? 'Unmute' : 'Turn the camera on').count()) > 0, 8000)
          return { off: Boolean(off), said: Boolean(await until(async () => (await cleo.look()).toasts.some((one) => words.test(one.text)), 2000, 50)) }
        }
        const seen = { mic: await pull('audio', /microphone went off/), camera: await pull('video', /camera went off/) }
        // Who mutes by hand knows it.
        await cleo.page.evaluate(() => { window.gone = false }); await wait(6000)
        await cleo.button('Unmute').click(); await cleo.button('Mute').waitFor(); await wait(500); await cleo.button('Mute').click(); await wait(1000)
        seen.byHand = (await cleo.look()).toasts.map((one) => one.text)
        return { there: seen.mic.off && seen.camera.off ? !seen.mic.said || !seen.camera.said || seen.byHand.some((one) => /went off/.test(one)) : null, seen }
      } finally { await cleo.page.evaluate(() => window.asItWas?.()); for (const g of [ann, cleo]) if ((await g.look()).call) await g.button('Leave the call').first().click().catch(() => {}) }
    },
  },
  B235: {
    words: 'The line breaks for a moment while a new account is made with an invitation code: the next try says that the code doesn’t work, and it’s used up',
    async run(_, c) {
      const { world } = c, more = join(world.dir, 'synapse', 'more.yaml'), before = readFileSync(more, 'utf8')
      const g = (await c.blank('mei')).gadgets[0]
      const ask = (command, args) => g.page.evaluate(([command, args]) => window.ear.run(command, args).then(() => 'done', (error) => error.message), [command, args])
      try {
        await world.stopServer()
        writeFileSync(more, `${before}\nregistration_requires_token: true\n`)
        const db = new DatabaseSync(world.db)
        for (const code of ['firstcode', 'nextcode', 'thirdcode']) db.prepare('INSERT OR REPLACE INTO registration_tokens (token, uses_allowed, pending, completed, expiry_time) VALUES (?, 1, 0, 0, NULL)').run(code)
        db.close()
        await world.startServer(); await wait(1000)
        const make = (username, invite_code, password = 'a good long one 1') => ask('account.register', { server: g.engine.line.url, username, password, invite_code })
        const none = await make('withcode'), wrong = await make('withcode', 'nosuchcode')
        g.engine.line.counts.codes = 0; g.engine.line.set('code')
        const lost = await make('withcode', 'firstcode'); g.engine.line.set('good')
        const again = lost === 'done' ? lost : await make('withcode', ' firstcode ')
        // The same for the last answer, when the account is made already.
        const h = (await c.blank('kofi')).gadgets[0]
        const last = (invite_code) => h.page.evaluate((args) => window.ear.run('account.register', args).then(() => 'done', (error) => error.message), { server: h.engine.line.url, username: 'codelast', password: 'a good long one 2', invite_code })
        h.engine.line.set('unheard'); const unheard = await last('nextcode'); h.engine.line.set('good')
        const afterwards = unheard === 'done' ? unheard : await last('nextcode')
        // And with another name, because somebody thinks that it was the name.
        const i = (await c.blank('tom')).gadgets[0], third = (username) => i.page.evaluate((args) => window.ear.run('account.register', args).then(() => 'done', (error) => error.message), { server: i.engine.line.url, username, password: 'a good long one 3', invite_code: 'thirdcode' })
        i.engine.line.counts.codes = 0; i.engine.line.set('code'); const first = await third('onename'); i.engine.line.set('good'); const other = first === 'done' ? first : await third('othername')
        const seen = { none, wrong, lost, again, unheard, afterwards, first, other }
        return { there: /asks for an invite code/.test(none) && /doesn’t work/.test(wrong) && /reached/.test(lost) ? again !== 'done' || afterwards !== 'done' || other !== 'done' : null, seen }
      } finally { await world.stopServer(); writeFileSync(more, before); await world.startServer() }
    },
  },
  B234: {
    words: 'In a call the app says “Encrypted end to end” of someone whose key never came, as long as they’re silent',
    async run({ ann, cleo }, c) {
      const room = await c.together(ann.owner, [cleo.owner], 'A quiet call')
      const shield = () => ann.page.evaluate(() => ({ said: Boolean(document.querySelector('[data-testid=call-protected]')), waits: /Waiting for the key/.test(document.querySelector('.call')?.textContent ?? ''), on: document.querySelector('.call')?.dataset.status === 'on' }))
      try {
        await ann.enter(room); await cleo.enter(room); await ann.button('Voice call').first().click()
        if (!(await until(async () => (await cleo.look()).incoming, 20_000))) return { there: null, seen: 'it didn’t ring' }
        cleo.engine.line.set('nokeys'); const lost = cleo.engine.line.counts.lost
        await cleo.button('Answer').click()
        const looks = []
        for (const from = Date.now(); Date.now() - from < 12_000; await wait(40)) { const now = await shield(); if (now.on) looks.push(now) }
        const thrown = cleo.engine.line.counts.lost - lost
        cleo.engine.line.set('good')
        const after = await until(async () => (await shield()).said, 40_000)
        const seen = { looks: looks.length, wrong: looks.filter((one) => one.said).length, waits: looks.filter((one) => one.waits).length, thrown, after: Boolean(after) }
        return { there: thrown && looks.length > 20 ? seen.wrong > 0 || !after : null, seen }
      } finally { cleo.engine.line.set('good'); for (const g of [ann, cleo]) if ((await g.look()).call) await g.button('Leave the call').first().click().catch(() => {}) }
    },
  },
  B231: {
    words: 'The clock of someone’s phone is late: they leave a group, are invited again and find a row of messages that this device can’t open',
    async run({ ann, ben }, c) {
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => error.message), [command, args])
      const late = async (seconds) => {
        await ben.engine.kill(); ben.engine.clock(seconds)
        ben.skew = seconds; await ben.page.addInitScript((late) => window.shiftClock(late), seconds * 1000)
        await ben.engine.up(); await ben.reload(); await until(async () => (await ben.look()).heading === 'home', 60_000)
      }
      const room = await c.together(ann.owner, [ben.owner], 'Here again')
      try {
      await late(-420)
      for (const text of ['first', 'second', 'third']) await ask(ann, 'timeline.send', { room, text, mentions: [] })
      await ben.enter(room)
      const read = await until(async () => (await ben.messages()).some((one) => one.text === 'third'), 20_000)
      await ben.home(); await ask(ben, 'rooms.leave', { room })
      await until(async () => !(await ben.rooms()).some((one) => one.id === room), 20_000); await wait(6000)
      await ask(ann, 'rooms.invite', { room, user: ben.owner.user })
      await until(async () => (await ben.rooms()).some((one) => one.id === room && one.invited), 20_000)
      await ask(ben, 'rooms.accept', { room }); await wait(1500)
      await ask(ann, 'timeline.send', { room, text: 'welcome back', mentions: [] })
      await ben.enter(room)
      const back = await until(async () => (await ben.messages()).some((one) => one.text === 'welcome back'), 30_000)
      for (let k = 0; k < 4; k++) { await ask(ben, 'timeline.older', { room }); await wait(500) }
      await wait(2000)
      const shown = (await ben.messages()).map((one) => one.text)
      return { there: read && back ? shown.some((text) => /doesn’t have the key|around the time you were added/.test(text)) : null, seen: { read: Boolean(read), back: Boolean(back), shown } }
      } finally { await late(0) }
    },
  },
  B204: {
    words: 'Whoever leaves a group and is invited again finds a row of messages that this device can’t open',
    async run({ ann, ben }, c) {
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => error.message), [command, args])
      const room = await c.together(ann.owner, [ben.owner], 'Here again')
      for (const text of ['first', 'second', 'third']) await ask(ann, 'timeline.send', { room, text, mentions: [] })
      await ben.enter(room)
      const read = await until(async () => (await ben.messages()).some((one) => one.text === 'third'), 20_000)
      await ben.home(); await ask(ben, 'rooms.leave', { room })
      await until(async () => !(await ben.rooms()).some((one) => one.id === room), 20_000); await wait(6000)
      await ask(ann, 'rooms.invite', { room, user: ben.owner.user })
      await until(async () => (await ben.rooms()).some((one) => one.id === room && one.invited), 20_000)
      await ask(ben, 'rooms.accept', { room }); await wait(1500)
      await ask(ann, 'timeline.send', { room, text: 'welcome back', mentions: [] })
      await ben.enter(room)
      const back = await until(async () => (await ben.messages()).some((one) => one.text === 'welcome back'), 30_000)
      for (let k = 0; k < 4; k++) { await ask(ben, 'timeline.older', { room }); await wait(500) }
      await wait(2000)
      const shown = (await ben.messages()).map((one) => one.text)
      return { there: read && back ? shown.some((text) => /doesn’t have the key|around the time you were added/.test(text)) : null, seen: { read: Boolean(read), back: Boolean(back), shown } }
    },
  },
  B205: {
    words: 'When the app ends right after a message came or changed, the search never learns of it',
    async run({ ann, ben }, c) {
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => error.message), [command, args])
      const finds = async (word) => { const said = await ask(ann, 'timeline.search', { query: word }); return (said.results ?? said).filter?.((one) => JSON.stringify(one).includes(word)).length ?? said }
      const room = await c.together(ann.owner, [ben.owner], 'In the end')
      await ask(ben, 'timeline.open', { room })
      await ask(ben, 'timeline.send', { room, text: 'the kettle', mentions: [] })
      const began = await until(async () => (await finds('kettle')) === 1, 15_000)
      // What came is on the disk, but not in the search yet.
      ann.engine.fullDisk('search'); await wait(300)
      const item = (await ask(ben, 'timeline.open', { room })).items.find((one) => one.text === 'the kettle')
      await ask(ben, 'timeline.edit', { room, event: item.event, transaction: item.transaction, text: 'the ladder', mentions: [] })
      await ask(ben, 'timeline.send', { room, text: 'the barrel', mentions: [] })
      await wait(3000)
      await ann.engine.kill(); ann.engine.fullDisk(false); await ann.engine.up(); await ann.reload()
      await until(async () => (await ann.look()).heading === 'home', 20_000)
      const now = async () => ({ kettle: await finds('kettle'), ladder: await finds('ladder'), barrel: await finds('barrel') })
      const right = (one) => one.kettle === 0 && one.ladder === 1 && one.barrel === 1
      await until(async () => right(await now()), 15_000)
      const found = await now()
      return { there: began ? !right(found) : null, seen: { began, found } }
    },
  },
  B206: {
    words: 'What came while a device had no connection isn’t searched there, and a message deleted meanwhile stays, when the chat was read elsewhere',
    async run({ ben }, c) {
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => error.message), [command, args])
      const finds = async (word) => { const said = await ask(away, 'timeline.search', { query: word }); return (said.results ?? said).filter?.((one) => JSON.stringify(one).includes(word)).length ?? said }
      const owner = await c.add('jude', ['desktop', 'phone']), [other, away] = owner.gadgets
      const room = await c.together(owner, [ben.owner], 'Meanwhile')
      await ask(ben, 'timeline.open', { room })
      const say = (text) => ask(ben, 'timeline.send', { room, text, mentions: [] })
      await say('the lantern'); const began = await until(async () => (await finds('lantern')) === 1, 15_000)
      away.engine.line.set('cut')
      const item = (await ask(ben, 'timeline.open', { room })).items.find((one) => one.text === 'the lantern')
      await ask(ben, 'timeline.delete', { room, event: item.event, transaction: item.transaction })
      for (const word of ['saddle', 'thimble', 'walnut']) await say(`the ${word}`)
      await other.enter(room); await until(async () => (await other.messages()).some((one) => one.text === 'the walnut'), 20_000); await wait(2500)
      away.engine.line.set('good')
      const newest = await until(async () => (await finds('walnut')) === 1, 40_000)
      const there = async () => ({ lantern: await finds('lantern'), saddle: await finds('saddle'), thimble: await finds('thimble') })
      await until(async () => { const now = await there(); return now.lantern === 0 && now.saddle === 1 && now.thimble === 1 }, 12_000)
      const now = await there()
      return { there: began && newest ? now.lantern !== 0 || now.saddle !== 1 || now.thimble !== 1 : null, seen: { began, newest, now } }
    },
  },
  B207: {
    words: 'Someone has a message that can’t be sent and is invited to the group again: the list of chats shows nothing of what is said there from then on',
    async run({ ann, ben }, c) {
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => ({ error: error.message })), [command, args])
      const room = await c.together(ann.owner, [ben.owner], 'Out and in')
      const row = async () => (await ben.rooms())?.find((one) => one.id === room)
      await ask(ann, 'timeline.open', { room }); await ask(ann, 'timeline.send', { room, text: 'before', mentions: [] })
      const began = await until(async () => (await row())?.preview?.content.text === 'before', 20_000)
      await ben.enter(room)
      ben.engine.line.set('cut')
      await ben.field.fill('too late'); await ben.field.press('Enter'); await wait(1000)
      await ask(ann, 'rooms.remove', { room, user: ben.owner.user })
      ben.engine.line.set('good')
      const failed = await until(async () => (await row())?.preview?.state === 'failed', 40_000)
      await ben.home()
      await ask(ann, 'rooms.invite', { room, user: ben.owner.user })
      const invited = await until(async () => (await row())?.invited, 20_000)
      await ask(ben, 'rooms.accept', { room }); await until(async () => !(await row())?.invited, 20_000); await wait(1500)
      const back = (await row())?.preview ?? null
      await ask(ann, 'timeline.open', { room }); await ask(ann, 'timeline.send', { room, text: 'after', mentions: [] })
      const after = await until(async () => (await row())?.preview?.content.text === 'after', 12_000)
      return { there: began && failed && invited ? !after : null, seen: { began, failed, invited, back: back?.content?.text ?? back?.content?.kind ?? back, after } }
    },
  },
  B208: {
    words: 'Someone has just signed in on a second device, and a message comes whose key only the first one gets: the list of chats shows nothing of it there until they open the chat',
    async run({ ann }, c) {
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => ({ error: error.message })), [command, args])
      const newest = (room) => async (g) => { const one = (await g.rooms())?.find((one) => one.id === room); return one?.invited ? 'invited' : one && (one.preview?.content.text ?? 'nothing') }
      const seen = {}
      // Whether the key goes to the new device depends on how soon the message is there.
      for (const name of ['nora', 'rosa', 'sina', 'tess']) {
        const [first, other] = (await c.add(name, ['desktop', 'phone'])).gadgets
        const { room } = await ask(ann, 'rooms.start_group', { name: `For ${name}`, people: [first.owner.user] }), shown = newest(room)
        await until(async () => (await shown(first)) === 'invited', 20_000, 50); await ask(first, 'rooms.accept', { room })
        await until(async () => !['invited', undefined].includes(await shown(other)), 20_000, 30)
        await ask(ann, 'timeline.open', { room }); await ask(ann, 'timeline.send', { room, text: 'the first word', mentions: [] })
        if (!(await until(async () => (await shown(first)) === 'the first word', 20_000))) return { there: null, seen: 'the message didn’t come' }
        const from = Date.now()
        seen[name] = (await until(async () => (await shown(other)) === 'the first word', 20_000)) ? Date.now() - from : 'never'
        if (seen[name] === 'never') break
      }
      return { there: Object.values(seen).includes('never'), seen }
    },
  },
  B209: {
    words: 'The question whether a new device is someone’s own goes away when they press Escape twice, and about the next device they aren’t asked at all',
    async run({ ann }) {
      const { page } = ann, asks = page.locator('dialog[open]', { hasText: 'Did you add th' })
      // The app asks an hour after it saw the device, so the engine's word comes from here.
      const added = (names) => page.evaluate((names) => window.ear.say('app.state', { ...window.ear.state, new_devices: names.map((name) => ({ id: name, mark: name, name, at: Date.now() - 4_000_000 })) }), names)
      try {
        await ann.home(); await added(['Phone A'])
        // The engine can say how things stand right after that, and it knows of no such device.
        if (!(await until(async () => { if (await asks.isVisible()) return true; await added(['Phone A']); return false }, 15_000, 500))) return { there: null, seen: 'the question didn’t come' }
        for (let k = 0; k < 4; k++) { await page.keyboard.press('Escape'); await wait(150) }
        const stays = await until(() => asks.isVisible(), 2000)
        await added(['Phone A', 'Phone B'])
        const next = await until(() => asks.filter({ hasText: 'Phone B' }).isVisible(), 5000)
        return { there: !stays || !next, seen: { stays: Boolean(stays), next: Boolean(next) } }
      } finally { await added([]) }
    },
  },
  B210: {
    words: 'When the line breaks again, or the app is closed, while it fetches what came without a connection, that’s never fetched: the search doesn’t find it, and a message deleted meanwhile stays',
    async run({ ben }, c) {
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => error.message), [command, args])
      const owner = c.people.karl ?? (await c.add('karl', ['desktop', 'phone'])), [other, away] = owner.gadgets, seen = {}
      const finds = async (word) => { const said = await ask(away, 'timeline.search', { query: word }); return (said.results ?? said).filter?.((one) => JSON.stringify(one).includes(word)).length ?? said }
      for (const [how, first, ...words] of [['line', 'lantern', 'saddle', 'thimble', 'walnut'], ['closed', 'ladder', 'kettle', 'marble', 'pillow']]) {
        const room = await c.together(owner, [ben.owner], `Broken off ${how}`), newest = words.at(-1)
        await ask(ben, 'timeline.open', { room })
        const say = (text) => ask(ben, 'timeline.send', { room, text, mentions: [] })
        await say(`the ${first}`); if (!(await until(async () => (await finds(first)) === 1, 15_000))) return { there: null, seen: 'the first message didn’t come' }
        away.engine.line.set('cut')
        const item = (await ask(ben, 'timeline.open', { room })).items.find((one) => one.text === `the ${first}`)
        await ask(ben, 'timeline.delete', { room, event: item.event, transaction: item.transaction })
        for (const word of words) await say(`the ${word}`)
        await other.enter(room); await until(async () => (await other.messages()).some((one) => one.text === `the ${newest}`), 20_000); await wait(2500)
        away.engine.line.set('nohistory')
        if (!(await until(async () => (await finds(newest)) === 1, 40_000))) return { there: null, seen: 'the newest message didn’t come' }
        await wait(1500); if (how === 'closed') await away.crash(100)
        away.engine.line.set('good')
        const there = async () => Object.fromEntries(await Promise.all([first, ...words].map(async (word) => [word, await finds(word)])))
        const right = (now) => now[first] === 0 && words.every((word) => now[word] === 1)
        await until(async () => right(await there()), 45_000); seen[how] = await there()
        seen[how].right = right(seen[how])
      }
      return { there: !seen.line.right || !seen.closed.right, seen }
    },
  },
  B211: {
    words: 'Someone who is taken out of a group in the middle of a call sits in the call for up to 20 seconds more, and nothing says why it’s silent',
    async run({ ann, cleo }, c) {
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => ({ error: error.message })), [command, args])
      const room = await c.together(ann.owner, [cleo.owner], 'A short call'), took = []
      try {
        await ann.enter(room); await cleo.enter(room); await ann.button('Voice call').first().click()
        if (!(await until(async () => (await cleo.look()).incoming, 20_000))) return { there: null, seen: 'it didn’t ring' }
        await cleo.button('Answer').click()
        if (!(await until(async () => (await cleo.look()).call === 'on', 20_000))) return { there: null, seen: 'the call didn’t begin' }
        // The app looks every 20 seconds in any case, and from the last change on.
        await wait(4000); await ask(ann, 'rooms.remove', { room, user: cleo.owner.user })
        const from = Date.now(); await until(async () => !(await cleo.look()).call, 25_000, 50); took.push(Date.now() - from)
        const { toasts } = await cleo.look()
        return { there: took[0] > 8000, seen: { took, toasts } }
      } finally { for (const g of [ann, cleo]) if ((await g.look()).call) await g.button('Leave the call').first().click().catch(() => {}) }
    },
  },
  B215: {
    words: 'With the keyboard alone an emoji takes up to 150 presses of Tab: the arrow keys do nothing there',
    async run({ ann, pair }) {
      const { page } = ann
      const at = () => page.evaluate(() => document.activeElement?.textContent?.trim() || document.activeElement?.getAttribute('aria-label') || document.activeElement?.tagName)
      await ann.enter(pair); await ann.field.fill(''); await ann.field.focus()
      const press = async (...keys) => { for (const key of keys) { await page.keyboard.press(key); await wait(60) } }
      await press('Tab')
      if ((await at()) !== 'Emoji') return { there: null, seen: await at() }
      await press('Enter'); await wait(200)
      const first = await at(); await press('ArrowRight', 'ArrowDown')
      const second = await at(); await press('ArrowUp')
      const third = await at(); await press('Escape'); await wait(200)
      const after = await at(); await press('Enter'); await wait(200); await press('ArrowRight')
      const picked = await at(); await press('Enter'); await wait(300)
      const text = await ann.field.inputValue(); await ann.field.fill(''); await ann.tidy()
      const seen = { first, second, third, after, picked, text }
      return { there: !(first !== 'Emoji' && second !== first && third !== second && after === 'Emoji' && picked && text === picked), seen }
    },
  },
  B216: {
    words: 'Two people share their screens in a call: each sees only their own, and nobody can look at the second one',
    async run({ ann, cleo }, c) {
      const both = [ann, cleo]
      const large = (g) => g.page.evaluate(() => { const tile = document.querySelector('.tile.large'), video = tile?.querySelector('video.contain'); return video?.videoWidth ? tile.dataset.user : null })
      for (const g of both) await g.app.evaluate(({ session, desktopCapturer }) => session.defaultSession.setDisplayMediaRequestHandler((_, done) => desktopCapturer.getSources({ types: ['screen'] }).then(([screen]) => done({ video: screen }))))
      const room = await c.together(ann.owner, [cleo.owner], 'Two screens'), why = []
      const hear = (said) => { if (/Sharing|isn’t shared yet|egotiat/.test(said.text())) why.push(said.text().slice(0, 300)) }
      for (const g of both) g.page.on('console', hear)
      try {
        await ann.enter(room); await cleo.enter(room); await ann.button('Voice call').first().click()
        if (!(await until(async () => (await cleo.look()).incoming, 20_000))) return { there: null, seen: 'it didn’t ring' }
        await cleo.button('Answer').click()
        if (!(await until(async () => (await cleo.look()).call === 'on', 20_000))) return { there: null, seen: 'the call didn’t begin' }
        await cleo.button('Share your screen').click()
        if (!(await until(async () => (await large(ann)) === cleo.owner.user, 20_000))) return { there: null, seen: 'the first screen didn’t come' }
        await ann.button('Share your screen').click(); if (!(await until(() => ann.button('Stop sharing').isVisible(), 25_000))) return { there: null, seen: { why } }
        await wait(1500)
        const right = await until(async () => (await large(ann)) === cleo.owner.user && (await large(cleo)) === ann.owner.user, 15_000)
        return { there: !right, seen: { ann: await large(ann), cleo: await large(cleo) } }
      } finally { for (const g of both) g.page.off('console', hear); for (const g of both) if ((await g.look()).call) await g.button('Leave the call').first().click().catch(() => {}) }
    },
  },
  B217: {
    words: 'Someone leaves a group and is asked back a moment later: each of their devices makes the server forget the group again, and an invitation that comes at that moment never shows',
    async run({ ann }, c) {
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => ({ error: error.message })), [command, args])
      const { gadgets: [other, second] } = await c.add('kofi', ['phone', 'desktop'])
      const room = await c.together(ann.owner, [other.owner], 'Asked back')
      const has = (g) => async () => (await g.rooms())?.some((one) => one.id === room), asked = []
      if (!(await until(has(second), 20_000))) return { there: null, seen: 'the second device doesn’t have the group' }
      try {
        for (const g of [other, second]) g.engine.line.heard = (request) => { if (/\/forget(\?|$)/.test(request.url)) asked.push(g.name) }
        await ask(other, 'rooms.leave', { room })
        if (!(await until(async () => !(await has(second)()), 40_000))) return { there: null, seen: 'the group stays on the second device' }
        await wait(1500); await ask(ann, 'rooms.invite', { room, user: other.owner.user })
        const came = await until(async () => (await second.rooms())?.find((one) => one.id === room)?.invited && (await other.rooms())?.find((one) => one.id === room)?.invited, 20_000)
        return { there: !came || asked.length !== 1, seen: { asked, came: Boolean(came) } }
      } finally { for (const g of [other, second]) g.engine.line.heard = undefined }
    },
  },
  B218: {
    words: 'An admin with a bad connection makes two people admins, one after the other: only the second one stays an admin, and a role that someone gave up comes back',
    async run({ ann, ben, cleo }, c) {
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => ({ error: error.message })), [command, args])
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], 'Three admins')
      const admins = async (g) => (await ask(g, 'rooms.info', { room })).people?.filter((one) => one.admin).map((one) => one.user_id.slice(1).split(':')[0]).sort().join(' ')
      const both = await until(async () => (await ask(ann, 'rooms.info', { room })).people?.length === 3, 20_000)
      if (!both) return { there: null, seen: 'someone is missing' }
      try {
        // Everything works but what others do, so this device doesn't hear of its own changes either.
        ann.engine.line.set('nonews'); await wait(300)
        const said = [await ask(ann, 'rooms.set_role', { room, user: ben.owner.user, admin: true }), await ask(ann, 'rooms.set_role', { room, user: cleo.owner.user, admin: true })]
        const all = await until(async () => (await admins(cleo)) === 'ann ben cleo', 8000), first = await admins(cleo)
        ann.engine.line.set('good'); await until(async () => (await admins(ann)) === (await admins(cleo)), 15_000)
        // Cleo steps down. Ann doesn't hear of that and does something else to the list.
        ann.engine.line.set('nonews'); await wait(300); said.push(await ask(cleo, 'rooms.set_role', { room, user: cleo.owner.user, admin: false }))
        await until(async () => !(await admins(cleo)).includes('cleo'), 8000)
        said.push(await ask(ann, 'rooms.set_role', { room, user: ben.owner.user, admin: false }))
        const right = await until(async () => (await admins(cleo)) === 'ann', 8000)
        return { there: !all || !right, seen: { said, first, last: await admins(cleo) } }
      } finally { ann.engine.line.set('good') }
    },
  },
  B219: {
    words: 'One of two admins gives the role up, and the other one leaves before their app has heard of it: the group is left without an admin for good',
    async run({ ann, ben, cleo }, c) {
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => ({ error: error.message })), [command, args])
      const room = await c.together(cleo.owner, [ann.owner, ben.owner], 'Two admins')
      const admins = async (g) => (await ask(g, 'rooms.info', { room })).people?.filter((one) => one.admin).map((one) => one.user_id.slice(1).split(':')[0]).sort().join(' ')
      try {
        const said = [await ask(cleo, 'rooms.set_role', { room, user: ann.owner.user, admin: true })]
        if (!(await until(async () => (await admins(ann)) === 'ann cleo' && (await admins(cleo)) === 'ann cleo', 20_000))) return { there: null, seen: said }
        cleo.engine.line.set('nonews'); await wait(300)
        said.push(await ask(ann, 'rooms.set_role', { room, user: ann.owner.user, admin: false }))
        if (!(await until(async () => (await admins(ben)) === 'cleo', 10_000))) return { there: null, seen: said }
        said.push(await ask(cleo, 'rooms.leave', { room }))
        await until(async () => (await ask(ben, 'rooms.info', { room })).people?.length === 2, 10_000)
        const right = await until(async () => (await admins(ben)) === 'ann', 5000)
        return { there: !right, seen: { said, now: await admins(ben) } }
      } finally { cleo.engine.line.set('good') }
    },
  },
  B220: {
    words: 'An admin can press “No longer admin” for another admin and for whoever made the group, and the server never lets them',
    async run({ ann, ben, cleo }, c) {
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => ({ error: error.message })), [command, args])
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], 'Three of a kind')
      for (const one of [ben, cleo]) await ask(ann, 'rooms.set_role', { room, user: one.owner.user, admin: true })
      if (!(await until(async () => (await ask(cleo, 'rooms.info', { room })).people?.filter((one) => one.admin).length === 3, 20_000))) return { there: null, seen: 'not all are admins' }
      const offers = async (g, who) => {
        await g.enter(room); await g.button('Chat details').first().click(); const row = g.page.locator('.details .person', { hasText: who.owner.user }).first()
        await row.click(); await g.page.getByRole('menuitem', { name: 'Send a message' }).waitFor({ timeout: 8000 })
        const there = await g.page.getByRole('menuitem', { name: 'No longer admin' }).count(); await g.page.keyboard.press('Escape'); await wait(400); await g.button('Close details').first().click(); await wait(400); return there
      }
      const seen = { another: await offers(cleo, ben), maker: await offers(cleo, ann), lower: await offers(ann, ben) }
      return { there: seen.another > 0 || seen.maker > 0 || seen.lower !== 1, seen }
    },
  },
  B221: {
    words: 'Someone leaves a group on one device and scrolls up in it on the other one, which hasn’t heard of it: the app doesn’t understand what the server says, and the group goes on as if they were in it',
    async run({ ann }, c) {
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => ({ error: error.message })), [command, args])
      const { gadgets: [phone, desk] } = c.people.ravi ?? (await c.add('ravi', ['phone', 'desktop']))
      const room = await c.together(ann.owner, [phone.owner], 'Scrolled up'), row = async () => (await desk.rooms())?.find((one) => one.id === room)
      try {
        // This device gets the newest ones only, and what came before them stays at the server.
        await until(row, 20_000); desk.engine.line.set('nonews')
        await ask(ann, 'timeline.open', { room }); for (let n = 1; n <= 60; n++) await ask(ann, 'timeline.send', { room, text: `line ${n}`, mentions: [] })
        desk.engine.line.set('nohistory')
        if (!(await until(async () => (await row())?.preview?.content.text === 'line 60', 40_000))) return { there: null, seen: 'not all came' }
        await ask(desk, 'timeline.open', { room }); desk.engine.line.set('nonews')
        await ask(phone, 'rooms.leave', { room }); await wait(300)
        const said = await ask(desk, 'timeline.older', { room })
        if (!said?.error) return { there: null, seen: said }
        // It stays to be read, because only the server says so.
        const gone = await until(async () => { const one = await row(); return !one || one.over }, 6000)
        return { there: !gone || said.error.includes('['), seen: { said, gone: Boolean(gone) } }
      } finally { desk.engine.line.set('good') }
    },
  },
  B222: {
    words: 'A file or photo is sent while the disk is full, and the app only says “Failed sending attachment”',
    async run({ ann, pair }) {
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => ({ error: error.message })), [command, args])
      await ann.enter(pair); await wait(500)
      const send = (name) => ask(ann, 'timeline.send_file', { room: pair, name, mime: 'application/octet-stream', data: Buffer.alloc(300_000, 7).toString('base64') })
      const before = await until(async () => { const one = await send('before.bin'); return !one?.error && one }, 20_000, 500)
      if (!before) return { there: null, seen: await send('before.bin') }
      ann.engine.fullDisk(true)
      const said = []; try { for (let n = 0; n < 3; n++) said.push(await send(`full ${n}.bin`)) } finally { ann.engine.fullDisk(false) }
      const refused = said.filter((one) => one?.error)
      // A slow machine hears of the space a moment later.
      const after = await until(async () => { const one = await send('after.bin'); return !one?.error && one }, 15_000, 500) || await send('after.bin')
      return { there: refused.length ? refused.some(({ error }) => !/no space left/.test(error)) || Boolean(after?.error) : null, seen: { said, after } }
    },
  },
  B223: {
    words: 'The disk is full at the first message to someone, and the app says that they have no device and may have signed out everywhere',
    async run({ ann }, c) {
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => ({ error: error.message })), [command, args])
      const tom = (c.people.tom ?? (await c.add('tom', ['phone']))).gadgets[0], room = await c.together(ann.owner, [tom.owner])
      await ask(ann, 'timeline.open', { room }); ann.engine.fullDisk(true)
      const said = []; try { for (let n = 0; n < 3; n++) said.push(await ask(ann, 'timeline.send', { room, text: `full ${n}`, mentions: [] })) } finally { ann.engine.fullDisk(false) }
      const refused = said.filter((one) => one?.error)
      return { there: refused.length ? refused.some(({ error }) => !/no space left/.test(error)) : null, seen: said }
    },
  },
  B224: {
    words: 'Someone writes while this person’s disk is full, and from then on starting a chat gives no answer; leaving a group only says that it couldn’t be saved',
    async run({ ann, ben }, c) {
      const ask = (who, command, args = {}) => Promise.race([wait(16_000).then(() => ({ error: 'no answer' })), who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => ({ error: error.message })), [command, args])])
      const tim = (c.people.tim ?? (await c.add('tim', ['desktop']))).gadgets[0]
      const room = await c.together(ann.owner, [tim.owner, ben.owner], 'Full disk'), seen = {}
      const invited = (await ask(tim, 'rooms.start_group', { name: 'Come in', people: [ann.owner.user] })).room
      await until(async () => (await ann.rooms())?.find((one) => one.id === invited)?.invited, 15_000)
      await ask(tim, 'timeline.open', { room }); ann.engine.fullDisk(true)
      try {
        // Its key reaches the device, and can't be saved.
        await ask(tim, 'timeline.send', { room, text: 'the first', mentions: [] }); await wait(3000)
        seen.accept = await ask(ann, 'rooms.accept', { room: invited })
        seen.group = await ask(ann, 'rooms.start_group', { name: 'Not now', people: [tim.owner.user] })
        seen.start = await ask(ann, 'rooms.start_chat', { user: tim.owner.user }); seen.leave = await ask(ann, 'rooms.leave', { room })
      } finally { ann.engine.fullDisk(false) }
      // With space again, everything goes on.
      seen.opens = await until(async () => { const said = await ask(ann, 'timeline.open', { room }); return said.items?.some((one) => one.text === 'the first') }, 20_000) === true
      // The server lets nobody make many chats in a short time.
      for (let tries = 0; tries < 3; tries++) { const said = await ask(ann, 'rooms.start_chat', { user: tim.owner.user }); seen.after = said.room ? 'started' : said.error; if (!/Too many/.test(seen.after)) break; await wait(21_000) }
      return { there: !['group', 'start', 'leave'].every((one) => /no space left/.test(seen[one]?.error)) || !seen.opens || seen.after !== 'started', seen }
    },
  },
  B225: {
    words: 'A contact’s identity changed while messages to them waited for the connection. The person says that it’s fine, and the messages stay “Not sent” all the same',
    async run({ ann }, c) {
      const ask = (who, command, args = {}) => who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => ({ error: error.message })), [command, args])
      const uma = (c.people.uma ?? (await c.add('uma', ['phone']))).gadgets[0], room = await c.together(ann.owner, [uma.owner]), { page } = ann
      const states = () => page.evaluate(() => [...document.querySelectorAll('.message')].filter((one) => /waits/.test(one.textContent)).map((one) => one.innerText.replace(/\s+/g, ' ')))
      await ann.enter(room); ann.engine.line.set('cut'); await wait(400)
      try {
        for (const text of ['one waits', 'two waits']) { await ann.field.fill(text); await ann.button('Send').click() }
        if (!(await until(async () => (await states()).length === 2, 20_000))) return { there: null, seen: { written: await states() } }
        await ask(uma, 'trust.start_over', { password: 'correct horse battery 42' })
        uma.owner.key = (await ask(uma, 'trust.create_recovery')).recovery_key; await ask(uma, 'trust.recovery_kept', { recovery_key: uma.owner.key })
      } finally { ann.engine.line.set('good') }
      const refused = await until(async () => { const all = await states(); return all.length === 2 && all.every((one) => /Not sent/.test(one)) }, 40_000)
      if (!refused) return { there: null, seen: { went: await states() } }
      await page.getByRole('button', { name: 'I asked them' }).click()
      const came = await until(async () => { const { items = [] } = await ask(uma, 'timeline.open', { room }); return ['one waits', 'two waits'].every((text) => items.some((one) => one.text === text)) }, 15_000) === true
      return { there: !came, seen: { came, states: await states() } }
    },
  },
  B227: {
    words: 'While the server is started again behind its gate, the app says of whoever gets a first message that they may have signed out everywhere, and a change of the chat waits without an answer',
    async run({ ann }, c) {
      const ask = (who, command, args = {}) => who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => ({ error: error.message })), [command, args])
      const vera = (c.people.vera ?? (await c.add('vera', ['phone']))).gadgets[0], room = await c.together(ann.owner, [vera.owner]), seen = {}
      await ann.enter(room); await wait(1500); ann.engine.line.set('gate')
      try {
        const from = Date.now(), pin = ask(ann, 'rooms.change', { room, topic: 'at the gate' }).then((said) => { seen.pin = [said?.error ?? 'changed', Date.now() - from] })
        await ann.field.fill('written at the gate'); await ann.button('Send').click(); await wait(2500)
        seen.toasts = (await ann.look()).toasts.map((one) => one.text); seen.offline = await until(async () => (await ann.look()).offline, 5000) === true
        await Promise.race([pin, wait(9000)]); seen.pin ??= 'no answer'
      } finally { ann.engine.line.set('good') }
      seen.came = await until(async () => (await ask(vera, 'timeline.open', { room })).items?.some((one) => one.text === 'written at the gate'), 25_000) === true
      return { there: seen.toasts.some((one) => /signed out/.test(one)) || seen.pin === 'no answer' || !/reached/.test(seen.pin[0]) || !seen.came, seen }
    },
  },
  B228: {
    words: 'A computer has no microphone, or another app holds it, and the app says to allow it, which helps nobody',
    async run({ ann, ben, pair }) {
      const { page } = ann, seen = {}
      const without = (name) => page.evaluate((name) => { const media = MediaDevices.prototype; media.before ??= media.getUserMedia; media.getUserMedia = function (want) { return name ? Promise.reject(new DOMException('no', name)) : media.before.call(this, want) } }, name)
      const said = (what) => until(async () => (await ann.look()).toasts.map((one) => one.text).find((one) => what.test(one)), 8000)
      await ann.enter(pair)
      try {
        await without('NotFoundError'); await ann.button('Record a voice message').click(); seen.none = await said(/microphone/); await wait(1000)
        await without('NotReadableError'); await ann.button('Voice call').first().click(); seen.busy = await said(/doesn’t answer|so that the others/)
        await without('NotAllowedError'); await ann.button('Unmute').click(); seen.refused = await said(/settings/)
      } finally { await without(null); if ((await ann.look()).call) await ann.button('Leave the call').first().click(); await until(async () => !(await ben.look()).incoming, 10_000) }
      return { there: !/No microphone was found/.test(seen.none) || !/Another app/.test(seen.busy) || !/may not use the microphone/.test(seen.refused), seen }
    },
  },
  B229: {
    words: 'Android never asks whether the app may show notifications, so messages and calls stay silent, and the settings say that they’re on',
    async run({ ann, ben, pair: room }) {
      const { page } = ann
      const ask = (one, command, args) => one.page.evaluate(([command, args]) => window.ear.run(command, args).then(() => 'done', (error) => error.message), [command, args])
      await page.evaluate(() => {
        window.asked = 0
        window.before = { agent: Object.getOwnPropertyDescriptor(navigator, 'userAgent'), Notification: window.Notification }
        Object.defineProperty(navigator, 'userAgent', { configurable: true, value: 'Mozilla/5.0 (Linux; Android 15) Chrome' })
        document.hasFocus = () => true
        localStorage.removeItem('notifications-asked')
        window.Notification = class { static permission = 'default'; static requestPermission = async () => { window.asked++; return (this.permission = 'denied') } }
      })
      const seen = {}
      try {
        await ask(ben, 'timeline.open', { room }); await ask(ben, 'timeline.send', { room, text: `Hello ${Date.now()}`, mentions: [] })
        await until(async () => page.evaluate(() => window.asked > 0), 10_000)
        await ask(ben, 'timeline.send', { room, text: `Again ${Date.now()}`, mentions: [] }); await wait(2500)
        seen.asked = await page.evaluate(() => window.asked)
        await ann.button('Settings').first().click(); await page.getByText('Notifications', { exact: true }).first().click()
        seen.on = await page.getByRole('switch', { name: 'Show notifications' }).getAttribute('aria-checked')
      } finally { await page.evaluate(() => { delete navigator.userAgent; delete document.hasFocus; window.Notification = window.before.Notification }); await page.keyboard.press('Escape'); await page.keyboard.press('Escape') }
      return { there: seen.asked !== 1 || seen.on !== 'false', seen }
    },
  },
  B212: {
    words: 'Someone blocks a person whose messages in a group they haven’t read: nobody sees those messages any more, but the group counts them as unread for ever',
    async run({ ann }, c) {
      const ask = (who, command, args) => who.page.evaluate(([command, args]) => window.ear.run(command, args).then((said) => said ?? 'done', (error) => ({ error: error.message })), [command, args])
      // People whom no other test needs unblocked.
      const pest = (c.people.pia ?? (await c.add('pia', ['desktop']))).gadgets[0], friend = (c.people.finn ?? (await c.add('finn', ['desktop']))).gadgets[0], seen = {}
      const room = await c.together(ann.owner, [pest.owner, friend.owner], 'With a pest'), other = await c.together(ann.owner, [friend.owner], 'Without')
      const row = async () => { const one = (await ann.rooms())?.find((one) => one.id === room); return one && { unread: one.unread, words: one.preview?.content?.text ?? one.preview?.content?.kind ?? null } }
      const say = async (who, text) => { await ask(who, 'timeline.open', { room }); await ask(who, 'timeline.send', { room, text, mentions: [] }) }
      try {
        await ann.enter(other)
        await say(friend, 'hello there'); await say(pest, 'one'); await say(pest, 'two'); await say(pest, 'three')
        if (!(await until(async () => (await row())?.unread === 4, 20_000))) return { there: null, seen: { before: await row() } }
        await ask(ann, 'people.block', { user: pest.owner.user, on: true })
        await until(async () => { const now = await row(); return now.unread === 1 }, 10_000); seen.blocked = await row()
        await say(friend, 'are you there?'); await until(async () => (await row()).unread === 2, 10_000); seen.more = await row()
        await ann.enter(room); await wait(1500); await ann.enter(other); await until(async () => (await row()).unread === 0, 10_000); seen.read = await row()
        return { there: seen.blocked.unread !== 1 || seen.more.unread !== 2 || seen.read.unread !== 0, seen }
      } finally { await ask(ann, 'people.block', { user: pest.owner.user, on: false }) }
    },
  },
  B466: {
    words: 'A new device that is approved with pictures can’t open what was written before, and nothing older than the last messages of a chat ever comes to it by itself',
    async run({ ann }, c) {
      const vera = c.people.vera ?? await c.add('vera', ['desktop']), desk = vera.gadgets[0], seen = {}
      const room = await c.together(ann.owner, [vera], `At the lake ${Date.now() % 1000}`), word = `heron${Date.now() % 10_000}`
      await ask(ann, 'timeline.open', { room }); await ask(desk, 'timeline.open', { room })
      const say = (text) => ask(ann, 'timeline.send', { room, text, mentions: [] })
      await say(`The ${word} came back`)
      for (let n = 1; n <= 70; n++) await say(`Day ${n} at the lake`)
      await until(async () => (await ask(desk, 'timeline.open', { room })).items?.some((one) => one.text === 'Day 70 at the lake'), 30_000)
      const third = await c.another(vera, 'small', `vera-new-${Date.now() % 1000}`, false)
      const last = (g) => g.page.locator('dialog.dialog[open]').last(), compares = (g) => g.page.getByTestId('emoji').count()
      await third.button('Use another device').click()
      if (!(await until(() => last(desk).getByRole('button', { name: 'Start', exact: true }).count(), 40_000))) return { there: null, seen: { step: 'nobody asks the first device', words: await Promise.all([desk, third].map(async (g) => (await g.page.locator('body').innerText()).slice(-500))) } }
      await desk.button('Start').click(); await until(async () => (await compares(desk)) && compares(third), 40_000)
      await desk.button('They match').click(); await third.button('They match').click()
      if (!(await until(async () => (await ask(third, 'app.state')).protection?.device_approved, 40_000))) return { there: null, seen: { step: 'not approved' } }
      const start = Date.now()
      seen.backup = Boolean(await until(async () => (await ask(third, 'app.state')).protection?.backup, 20_000)); seen.keyAfter = Date.now() - start
      for (let n = 0; n < 3 && await third.page.locator('dialog.dialog[open]').count(); n++) { await last(third).getByRole('button', { name: 'Close' }).first().click().catch(() => {}); await wait(400) }
      // Nobody opens the chat there. The search only knows what is on the device.
      const field = third.page.locator('.chat-list input[type=search]')
      const finds = async () => { await field.fill(''); await wait(100); await field.fill(word); return until(() => third.page.locator('.chat-list .chat-row', { hasText: word }).count(), 2500) }
      seen.found = Boolean(await until(finds, 60_000)); seen.foundAfter = Date.now() - start; await field.fill('')
      const items = (await ask(third, 'timeline.open', { room })).items ?? []
      for (let n = 0; n < 6; n++) await ask(third, 'timeline.older', { room })
      const all = (await ask(third, 'timeline.open', { room })).items ?? items
      seen.closed = all.filter((one) => one.kind === 'undecryptable').length
      return { there: !seen.backup || !seen.found || seen.closed > 0, seen }
    },
  },
  B467: {
    words: 'An invitation that was accepted on the phone still stands on the computer, which hears nothing at the moment. “Decline” there deletes the chat, on the phone as well',
    async run({ ann }, c) {
      const wanda = c.people.wanda ?? await c.add('wanda', ['desktop', 'phone']), [desk, phone] = wanda.gadgets, seen = {}
      const made = await ask(ann, 'rooms.start_group', { name: 'Garden party', people: [wanda.user] }), room = made.room
      const has = async (g) => (await ask(g, 'rooms.list')).rooms?.find((one) => one.id === room)
      if (!(await until(async () => (await has(desk))?.invited && (await has(phone)), 20_000))) return { there: null, seen: { made, desk: await has(desk) } }
      await desk.home().catch(() => {}); const invite = desk.page.getByTestId('invite').filter({ hasText: 'Garden party' }); await invite.waitFor({ timeout: 10_000 })
      desk.engine.line.set('nonews')
      try {
        await ask(phone, 'rooms.accept', { room }); await ask(phone, 'timeline.open', { room }); await ask(phone, 'timeline.send', { room, text: 'I’ll bring the cake', mentions: [] }); await wait(1500)
        seen.stillThere = await invite.count(); if (!seen.stillThere) return { there: null, seen }
        await invite.getByRole('button', { name: 'Decline' }).click(); await wait(3000)
      } finally { desk.engine.line.set('good') }
      await wait(6000)
      const after = async (g) => { const one = await has(g); return one ? (one.invited ? 'invited' : 'there') : 'gone' }
      Object.assign(seen, { desk: await after(desk), phone: await after(phone), words: await desk.page.getByText('You accepted this invitation on another device').count() })
      return { there: seen.desk !== 'there' || seen.phone !== 'there', seen }
    },
  },
  B468: {
    words: 'Someone answers a call on the phone, and their computer lists it as a missed one that nobody has read. “Decline” there a moment later ends the call',
    async run({ ann }, c) {
      const xena = c.people.xena ?? await c.add('xena', ['desktop', 'phone']), [desk, phone] = xena.gadgets, room = await c.together(ann.owner, [xena]), seen = {}
      await ask(ann, 'timeline.open', { room }); await ask(ann, 'timeline.send', { room, text: 'One moment', mentions: [] })
      await ask(desk, 'timeline.open', { room }); await phone.home().catch(() => {}); await phone.enter(room); await wait(1500); await phone.home().catch(() => {}); await desk.home().catch(() => {}); await wait(500)
      const row = async () => (await ask(desk, 'rooms.list')).rooms?.find((one) => one.id === room)
      await until(async () => !(await row())?.unread, 10_000)
      await ann.enter(room); await ann.button('Voice call').first().click()
      const rings = (g) => g.page.getByTestId('incoming')
      if (!(await until(async () => (await rings(desk).count()) && (await rings(phone).count()), 15_000, 50))) return { there: null, seen }
      await rings(phone).getByRole('button', { name: 'Answer', exact: true }).first().click()
      // On a slow machine it goes on connecting for a while, and nobody can know yet that they answered.
      const there = async (g) => (await ask(g, 'calls.members', { room })).members?.length === 2
      await until(async () => (await phone.look()).call && (await ann.look()).call && (await there(desk)) && (await there(ann)), 30_000, 50)
      const note = (await ask(desk, 'timeline.open', { room })).items?.findLast((one) => one.kind === 'call')
      if (note) await ask(desk, 'calls.decline', { room, event: note.event })
      await wait(3000); seen.goesOn = Boolean((await ann.look()).call && (await phone.look()).call)
      seen.unread = await until(async () => { const one = await row(); return one?.unread === 0 && 'none' }, 6000) || (await row())?.unread
      await phone.button('Leave the call').first().click().catch(() => {}); await ann.button('Leave the call').first().click({ timeout: 2000 }).catch(() => {})
      await wait(2000); seen.missed = await desk.page.locator('.chat-row', { hasText: 'Missed voice call' }).count()
      const words = await (async () => { await desk.enter(room); await wait(1500); return desk.page.locator('.timeline').innerText() })(); seen.declined = /declined/.test(words)
      return { there: !note ? null : !seen.goesOn || seen.unread !== 'none' || seen.missed > 0 || seen.declined, seen }
    },
  },
  B469: {
    words: 'A message is half changed on the computer and then changed on the phone. The next “Edit” on the computer brings the old words back, and saving them undoes the newer change',
    async run({ ann, second }, c) {
      const yves = c.people.yves ?? await c.add('yves', ['desktop', 'phone']), [desk, phone] = yves.gadgets, room = await c.together(ann.owner, [yves], `Where we meet ${Date.now() % 1000}`), seen = {}
      await ask(desk, 'timeline.open', { room }); await desk.enter(room); const said = await ask(desk, 'timeline.send', { room, text: 'We meet at seven', mentions: [] })
      const event = await until(async () => (await desk.messages()).findLast((one) => one.text === 'We meet at seven')?.event, 40_000)
      if (!event) return { there: null, seen: { said, messages: (await desk.messages()).slice(-3), items: (await ask(desk, 'timeline.open', { room })).items?.slice(-3) } }
      await desk.menu(event, 'Edit'); await wait(300); await type(desk, 'We meet at seven in the gar'); await wait(300)
      const other = await c.together(yves, [ann.owner], 'Elsewhere'); await desk.enter(other); await wait(600)
      await ask(phone, 'timeline.open', { room }); await until(async () => (await ask(phone, 'timeline.open', { room })).items?.some((one) => one.event === event), 10_000)
      await ask(phone, 'timeline.edit', { room, event, item: event, text: 'We meet at nine', mentions: [] })
      await desk.enter(room); await until(async () => (await desk.messages()).some((one) => one.text === 'We meet at nine'), 15_000)
      await desk.menu(event, 'Edit'); await wait(500); seen.box = await box(desk); await desk.page.keyboard.press('Escape')
      return { there: seen.box !== 'We meet at nine', seen }
    },
  },
  B470: {
    words: 'A chat is read without a connection, and marked as unread on another device after that. Back online, the first device takes the mark away',
    async run({ ann }, c) {
      const { lena, first, away } = await twoDevices(c), room = await c.together(ann.owner, [lena], `Marked ${Date.now() % 1000}`), seen = {}
      const say = (text) => ask(ann, 'timeline.send', { room, text, mentions: [] })
      // Neither of them has the chat on the screen, where it would count as read by itself.
      for (const g of [first, away]) { await g.crash(); await until(async () => (await g.look()).heading === 'home', 30_000) }
      await ask(ann, 'timeline.open', { room }); await say('Read me'); const row = async (g) => (await ask(g, 'rooms.list')).rooms?.find((one) => one.id === room)
      const event = await until(async () => (await ask(away, 'timeline.open', { room })).items?.findLast((one) => one.text === 'Read me')?.event, 15_000)
      if (!event || !(await until(async () => (await row(first))?.unread, 20_000))) return { there: null, seen: { event, first: await row(first) } }
      away.engine.line.set('cut'); await wait(2500)
      seen.read = await ask(away, 'timeline.read', { room, event }).then(() => 'read', (error) => error?.code ?? String(error)); await wait(500)
      await ask(first, 'rooms.mark_unread', { room, on: true }); seen.marked = await until(async () => (await row(first))?.marked_unread, 8000)
      away.engine.line.set('good'); await wait(8000)
      seen.first = (await row(first))?.marked_unread; seen.away = (await row(away))?.marked_unread
      return { there: !seen.marked ? null : !seen.first, seen }
    },
  },
  B471: {
    words: 'Whoever is blocked on one device still stands there with their invitation on the other',
    async run({ cleo }, c) {
      const { lena, first, away } = await twoDevices(c), seen = {}
      const { room } = await ask(cleo, 'rooms.start_group', { name: 'Come in', people: [lena.user] }); if (!room) return { there: null, seen }
      const has = async (g) => Boolean((await ask(g, 'rooms.list')).rooms?.find((one) => one.id === room))
      if (!(await until(async () => (await has(first)) && (await has(away)), 20_000))) return { there: null, seen }
      away.engine.line.set('cut'); await wait(1500)
      await ask(first, 'people.block', { user: cleo.owner.user, on: true }); await until(async () => !(await has(first)), 10_000)
      away.engine.line.set('good'); await until(async () => !(await has(away)), 40_000)
      Object.assign(seen, { first: await has(first), away: await has(away) })
      await ask(first, 'people.block', { user: cleo.owner.user, on: false })
      return { there: seen.first || seen.away, seen }
    },
  },
  B472: {
    words: 'After many calls that nobody sees in the chat, it opens nearly empty, and there’s nothing to scroll that would bring the older messages',
    async run({ ann, ben, second }, c) {
      const room = await c.together(ben.owner, [ann.owner], 'Many short calls'), seen = {}
      await ask(ben, 'timeline.open', { room })
      for (let n = 1; n <= 30; n++) await ask(ben, 'timeline.send', { room, text: `Older ${n}`, mentions: [] })
      for (let n = 1; n <= 30; n++) { await ask(ben, 'calls.join', { room, video: false }); await ask(ben, 'calls.leave') }
      await ask(ben, 'timeline.send', { room, text: 'The newest', mentions: [] })
      await until(async () => (await ask(ann, 'rooms.list')).rooms?.find((one) => one.id === room)?.preview?.content?.text === 'The newest', 30_000)
      await ann.enter(second); await wait(500); await ann.crash(); await until(async () => (await ann.look()).heading === 'home'); await ann.enter(room); const from = Date.now()
      seen.count = await until(async () => { const all = (await ann.messages()).length; return all >= 15 && all }, 8_000) || (await ann.messages()).length; seen.after = Date.now() - from
      // Calls show by now. What fills the window can be scrolled, and that brings the rest.
      const view = ann.page.locator('.timeline'); seen.scrolls = await view.evaluate((one) => one.scrollHeight > one.clientHeight + 1)
      if (seen.count < 15 && seen.scrolls) { const { x, y } = await view.boundingBox(); await ann.page.mouse.move(x + 200, y + 200); await until(async () => { await ann.page.mouse.wheel(0, -900); return (seen.count = (await ann.messages()).length) >= 15 }, 20_000, 300) }
      return { there: seen.count < 15, seen }
    },
  },
  B475: {
    words: 'A call doesn’t ring when the news of the chat are far behind, though the ring itself has arrived',
    async run({ ann, ben, pair }) {
      const line = ben.engine.line, seen = {}
      line.late = { path: /\/sync\?/, body: /"conn_id":"room-list"/, ms: 45_000 }
      try {
        // What was asked before is still answered in time.
        await wait(1500)
        seen.warm = await ask(ann, 'calls.join', { room: pair, video: false }).then(() => true); await ask(ann, 'calls.leave'); await wait(3000)
        await ask(ann, 'calls.join', { room: pair, video: false }); const from = Date.now()
        const rings = await until(async () => (await ben.look()).incoming, 25_000, 200); seen.after = rings ? Date.now() - from : null
        await wait(5000); seen.goesOn = Boolean((await ben.look()).incoming)
        if (seen.goesOn) {
          await ben.button('Answer').first().click({ timeout: 5000 })
          seen.both = await until(async () => (await ask(ann, 'calls.members', { room: pair })).members?.length === 2, 20_000)
          await wait(8000); seen.stays = await ben.button('Leave the call').first().isVisible()
        }
        return { there: !seen.goesOn || !seen.both || !seen.stays, seen }
      } finally { line.late = null; line.set('moved'); for (const g of [ann, ben]) await ask(g, 'calls.leave').catch(() => {}); await until(async () => !(await ben.look()).incoming, 20_000) }
    },
  },
  B476: {
    words: 'A message arrives while the phone’s disk is full, and the server goes away right after that: the message never shows on the phone',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Full ${Date.now() % 1000}`), seen = { missing: [] }
      const say = (text) => ask(ann, 'timeline.send', { room, text, mentions: [] })
      await ask(ann, 'timeline.open', { room }); await say('Begin')
      const has = async (text) => (await ask(ben, 'timeline.open', { room })).items?.some((one) => one.text === text)
      if (!(await until(() => has('Begin'), 20_000))) return { there: null, seen }
      const sent = []
      for (let round = 1; round <= Number(process.env.NACRE_ROUNDS ?? 4); round++) {
        // Whoever comes or goes makes new keys, which can't be saved then either.
        if (round > 1) await ask(ann, round % 2 ? 'rooms.remove' : 'rooms.invite', { room, user: cleo.owner.user }).catch((error) => { seen.asked = error?.code ?? String(error) })
        ben.engine.fullDisk(true); await wait(500 * round)
        for (let n = 1; n <= 4 + round; n++) { sent.push(`Round ${round}, ${n}`); await say(sent.at(-1)); await wait(1500) }
        await c.world.stopServer(); await wait(1500)
        ben.engine.fullDisk(false); await wait(1000); await c.world.startServer()
        sent.push(`Round ${round}, after`); await until(() => say(sent.at(-1)).then(() => true, () => false), 20_000)
        // A chat opens with its newest messages, so each round is looked at right away.
        let missing = []
        await until(async () => { missing = []; for (const text of sent) if (!(await has(text))) missing.push(text); return !missing.length }, 40_000)
        seen.missing.push(...missing); sent.length = 0
      }
      return { there: seen.missing.length > 0, seen }
    },
  },
  B477: {
    words: 'The server is in trouble, or wants fewer requests: a button turns for up to 15 minutes, and nothing says why',
    async run({ ann, group }) {
      const seen = {}
      for (const mode of ['ill', 'toofast']) {
        ann.engine.line.set(mode); const from = Date.now()
        const said = await Promise.race([ask(ann, 'rooms.change', { room: group, topic: `Where we meet, ${mode}` }).then((said) => said.error ?? 'done'), wait(25_000).then(() => 'nothing')])
        seen[mode] = [said.split('\n')[0].slice(0, 160), Math.round((Date.now() - from) / 1000)]; ann.engine.line.set('good')
      }
      await ask(ann, 'rooms.change', { room: group, topic: '' })
      return { there: !/has a problem/.test(seen.ill[0]) || !/Too many tries/.test(seen.toofast[0]), seen }
    },
  },
  B478: {
    words: '“Create group” on a line that breaks for a while: the app says that the server can’t be reached, and pressing again makes the group a second time',
    async run({ ann, ben }) {
      const line = ann.engine.line, name = `Twice ${Date.now() % 10_000}`, seen = {}, make = () => ask(ann, 'rooms.start_group', { name, people: [ben.owner.user] }).then((said) => said.error ?? 'made')
      // The server makes it, its answer gets lost, and no news come for a while.
      line.set('nonews'); line.refuse = /\/sync(\?|$)/; line.set('unheard')
      seen.first = await make(); line.set('good'); line.refuse = null; seen.second = await make(); await wait(3000)
      seen.groups = (await ask(ann, 'rooms.list')).rooms.filter((one) => one.name === name).length
      return { there: seen.first === 'made' ? null : seen.groups !== 1 || seen.second !== 'made', seen }
    },
  },
  B479: {
    words: '“Leave group” breaks off in the middle: the person is still in it, and the others can’t write there any more',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], `Half gone ${Date.now() % 1000}`), seen = {}
      for (const g of [ann, ben]) await ask(g, 'timeline.open', { room }); await ask(ann, 'timeline.send', { room, text: 'Who stays?', mentions: [] }); await wait(2000)
      ben.engine.line.refuse = /\/rooms\/[^/]+\/leave/; setTimeout(() => { ben.engine.line.refuse = null }, 9000)
      seen.left = await ask(ben, 'rooms.leave', { room }).then((said) => said.error ?? 'left'); await wait(2000)
      seen.wrote = await ask(ann, 'timeline.send', { room, text: 'Go on', mentions: [] }).then((said) => said.error ?? 'sent')
      return { there: seen.left !== 'left' || seen.wrote !== 'sent', seen }
    },
  },
  B480: {
    words: 'A film that this system can’t play is a black window without a word',
    async run({ ann, ben, pair }, c) {
      await ann.enter(pair); await ann.page.getByTestId('files').setInputFiles(file(c, 'video', 'unknown1')); await ann.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click()
      await ben.enter(pair); const film = ben.page.locator('.timeline .picture-button').last(); await film.waitFor({ timeout: 20_000 }); await wait(1000); await film.click()
      const video = ben.page.locator('.viewer video'); await video.waitFor({ timeout: 15_000 })
      await video.evaluate((one) => one.dispatchEvent(new Event('error')))
      const says = await until(() => ben.page.locator('.viewer').getByText('can’t show this file').count(), 3000)
      await ben.page.locator('.viewer').getByRole('button', { name: 'Close' }).click(); await ann.tidy()
      return { there: !says, seen: { says: Boolean(says) } }
    },
  },
  B481: {
    words: 'A message is given a reaction and changed while the server is away: the change never arrives',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Changed ${Date.now() % 1000}`), seen = {}
      await ann.enter(room); await ben.enter(room); await ask(ann, 'timeline.send', { room, text: 'Begin', mentions: [] }); await wait(1500)
      const items = async (g) => (await ask(g, 'timeline.open', { room })).items ?? []
      for (const [name, before] of [['sent', 2500], ['just sent', 150], ['on its way', 0], ['unsent', -500]]) {
        if (before < 0) { await c.world.killServer(); await wait(-before) }
        const text = `First words, ${name}`
        await ask(ann, 'timeline.send', { room, text, mentions: [] }); await wait(Math.max(0, before))
        if (before >= 0) await c.world.killServer()
        const mine = await until(async () => (await items(ann)).findLast((one) => one.text === text), 5000)
        if (!mine) { seen[name] = 'not there'; await c.world.startServer(); continue }
        const about = { room, event: mine.event ?? undefined, transaction: mine.transaction ?? undefined }
        seen[name] = [mine.state ?? null]
        await ask(ann, 'timeline.react', { ...about, key: '👍' }).catch((error) => seen[name].push(`react: ${error.message?.slice(0, 60)}`)); await wait(1500)
        await ask(ann, 'timeline.edit', { ...about, text: `New words, ${name}`, mentions: [] }).catch((error) => seen[name].push(`edit: ${error.message?.slice(0, 60)}`))
        await wait(4000); await c.world.startServer()
        for (const g of [ann, ben]) seen[name].push(Boolean(await until(async () => (await g.messages()).some((one) => one.text === `New words, ${name}`), 25_000, 300)))
      }
      return { there: Object.values(seen).some((one) => !Array.isArray(one) || one.includes(false)), seen }
    },
  },
  B490: {
    words: 'A quote shows the words from before a change when the message that it quotes is further up, and stays as it was when that one is changed again',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Quoted ${Date.now() % 1000}`)
      const say = (g, text, more = {}) => ask(g, 'timeline.send', { room, text, mentions: [], ...more })
      await ann.enter(room); await ben.enter(room); await say(ann, 'Meet at 5')
      const first = (await until(async () => (await ask(ben, 'timeline.open', { room })).items?.find((one) => one.text === 'Meet at 5' && one.event), 15_000))?.event
      if (!first) return { there: null, seen: 'the first message didn’t come' }
      await ask(ann, 'timeline.edit', { room, event: first, text: 'Meet at 6', mentions: [] }); await wait(800)
      for (let n = 1; n <= 260; n++) await say(ann, `in between ${n}`)
      await until(async () => (await ben.rooms())?.find((one) => one.id === room)?.preview?.content.text === 'in between 260', 90_000)
      const answered = await say(ben, 'Fine with me', { reply_to: first }); await wait(1500)
      await ben.home(); await ben.reload(); await until(async () => (await ben.look()).heading === 'home', 30_000); await ben.enter(room)
      const quote = ben.page.locator('.message', { hasText: 'Fine with me' }).locator('.quoted')
      const says = async (words) => { await until(async () => (await quote.innerText().catch(() => '')).includes(words), 10_000, 100); return quote.innerText().catch((error) => error.message.slice(0, 80)) }
      const after = await says('Meet at 6'), loaded = (await texts(ben)).includes('Meet at 6')
      await ask(ann, 'timeline.edit', { room, event: first, text: 'Meet at 7', mentions: [] })
      const later = await says('Meet at 7')
      return { there: answered.error || loaded ? null : !/Meet at 6/.test(after) || !/Meet at 7/.test(later), seen: { answered: answered.error, loaded, after, later } }
    },
  },
  B491: {
    words: 'A message that was read is changed without a connection, and it still says “Read”, though everyone else has the old words',
    async run({ ann, ben, pair }) {
      await ann.enter(pair); await ben.enter(pair)
      const text = `As it was ${Date.now() % 1000}`; await ask(ann, 'timeline.send', { room: pair, text, mentions: [] })
      const row = (words) => ann.page.locator('.message', { hasText: words }).last()
      const marks = (words) => row(words).locator('svg[aria-label]').evaluateAll((all) => all.map((one) => one.getAttribute('aria-label'))).then((all) => all.join(' '))
      if (!await until(async () => /Read/.test(await marks(text)), 20_000)) return { there: null, seen: 'ben didn’t read it' }
      const { event } = (await ask(ann, 'timeline.open', { room: pair })).items.findLast((one) => one.text === text)
      ann.engine.line.set('cut')
      let away, back
      try {
        void ask(ann, 'timeline.edit', { room: pair, event, text: `${text}, but better`, mentions: [] })
        await until(async () => await row(`${text}, but better`).count(), 10_000); await wait(3000); away = await marks('but better')
      } finally { ann.engine.line.set('good') }
      await until(async () => /Read|Sent/.test(await marks('but better')), 40_000); back = await marks('but better')
      return { there: !/Waiting|Sending/.test(away) || /Waiting|Sending/.test(back), seen: { away, back } }
    },
  },
  B492: {
    words: 'Without a connection since the start, a message that is over still stands in the list of chats. And once everything has disappeared, a chat that was used today goes down the list with “You joined”',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Short words ${Date.now() % 1000}`)
      // On a slow machine the app alone needs half a minute to start again.
      await wait(3000); await ask(ann, 'rooms.change', { room, disappearing: 70 }); await wait(1500)
      await ask(ann, 'timeline.send', { room, text: 'gone in a moment', mentions: [] }); const sent = Date.now()
      const row = async () => (await ben.rooms())?.find((one) => one.id === room)
      if (!await until(async () => (await row())?.preview?.content.text === 'gone in a moment', 20_000)) return { there: null, seen: 'it didn’t come' }
      let away, back
      ben.engine.line.set('cut')
      try {
        await ben.engine.kill(); await ben.engine.up(); await ben.reload(); await until(async () => (await ben.look()).heading === 'home', 60_000)
        const before = (await row())?.preview?.content
        await wait(Math.max(0, sent + 76_000 - Date.now())); away = [before?.text, (await row())?.preview?.content]
      } finally { ben.engine.line.set('good') }
      await wait(12_000); back = await row()
      const seen = { away, back: back?.preview?.content, age: back && Math.round((Date.now() - back.at) / 1000) }
      return { there: away[0] !== 'gone in a moment' ? null : away[1]?.kind !== 'disappeared' || back?.preview?.content.kind !== 'disappeared' || seen.age > 160, seen }
    },
  },
  B493: {
    words: 'Someone is blocked, or their keys changed: “Reply” is still offered on their messages, and nothing happens when it’s pressed',
    async run({ ann, ben, pair }) {
      await ask(ben, 'timeline.send', { room: pair, text: 'answer me', mentions: [] }); await ask(ann, 'timeline.send', { room: pair, text: 'my own words', mentions: [] })
      await ann.enter(pair); const own = ann.page.locator('.message', { hasText: 'my own words' }).last(); await own.waitFor()
      const offered = async () => { await own.hover(); return own.locator('.message-tools').getByRole('button', { name: 'Reply', includeHidden: true }).count() }
      const before = await offered(); let during
      try { await ask(ann, 'people.block', { user: ben.owner.user, on: true }); await ann.page.getByText(/^You blocked/).waitFor({ timeout: 10_000 }); during = await offered() } finally { await ask(ann, 'people.block', { user: ben.owner.user, on: false }) }
      await ann.field.waitFor({ timeout: 15_000 }); const after = await offered()
      return { there: before && after ? during > 0 : null, seen: { before, during, after } }
    },
  },
  B494: {
    words: 'Two messages come while someone reads further up, and are deleted again: the button to the end still says 2',
    async run({ ann, ben, pair }) {
      await ann.enter(pair); for (let n = 1; n <= 30; n++) await ask(ben, 'timeline.send', { room: pair, text: `to scroll ${n}`, mentions: [] })
      await until(async () => (await texts(ann)).includes('to scroll 30'), 30_000); await wait(800)
      await ann.page.locator('.timeline').hover(); await ann.page.mouse.wheel(0, -900); await wait(800)
      for (const text of ['one too many', 'two too many']) await ask(ben, 'timeline.send', { room: pair, text, mentions: [] })
      const badge = ann.page.locator('.to-end .badge'); const says = async () => (await badge.count()) ? badge.innerText() : ''
      const came = await until(async () => (await says()) === '2', 15_000)
      const { items } = await ask(ben, 'timeline.open', { room: pair })
      for (const one of items.filter((one) => /too many/.test(one.text ?? ''))) await ask(ben, 'timeline.delete', { room: pair, event: one.event })
      const gone = await until(async () => (await says()) === '', 15_000)
      return { there: came ? !gone : null, seen: { came, then: await says() } }
    },
  },
  B495: {
    words: 'Someone corrects a word in a message that hasn’t been read yet, and the device makes a sound for it again',
    async run({ ann, ben }, c) {
      const room = await c.together(ben.owner, [ann.owner], `Corrected ${Date.now() % 1000}`)
      await settings(ann, 'Notifications')
      await ann.page.evaluate(() => { window.notes = []
        window.Notification = class { static permission = 'granted'; static requestPermission = async () => 'granted'; constructor(title, { body, silent }) { window.notes.push({ body, silent }) } close() {} } })
      await wait(500); const one = ann.page.getByRole('switch').first(); if (await one.getAttribute('aria-checked') !== 'true') { await one.click(); await wait(800) }
      try {
        await ann.home(); await ann.page.evaluate(() => { document.hasFocus = () => false })
        const { error } = await ask(ben, 'timeline.send', { room, text: 'helo', mentions: [] })
        const heard = () => ann.page.evaluate(() => window.notes.filter((one) => !one.silent).length)
        if (error || !await until(heard, 20_000)) return { there: null, seen: { error, notes: await ann.page.evaluate(() => window.notes) } }
        const event = (await until(async () => (await ask(ben, 'timeline.open', { room })).items?.find((one) => one.text === 'helo' && one.event), 15_000))?.event
        await wait(5000); const before = await heard()
        await ask(ben, 'timeline.edit', { room, event, text: 'hello', mentions: [] })
        const came = await until(async () => (await ann.rooms())?.find((one) => one.id === room)?.preview?.content.text === 'hello', 20_000); await wait(6000)
        return { there: came ? await heard() > before : null, seen: { before, notes: await ann.page.evaluate(() => window.notes) } }
      } finally { await ann.reload() }
    },
  },
  B496: {
    words: 'A file needs so long on a slow line that the sign-in runs out meanwhile: all of it is uploaded a second time, and a long one never arrives',
    async run({ ann, ben, pair }) {
      const line = ann.engine.line, name = `film${Date.now() % 10000}.bin`
      await ann.enter(pair); line.counts.uploads = 0; line.uploads = 75_000
      try {
        // The sign-in lasts 45 seconds here, and this takes 40. It has to be renewed just before.
        void ask(ann, 'timeline.send_file', { room: pair, name, mime: 'application/octet-stream', data: Buffer.alloc(3_000_000, 7).toString('base64') })
        const began = Date.now(), came = await until(async () => (await ben.rooms())?.find((one) => one.id === pair)?.preview?.content.file?.name === name, 150_000, 500)
        return { there: !came || line.counts.uploads > 1, seen: { came: Boolean(came), uploads: line.counts.uploads, seconds: Math.round((Date.now() - began) / 1000), last: (await ben.rooms())?.find((one) => one.id === pair)?.preview?.content } }
      } finally { line.uploads = 0 }
    },
  },
  B497: {
    words: 'A photo and then words about it are written without a connection. After the app is opened again, the words stand above the photo',
    async run({ ann, pair }) {
      const words = `the one on the left ${Date.now() % 10000}`, name = `pier${Date.now() % 10000}.bin`
      await ann.enter(pair); await wait(1500); ann.engine.line.set('cut')
      const order = async () => (await ask(ann, 'timeline.open', { room: pair })).items?.flatMap((one) => one.text === words ? 'words' : one.file?.name === name ? 'file' : []).join(' ')
      let before, after
      try {
        await ask(ann, 'timeline.send_file', { room: pair, name, mime: 'application/octet-stream', data: Buffer.alloc(20_000, 7).toString('base64') }); await wait(500)
        await ask(ann, 'timeline.send', { room: pair, text: words, mentions: [] }); await wait(1000); before = await order()
        await ann.engine.kill(); await ann.engine.up(); await ann.reload(); await until(async () => (await ann.look()).heading === 'home', 60_000); await wait(1000)
        after = await order()
      } finally { ann.engine.line.set('good') }
      return { there: before === 'file words' ? after !== before : null, seen: { before, after } }
    },
  },
  B498: {
    words: 'A message is changed while the line hangs, and the app is closed and opened again: the change goes out only minutes later',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Hanging ${Date.now() % 1000}`), seen = {}
      await ann.enter(room); await ben.enter(room)
      for (const [name, waits] of [['at once', 300], ['tried', 6000], ['given up', 14_000]]) {
        const text = `as it was, ${name}`; await ask(ann, 'timeline.send', { room, text, mentions: [] })
        const event = (await until(async () => (await ask(ann, 'timeline.open', { room })).items?.find((one) => one.text === text && one.event), 15_000))?.event
        if (!event) { seen[name] = 'not sent'; continue }
        ann.engine.line.set('hang'); void ask(ann, 'timeline.edit', { room, event, text: `as it is, ${name}`, mentions: [] }); await wait(waits)
        ann.engine.line.set('good'); await ann.engine.kill(); await wait(300); await ann.engine.up(); await ann.reload(); await until(async () => (await ann.look()).heading === 'home', 60_000)
        const began = Date.now(), came = await until(async () => (await ben.messages()).some((one) => one.text === `as it is, ${name}`), 90_000, 300)
        const mine = (await ask(ann, 'timeline.open', { room })).items?.find((one) => one.event === event)
        seen[name] = [came ? Math.round((Date.now() - began) / 1000) : null, mine?.text, mine?.state]
      }
      // What the app hadn't written down yet can be gone.
      return { there: Object.entries(seen).some(([name, one]) => name !== 'at once' && (!Array.isArray(one) || one[0] === null || one[0] > 30)), seen }
    },
  },
  B499: {
    words: 'Someone who was checked with pictures starts over and writes: the app says that this device doesn’t have the key for the message, though it only waits for a look at their new identity',
    async run({ ann }, c) {
      const finn = (await c.add('finn', ['phone'])).gadgets[0], room = await c.together(ann.owner, [finn.owner]), seen = {}
      const press = (one, name, ms) => until(async () => (await one.button(name).count()) && one.button(name).click({ timeout: 2000 }).then(() => true, () => false), ms)
      await ann.enter(room); await wait(1000); await ann.page.locator('.conversation-title').click(); await ann.button('Verify').click(); await press(finn, 'Start', 20_000)
      await until(async () => (await ann.page.getByTestId('emoji').count()) && (await finn.page.getByTestId('emoji').count()), 30_000)
      await Promise.all([press(ann, 'They match', 5000), press(finn, 'They match', 5000)])
      if (!await until(async () => (await ask(ann, 'trust.contact', { user: finn.owner.user })).verified, 30_000)) return { there: null, seen: 'they aren’t verified' }
      for (const g of [ann, finn]) await press(g, 'Done', 10_000)
      await ask(finn, 'trust.start_over', { password: 'correct horse battery 42' })
      finn.owner.key = (await ask(finn, 'trust.create_recovery')).recovery_key; await ask(finn, 'trust.recovery_kept', { recovery_key: finn.owner.key })
      await until(async () => await ann.page.getByRole('button', { name: 'I asked them' }).count(), 30_000)
      seen.sent = await until(async () => { const said = await ask(finn, 'timeline.send', { room, text: 'it is still me', mentions: [] }); seen.refused = said.error; return !said.error }, 20_000, 1000)
      // B501: finn’s own identity is new, not Ann’s.
      if (/identity changed/.test(seen.refused)) return { there: true, seen }
      const row = ann.page.locator('.message').last(); seen.says = await until(async () => { const text = await row.innerText({ timeout: 1000 }).catch(() => ''); seen.last = text; return /key for this|its key|it’s them/.test(text) && text }, 70_000)
      if (!seen.says) return { there: null, seen: { ...seen, engine: (await ask(ann, 'timeline.open', { room })).items?.slice(-4).map((one) => [one.kind, one.type, one.change, one.why, one.text]) } }
      await ann.page.getByRole('button', { name: 'I asked them' }).click(); seen.opens = Boolean(await until(async () => (await ann.messages()).some((one) => one.text === 'it is still me'), 30_000))
      return { there: !/it’s them/.test(seen.says) || !seen.opens, seen }
    },
  },
  B500: {
    words: 'After a device was removed, the app asks about the others. On a hanging line it doesn’t take the answer, and the question covers the whole app',
    async run(_, c) {
      const rosa = c.people.rosa ?? await c.add('rosa', ['phone', 'desktop', 'tablet']), [phone, desktop, tablet] = rosa.gadgets, seen = {}
      const asks = () => phone.page.getByRole('dialog', { name: /^Did you add / }).count(), known = async (g) => (await ask(g, 'trust.devices')).devices ?? []
      const gone = (await known(tablet)).find((one) => one.this)?.id
      await until(async () => (await known(phone)).filter((one) => one.approved).length === 3, 30_000)
      seen.removed = (await ask(phone, 'trust.remove_device', { device: gone, password: 'correct horse battery 42' })).error ?? true
      seen.asked = await until(asks, 20_000)
      if (!seen.asked) return { there: null, seen }
      phone.engine.line.set('hang')
      try {
        await phone.page.getByRole('button', { name: /^Yes, (it’s|they’re) mine$/ }).click()
        seen.closed = Boolean(await until(async () => !(await asks()), 4000))
      } finally { phone.engine.line.set('good') }
      await wait(1000); seen.again = await asks()
      // The other one hears of it, though the first try failed.
      seen.says = (await phone.look()).toasts
      return { there: !seen.closed || seen.again > 0 || seen.says.length > 0, seen }
    },
  },
  B502: {
    words: 'Someone writes on a device without a connection and makes a new identity on another one. After the first is approved with the new recovery key, what waited there never goes, and a contact looks changed',
    run: (_, c) => approvedAgain(c, 'key'),
  },
  B503: {
    words: 'The same when it is approved with pictures: every contact who was compared before looks as if their identity had changed',
    run: (_, c) => approvedAgain(c, 'pictures'),
  },
  B504: {
    words: 'A contact’s new identity is accepted on one device, and the other one says that another device knows them otherwise and sends nothing',
    async run(_, c) {
      const sam = await c.add('sam', ['phone']), uma = await c.add('uma', ['phone']), [phone] = sam.gadgets, [other] = uma.gadgets, seen = {}
      const room = await c.together(sam, [uma]), desk = await c.another(sam, 'desktop', `${sam.id}-desktop`); sam.gadgets.push(desk)
      if (!await until(async () => (await desk.rooms())?.some((one) => one.id === room), 20_000)) return { there: null, seen: 'the chat isn’t on the second device' }
      await wait(5000); await startsOver(other)
      const changed = async (g) => (await ask(g, 'trust.changed', { room })).people ?? []
      if (!await until(async () => (await changed(phone)).length && (await changed(desk)).length, 40_000)) return { there: null, seen: 'nobody hears of the new identity' }
      const [{ user, identity }] = await changed(phone); seen.accepted = (await ask(phone, 'trust.accept_identity', { user, identity })).error ?? true
      seen.clear = Boolean(await until(async () => !(await changed(desk)).length, 30_000)); seen.says = (await changed(desk)).map((one) => [one.otherwise, one.own_device])
      return { there: !seen.clear, seen }
    },
  },
  B505: {
    words: 'One nearly silent moment in a voice message is its tallest bar',
    async run({ ann, pair }) {
      const waveform = Array.from({ length: 40 }, (_, at) => (at === 20 ? 0.0012 : 0.5)), before = (await ann.enter(pair), await ann.page.locator('.wave').count())
      const said = await ask(ann, 'timeline.send_file', { room: pair, name: 'Voice message.m4a', mime: 'audio/mp4', data: Buffer.alloc(9000, 3).toString('base64'), duration: 4000, waveform })
      if (said.error || !await until(async () => (await ann.page.locator('.wave').count()) > before, 15_000)) return { there: null, seen: { said } }
      await wait(1000); const bars = await ann.page.locator('.wave').last().locator('i').evaluateAll((all) => all.map((one) => parseFloat(one.style.height)))
      return { there: bars[20] > bars[0], seen: { silent: bars[20], loud: bars[0], bars: bars.length } }
    },
  },
  B506: {
    words: 'A press with the right button, or two clicks, on an open photo: a menu stands over the chat after closing it, or the next message answers the photo',
    async run({ ann, pair }) {
      await ann.enter(pair); const seen = {}, before = await ann.page.locator('.picture-button img').count()
      await ann.page.getByTestId('files').setInputFiles({ name: 'wide.png', mimeType: 'image/png', buffer: await ann.page.screenshot() })
      await ann.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click()
      if (!await until(async () => (await ann.page.locator('.picture-button img').count()) > before, 20_000)) return { there: null, seen: 'no photo' }
      await wait(1500); const photo = ann.page.locator('.picture-button').last(), viewer = ann.page.locator('dialog.viewer')
      await photo.click(); await viewer.locator('img').waitFor(); await wait(600)
      await viewer.locator('img').click({ button: 'right' }); await wait(300)
      await viewer.locator('img').dispatchEvent('dblclick', { bubbles: true }); await wait(300)
      await viewer.getByRole('button', { name: 'Close' }).click(); await wait(400)
      seen.menu = await ann.page.locator('.menu').count(); seen.reply = await ann.page.locator('.editing').count(); await ann.tidy()
      // The second click of a double one lands in the photo that the first one opened.
      await photo.dblclick(); await wait(900); seen.stays = await viewer.count(); await ann.tidy()
      return { there: seen.menu > 0 || seen.reply > 0 || !seen.stays, seen }
    },
  },
  B507: {
    words: 'Someone answers a message with their voice, and the first try is too short: the second one answers nothing. And a voice message that is played while they record goes into the recording',
    async run({ ann, ben, pair }) {
      const word = `Shall we ${Date.now() % 10_000}`, seen = {}; seen.sent = (await ask(ben, 'timeline.send', { room: pair, text: word, mentions: [] })).error ?? true; await ann.enter(pair)
      const row = ann.page.locator('.message', { hasText: word }).last()
      if (!await until(async () => await row.count(), 20_000)) return { there: null, seen: { ...seen, bens: (await ask(ben, 'timeline.open', { room: pair })).items?.slice(-3).map((one) => ({ text: one.text, state: one.state, problem: one.problem })), anns: (await ask(ann, 'timeline.open', { room: pair })).items?.slice(-3).map((one) => one.text) } }
      await wait(500)
      await row.locator('.bubble').click({ button: 'right' }); await ann.page.getByRole('menuitem', { name: 'Reply' }).click(); await ann.page.locator('.editing').waitFor({ timeout: 5000 })
      // At once, or it's long enough.
      await ann.page.evaluate(() => { const timer = setInterval(() => { const send = document.querySelector('.recording [aria-label="Send voice message"]'); if (send) { clearInterval(timer); send.click() } }, 20) })
      await ann.button('Record a voice message').click(); await wait(1500)
      seen.told = (await ann.look()).toasts.map((one) => one.text); seen.stays = await ann.page.locator('.editing').count()
      if (!seen.told.some((one) => /too short/.test(one))) return { there: null, seen }
      await ann.button('Record a voice message').click(); await wait(1200)
      const sound = ann.page.locator('.sound-play').last()
      if (await sound.count()) { await sound.click(); await wait(800); seen.playing = await ann.page.locator('.sound-play[aria-label=Pause]').count() }
      await ann.button('Send voice message').click(); await wait(3000)
      const last = (await ask(ann, 'timeline.open', { room: pair })).items?.at(-1); seen.answers = Boolean(last?.reply)
      return { there: !seen.stays || !seen.answers || seen.playing > 0, seen }
    },
  },
  // In the next ones two devices change the same thing, and one of them hasn't heard of the other yet
  // ('nonews': it can say something, but hears nothing).
  B509: {
    words: 'A new picture on one device brings the old name back for everyone, if that device hasn’t heard of the new name yet',
    async run(_, c) {
      const { sam, phone, desk, uma, room } = await samTwice(c), seen = {}, name = `Samir ${Date.now() % 1000}`
      const known = async () => (await ask(uma, 'rooms.info', { room })).people?.find((one) => one.user_id === sam.user) ?? {}
      const was = (await known()).avatar; desk.engine.line.set('nonews'); await wait(500)
      seen.named = (await ask(phone, 'account.set_profile', { name })).error ?? true
      if (!await until(async () => (await known()).name === name, 20_000)) return { there: null, seen: { ...seen, step: 'the name didn’t come', known: await known() } }
      seen.pictured = (await ask(desk, 'account.set_profile', { picture: (await uma.page.screenshot({ type: 'jpeg', clip: { x: 0, y: 0, width: 64, height: 64 } })).toString('base64'), mime: 'image/jpeg' })).error ?? true
      seen.picture = Boolean(await until(async () => { const { avatar } = await known(); return avatar && avatar !== was }, 20_000)); desk.engine.line.set('good')
      await wait(4000); seen.name = (await known()).name
      const own = async (g) => (await ask(g, 'account.profile')).name; seen.own = [await own(phone), await own(desk)]
      return { there: !seen.picture ? null : seen.name !== name, seen }
    },
  },
  B510: {
    words: 'Someone who isn’t an admin any more sets the time after which messages go: the server refuses it, and their own messages go all the same',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Whose rules'), seen = {}, role = (admin) => ask(ann, 'rooms.set_role', { room, user: ben.owner.user, admin })
      const admin = async () => (await ask(ben, 'rooms.info', { room })).people?.find((one) => one.me)?.admin
      await role(true); if (!await until(admin, 20_000)) return { there: null, seen: 'never became an admin' }
      await wait(2500); ben.engine.line.set('nonews'); await wait(500); seen.unmade = (await role(false)).error ?? true
      seen.said = await ask(ben, 'rooms.change', { room, disappearing: 86_400 }); ben.engine.line.set('good'); await wait(3000)
      seen.holds = (await ask(ben, 'rooms.info', { room })).disappearing
      return { there: !seen.said.error ? null : Boolean(seen.holds), seen }
    },
  },
  B511: {
    words: 'The same message is changed on two devices: the one that saves last undoes the other change without a word',
    async run(_, c) {
      const { phone, desk, room } = await samTwice(c), seen = {}, word = `Dinner at ${Date.now() % 10_000}`
      const item = async (g) => (await ask(g, 'timeline.open', { room })).items?.find((one) => one.text?.startsWith(word))
      await ask(phone, 'timeline.send', { room, text: word, mentions: [] }); const event = await until(async () => (await item(desk))?.event, 20_000)
      if (!event || !(await item(phone))?.event) return { there: null, seen: 'the message didn’t come' }
      await desk.enter(room); const row = desk.page.locator('.message', { hasText: word }).last(); await row.waitFor()
      await row.locator('.bubble').click({ button: 'right' }); await desk.page.getByRole('menuitem', { name: 'Edit' }).click(); await desk.page.locator('.editing').waitFor({ timeout: 5000 })
      await desk.field.fill(`${word}, bring wine`)
      await ask(phone, 'timeline.edit', { room, event, text: `${word}, at Uma’s`, mentions: [] })
      if (!await until(async () => /Uma/.test(await row.locator('.bubble').innerText()), 20_000)) return { there: null, seen: 'the change didn’t come' }
      await desk.button('Save').click(); await wait(2500)
      seen.first = (await item(phone))?.text; seen.kept = await desk.field.inputValue(); seen.says = (await desk.look()).toasts.map((one) => one.text)
      if (await desk.button('Save').count()) { await desk.button('Save').click(); seen.second = Boolean(await until(async () => /wine/.test((await item(phone))?.text), 20_000)) }
      return { there: !/Uma/.test(seen.first) || !/wine/.test(seen.kept) || !seen.second, seen }
    },
  },
  B512: {
    words: 'Both admins of a group leave at the same moment, and nobody who is left can let anyone in or change anything',
    async run({ ann, ben, cleo }, c) {
      const seen = []
      // The second and third time everything takes longer, so each one looks before the other is gone.
      for (const slow of [0, 300, 700]) {
        const room = await c.together(ann.owner, [ben.owner, cleo.owner], `Two of them go ${slow}`), one = {}
        const admins = async () => ((await ask(cleo, 'rooms.info', { room })).people ?? []).filter((one) => one.admin && !one.invited).map((one) => one.user_id)
        await ask(ann, 'rooms.set_role', { room, user: ben.owner.user, admin: true }); if (!await until(async () => (await admins()).length === 2, 20_000)) return { there: null, seen: 'no second admin' }
        await wait(2500); for (const g of [ann, ben]) g.engine.line.far = slow
        one.left = await Promise.all([ask(ann, 'rooms.leave', { room }), ask(ben, 'rooms.leave', { room })]).then((all) => all.map((one) => one.error ?? true)); for (const g of [ann, ben]) g.engine.line.far = 0
        const alone = await until(async () => ((await ask(cleo, 'rooms.info', { room })).people ?? []).length === 1, 20_000); await wait(1500); one.admins = await admins(); seen.push(one)
        if (!one.admins.includes(cleo.owner.user)) one.events = c.world.ask(`select e.type type, e.sender who, e.origin_server_ts at, j.json json from events e join event_json j using (event_id) where e.room_id = '${room}' and e.type in ('m.room.power_levels', 'm.room.member', 'io.github.orion2809.goes') order by e.stream_ordering`).slice(-9).map((event) => { const { content } = JSON.parse(event.json); return [event.at % 1_000_000, event.type.split('.').at(-1), event.who, JSON.stringify(content.membership ?? content.at ?? content.users)].join(' ') })
        if (!alone) return { there: null, seen }
      }
      return { there: seen.some((one) => !one.admins.includes(cleo.owner.user)), seen }
    },
  },
  B513: {
    words: 'Two admins each make somebody else an admin at the same moment, and one of the two isn’t one',
    async run({ ann, ben, cleo }, c) {
      const dora = (await c.add('sam', ['phone'])).gadgets[0], room = await c.together(ann.owner, [ben.owner, cleo.owner, dora.owner], 'Four in it'), seen = { rounds: [] }
      const admins = async () => ((await ask(cleo, 'rooms.info', { room })).people ?? []).filter((one) => one.admin).length, role = (g, one, admin) => ask(g, 'rooms.set_role', { room, user: one.owner.user, admin })
      await role(ann, ben, true); if (!await until(async () => await admins() === 2, 20_000)) return { there: null, seen: 'no second admin' }
      await wait(3000)
      for (let n = 0; n < 4; n++) {
        await Promise.all([role(ann, cleo, true), role(ben, dora, true)]); await until(async () => await admins() === 4, 16_000); await wait(1000); seen.rounds.push(await admins())
        // Only whoever made the group can take that from an admin.
        await role(ann, cleo, false); await role(ann, dora, false); if (!await until(async () => await admins() === 2, 16_000)) return { there: null, seen }
      }
      return { there: seen.rounds.some((one) => one !== 4), seen }
    },
  },
  B514: {
    words: 'A chat is left on the phone while messages wait on the computer: they go with it, and nobody hears that they never went',
    async run(_, c) {
      const { sam, phone, desk, uma } = await samTwice(c), room = await c.together(sam, [uma.owner], 'Soon left'), seen = {}
      if (!await until(async () => (await desk.rooms())?.some((one) => one.id === room), 20_000)) return { there: null, seen: 'the chat isn’t on the second device' }
      await ask(desk, 'timeline.open', { room }); await desk.home(); desk.engine.line.set('cut'); await wait(500)
      for (const text of ['one that waits', 'and another']) seen.wrote = (await ask(desk, 'timeline.send', { room, text, mentions: [] })).error ?? true
      seen.left = (await ask(phone, 'rooms.leave', { room })).error ?? true; await wait(1500); desk.engine.line.set('good')
      const gone = async () => !(await desk.rooms())?.some((one) => one.id === room), told = async () => (await desk.look()).toasts.map((one) => one.text).find((one) => /waited here/.test(one))
      seen.told = await until(told, 40_000, 300); seen.gone = await gone()
      return { there: !seen.gone ? null : !/2 messages/.test(seen.told ?? ''), seen }
    },
  },
  B515: {
    words: 'A muted chat is unmuted on two devices at once, and one of them says that the server can’t be reached. Or the list goes on showing what the other device changed long ago',
    async run(_, c) {
      const { phone, desk, room } = await samTwice(c), seen = { says: [] }, mute = (g, on) => ask(g, 'rooms.mute', { room, on }), bell = () => desk.page.locator('.chat-list [aria-label=Muted]').count()
      await desk.home(); await wait(3000); await mute(phone, true); seen.shows = Boolean(await until(bell, 20_000)); if (!seen.shows) return { there: true, seen }
      for (let n = 0; n < 4; n++) {
        desk.engine.line.set('nonews'); await wait(300); await mute(phone, false); seen.says.push((await mute(desk, false)).error ?? true)
        desk.engine.line.set('good'); await wait(1500); await mute(phone, true); await until(bell, 6000)
      }
      await mute(phone, false); seen.gone = Boolean(await until(async () => !await bell(), 20_000))
      return { there: !seen.gone || seen.says.some((one) => one !== true), seen }
    },
  },
  B516: {
    words: 'Someone changes a message, and before saving it picks “Edit” or “Reply” on another one: what they wrote is gone without a word',
    async run({ ann, pair }) {
      const n = Date.now() % 10_000, seen = {}; for (const text of [`first ${n}`, `other ${n}`]) await ask(ann, 'timeline.send', { room: pair, text, mentions: [] })
      await ann.enter(pair); const pick = async (text, entry) => { const row = ann.page.locator('.message', { hasText: text }).last(); await row.waitFor(); await row.locator('.bubble').click({ button: 'right' }); await ann.page.getByRole('menuitem', { name: entry }).click(); await wait(400) }
      await until(async () => (await ann.messages()).filter((one) => one.event && one.text?.endsWith(`${n}`)).length >= 2, 15_000)
      for (const entry of ['Edit', 'Reply']) {
        await pick(`first ${n}`, 'Edit'); await ann.field.fill(`first ${n} with ${entry}`); await pick(`other ${n}`, entry); await pick(`first ${n}`, 'Edit')
        seen[entry] = await ann.field.inputValue(); await ann.page.keyboard.press('Escape'); await wait(300); await ann.page.keyboard.press('Escape'); await ann.field.fill('')
      }
      return { there: Object.entries(seen).some(([entry, text]) => !text.endsWith(entry)), seen }
    },
  },
  B517: {
    words: 'A notification from a group doesn’t say who wrote',
    async run({ ann, ben, group, pair }) {
      const seen = {}, n = Date.now() % 10_000; await settings(ann, 'Notifications'); await listens(ann)
      const names = ann.page.getByRole('switch', { name: /Show names and messages/ }); if (await names.getAttribute('aria-checked') !== 'true') await names.click()
      await ann.home()
      try {
        await ann.page.evaluate(() => { document.hasFocus = () => false }); await ask(ben, 'timeline.send', { room: group, text: `for all ${n}`, mentions: [] }); await ask(ben, 'timeline.send', { room: pair, text: `for you ${n}`, mentions: [] })
        const said = () => ann.page.evaluate(() => window.notes.map((one) => one.body)); if (!await until(async () => (await said()).filter((one) => one.includes(`${n}`)).length >= 2, 20_000)) return { there: null, seen: { said: await said(), chat: await lastOf(group, ann, ben), row: (await ann.rooms()).find((one) => one.id === group) } }
        seen.said = (await said()).filter((one) => one.includes(`${n}`))
        return { there: !seen.said.some((one) => /^Ben.*: for all/.test(one)) || !seen.said.some((one) => one === `for you ${n}`), seen }
      } finally { await ann.reload(); await ann.home() }
    },
  },
  B520: {
    words: 'Line breaks in what is written under a photo are swallowed, and the spaces that a list begins with go',
    async run({ ann, ben, pair }) {
      const seen = {}, n = Date.now() % 10_000; await ann.enter(pair)
      await ann.page.getByTestId('files').setInputFiles({ name: 'room.png', mimeType: 'image/png', buffer: await ann.page.screenshot() })
      const paste = (field, text) => field.evaluate((field, text) => { field.focus(); document.execCommand('insertText', false, text) }, text)
      await paste(ann.page.getByRole('dialog').getByLabel('Caption'), `Room ${n}\nFloor 3`); await ann.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click()
      const items = async () => (await ask(ben, 'timeline.open', { room: pair })).items ?? []; if (!await until(async () => (await items()).some((one) => one.text?.startsWith(`Room ${n}`)), 30_000)) return { there: null, seen: 'the photo didn’t come' }
      seen.caption = (await items()).find((one) => one.text?.startsWith(`Room ${n}`)).text
      await ann.field.fill(`   one ${n}\n   two`); await ann.button('Send').click()
      seen.list = await until(async () => (await items()).find((one) => one.text?.includes(`one ${n}`))?.text, 15_000)
      return { there: seen.caption !== `Room ${n}\nFloor 3` || seen.list !== `   one ${n}\n   two`, seen }
    },
  },
  B521: {
    words: 'After an emoji out of the picker, or a name out of the list, nothing that was typed can be undone any more',
    async run({ ann, group }) {
      await ann.enter(group); await ann.field.fill(''); await ann.field.click(); await ann.page.keyboard.type('see you ', { delay: 20 }); const seen = {}
      await ann.button('Emoji').click(); await ann.page.locator('.emoji-grid button').first().click(); await wait(300); await ann.page.keyboard.press('Escape'); seen.with = await ann.field.inputValue()
      await ann.field.click(); await ann.page.keyboard.press('Control+z'); await wait(200); seen.undone = await ann.field.inputValue()
      await ann.field.fill(''); await ann.field.click(); await ann.page.keyboard.type('hi @be', { delay: 60 }); await until(async () => ann.page.locator('[role=option]').count(), 5000); await ann.page.keyboard.press('Enter'); await wait(300)
      seen.name = await ann.field.inputValue(); await ann.page.keyboard.press('Control+z'); await wait(200); seen.before = await ann.field.inputValue(); await ann.field.fill('')
      return { there: seen.undone !== 'see you ' || !/^hi @Ben.* $/.test(seen.name) || seen.before !== 'hi @be', seen }
    },
  },
  B522: {
    words: 'A message that the search finds doesn’t show the word, nor who wrote it, nor the name of the file that was looked for',
    async run({ ann, ben, group }) {
      const word = `lantern${Date.now() % 10_000}`, seen = {}, text = `We could meet at the harbour on Saturday morning and then walk up the hill, and somebody has to bring the ${word} for the way back`
      await ask(ben, 'timeline.send', { room: group, text, mentions: [] }); await ask(ben, 'timeline.send_file', { room: group, name: `plan-${word}.pdf`, mime: 'application/pdf', data: Buffer.from('%PDF-1.4').toString('base64') })
      await ann.home(); const field = ann.page.locator('.chat-list input[type=search]'), shown = () => ann.page.locator('.chat-list .list-heading + ul .preview').allInnerTexts()
      try {
        // Filled again before the answer is there, the search begins anew.
        if (!await until(async () => { await field.fill(''); await field.fill(word); const at = Date.now(); const all = await until(async () => (await shown()).length >= 2, 8000); seen.ms = Date.now() - at; return all }, 45_000)) return { there: null, seen: { ...seen, shown: await shown(), engine: await ask(ann, 'timeline.search', { query: word }), chat: await lastOf(group, ann, ben) } }
        seen.shown = await shown()
        return { there: !seen.shown.some((one) => /^Ben.*: …/.test(one) && one.includes(word)) || !seen.shown.some((one) => one.includes(`plan-${word}.pdf`)), seen }
      } finally { await field.fill('') }
    },
  },
  B526: {
    words: 'Someone lets a person into a group and leaves, while a member has no connection: that member is asked for ever whether the new one belongs there, and can’t write',
    async run({ ann, ben, cleo }, c) {
      const seen = {}, uma = (await c.add('uma', ['phone'])).gadgets[0], quiet = { room: await c.together(ann.owner, [ben.owner, cleo.owner], 'Host goes'), who: cleo }
      const strangers = async () => (await ask(quiet.who, 'rooms.strangers', { room: quiet.room })).people
      await cleo.engine.kill(); const again = async () => { await cleo.engine.up(); await cleo.reload(); await until(async () => (await cleo.look()).heading === 'home', 60_000) }
      await ask(ann, 'people.search', { query: uma.owner.user }); seen.invited = (await ask(ann, 'rooms.invite', { room: quiet.room, user: uma.owner.user })).error ?? true
      if (!await until(async () => (await uma.rooms())?.some((one) => one.id === quiet.room && one.invited), 20_000)) { await again(); return { there: null, seen: { ...seen, step: 'not invited' } } }
      await ask(uma, 'rooms.accept', { room: quiet.room }); await wait(2500); seen.left = (await ask(ann, 'rooms.leave', { room: quiet.room })).error ?? true; await wait(1500); await again()
      const all = async () => ((await ask(cleo, 'rooms.info', { room: quiet.room })).people ?? []).filter((one) => !one.invited).length
      if (!await until(async () => await all() === 3, 40_000)) return { there: null, seen: { ...seen, people: await all() } }
      await wait(8000); seen.strangers = await strangers(); await ask(cleo, 'timeline.open', { room: quiet.room }); seen.sent = (await ask(cleo, 'timeline.send', { room: quiet.room, text: 'glad you are here', mentions: [] })).error ?? true
      seen.came = Boolean(await until(async () => (await ask(uma, 'timeline.open', { room: quiet.room })).items?.some((one) => one.text === 'glad you are here'), 20_000))
      return { there: seen.strangers?.length > 0 || !seen.came, seen }
    },
  },
  B536: {
    words: 'Somebody leaves a group, and on a slow line the news of all other chats wait for up to 45 seconds until the app knows whom they had let in',
    async run({ ann, ben, cleo }, c) {
      const seen = {}, uma = (await c.add('uma', ['phone'])).gadgets[0], pair = await c.together(ben.owner, [cleo.owner]), room = await c.together(ann.owner, [ben.owner, cleo.owner], 'Slow goodbye')
      await cleo.enter(pair); await cleo.home(); await cleo.engine.kill()
      const again = async () => { await cleo.engine.up(); await cleo.reload(); await until(async () => (await cleo.look()).heading === 'home', 60_000) }
      await ask(ann, 'people.search', { query: uma.owner.user }); seen.invited = (await ask(ann, 'rooms.invite', { room, user: uma.owner.user })).error ?? true
      if (!await until(async () => (await uma.rooms())?.some((one) => one.id === room && one.invited), 20_000)) { await again(); return { there: null, seen: { ...seen, step: 'not invited' } } }
      await ask(uma, 'rooms.accept', { room }); await wait(2500); for (let at = 0; at < 25; at++) await ask(ben, 'timeline.send', { room, text: `meanwhile ${at}`, mentions: [] })
      seen.left = (await ask(ann, 'rooms.leave', { room })).error ?? true; await wait(1500)
      cleo.engine.line.hangs = /\/rooms\/[^/]+\/(members|state\/)/
      try {
        await again(); const word = `news ${Date.now() % 100_000}`, began = Date.now(); await wait(3000)
        await ask(ben, 'timeline.send', { room: pair, text: word, mentions: [] })
        seen.came = Boolean(await until(async () => (await cleo.rooms())?.find((one) => one.id === pair)?.preview?.content.text === word, 45_000, 300)); seen.after = Math.round((Date.now() - began) / 1000)
      } finally { cleo.engine.line.hangs = null }
      // Afterwards the one who was let in still belongs there.
      seen.strangers = await until(async () => { const all = (await ask(cleo, 'rooms.strangers', { room })).people; return all && !all.length && (await ask(cleo, 'rooms.info', { room })).people?.some((one) => one.user_id === uma.owner.user) }, 60_000) ? 0 : (await ask(cleo, 'rooms.strangers', { room })).people
      return { there: !seen.came || seen.after > 15 || seen.strangers !== 0, seen }
    },
  },
  B546: {
    words: 'Someone changes a message just when the other one leaves the chat: it says “Waiting for a connection” for ever, with words that nobody got',
    async run({ ann, ben }, c) {
      const pam = (await c.add('pam', ['phone'])).gadgets[0], room = await c.together(ann.owner, [pam.owner]), seen = {}
      await ann.enter(room); await ask(ann, 'timeline.send', { room, text: 'as it was', mentions: [] })
      const mine = async () => (await ask(ann, 'timeline.open', { room })).items?.findLast((one) => one.own && one.text?.startsWith('as it'))
      const event = (await until(async () => { const one = await mine(); return one?.event && one }, 15_000))?.event; if (!event) return { there: null, seen: 'not sent' }
      ann.engine.line.set('cut'); await wait(500); await ask(ann, 'timeline.edit', { room, event, text: 'as it is', mentions: [] })
      seen.left = (await ask(pam, 'rooms.leave', { room })).error ?? true; await wait(1000); ann.engine.line.set('good')
      const said = async () => (await ann.page.locator('.toast').allInnerTexts()).join()
      seen.says = await until(async () => (await said()).includes('left this chat') && await said(), 30_000)
      seen.state = await until(async () => { const one = await mine(); return one?.state === 'sent' && [one.state, one.text] }, 15_000) || [(await mine())?.state, (await mine())?.text]
      return { there: !seen.says || seen.state.join() !== 'sent,as it was', seen }
    },
  },
  B528: {
    words: 'Someone is blocked without a connection, and their invitation stands there for good',
    async run(_, c) {
      const lena = (await c.add('lena', ['phone'])).gadgets[0], hal = (await c.add('hal', ['phone'])).gadgets[0], seen = {}
      const has = async (room) => Boolean((await ask(lena, 'rooms.list')).rooms?.find((one) => one.id === room))
      lena.engine.line.set('cut'); await wait(1000); const { room } = await ask(hal, 'rooms.start_group', { name: 'Come in', people: [lena.owner.user] })
      seen.blocked = (await ask(lena, 'people.block', { user: hal.owner.user, on: true })).error ?? true; await wait(500); lena.engine.line.set('good')
      await wait(12_000); seen.stays = await has(room); await ask(lena, 'people.block', { user: hal.owner.user, on: false })
      return { there: !room ? null : seen.stays, seen }
    },
  },
  B529: {
    words: 'The second press on “Decline”, because the first one didn’t get through, asks whether someone should be blocked who invited only once',
    async run(_, c) {
      const lena = (await c.add('lena', ['phone'])).gadgets[0], hal = (await c.add('hal', ['phone'])).gadgets[0], seen = {}
      await lena.home(); const { room } = await ask(hal, 'rooms.start_group', { name: 'Only once', people: [lena.owner.user] })
      const invite = lena.page.getByTestId('invite').filter({ hasText: 'Only once' }), no = invite.getByRole('button', { name: 'Decline' })
      if (!room || !await until(async () => await invite.count(), 20_000)) return { there: null, seen: 'no invitation' }
      lena.engine.line.set('cut'); await wait(1000); await no.click()
      if (!await until(async () => await no.isEnabled().catch(() => false), 60_000)) return { there: null, seen: 'the first try never ended' }
      await no.click(); await wait(1500); seen.dialogs = (await lena.look()).dialogs; lena.engine.line.set('good')
      return { there: seen.dialogs.some((one) => /more than once|[Bb]lock/.test(JSON.stringify(one))), seen }
    },
  },
  B530: {
    words: 'Two people start a chat with each other at the same moment: each writes in their own one, and nobody reads it',
    async run(_, c) {
      const lena = (await c.add('lena', ['phone'])).gadgets[0], hal = (await c.add('hal', ['phone'])).gadgets[0], seen = {}
      const start = (g, other) => ask(g, 'rooms.start_chat', { user: other.owner.user }), all = async (g) => ((await ask(g, 'rooms.list')).rooms ?? []).filter((one) => one.direct)
      const [one, two] = await Promise.all([start(lena, hal), start(hal, lena)]); seen.two = one.room !== two.room
      if (!one.room || !two.room) return { there: null, seen: { one, two } }
      if (seen.two && !await until(async () => (await all(lena)).some((room) => room.invited), 20_000)) return { there: null, seen: { ...seen, step: 'no invitation' } }
      // They look for the other one once more, as the chat is empty.
      const again = await start(lena, hal); seen.again = again.error ?? (again.room === two.room ? 'theirs' : 'their own')
      const left = async () => [(await all(lena)).length, (await all(hal)).length]
      seen.settled = Boolean(await until(async () => (await left()).join() === '1,1', 50_000)); seen.left = await left(); seen.hals = (await all(hal)).map(({ id, name, invited, over }) => ({ id, name, invited, over }))
      return { there: !seen.two ? null : !seen.settled, seen }
    },
  },
  B531: {
    words: 'While someone types an address, the app says that the person is on another server',
    async run({ ann, ben }) {
      const [name, server] = ben.owner.user.split(':'), seen = {}
      for (const end of [1, 3, 5, server.length]) { const said = await ask(ann, 'people.search', { query: `${name}:${server.slice(0, end)}` }); seen[server.slice(0, end)] = said.error ?? said.people?.length }
      return { there: Object.values(seen).some((one) => typeof one === 'string'), seen }
    },
  },
  B532: {
    words: 'The search in the list of chats says that there’s nothing, although an invitation with that name waits',
    async run(_, c) {
      const lena = (await c.add('lena', ['phone'])).gadgets[0], hal = (await c.add('hal', ['phone'])).gadgets[0], seen = {}
      await lena.home(); const { room } = await ask(hal, 'rooms.start_group', { name: 'Rowing on Sunday', people: [lena.owner.user] }), invite = lena.page.getByTestId('invite')
      if (!room || !await until(async () => await invite.count(), 20_000)) return { there: null, seen: 'no invitation' }
      const field = lena.page.getByLabel('Search chats and messages'); await field.fill('rowing'); seen.found = Boolean(await until(async () => await invite.count(), 5000))
      await field.fill('swimming'); await wait(1500); seen.other = await invite.count(); await field.fill('')
      return { there: !seen.found || seen.other > 0, seen }
    },
  },
  B550: {
    words: 'In a call someone picks a microphone that doesn’t open: the one before is off too, the button says that it’s on, and nobody hears them. With a camera the picture stays black',
    async run({ ann, cleo, second }) {
      const { page } = ann, seen = {}
      await ann.enter(second); await ann.button('Video call').first().click(); await cleo.button('Answer').first().click({ timeout: 30_000 })
      await page.locator('section.call[data-status=on]').waitFor({ timeout: 40_000 })
      // Another program holds every device but the one in use.
      const alive = () => page.evaluate(() => (window.opened ?? []).filter((track) => track.readyState === 'live').map((track) => track.kind).sort().join())
      await secondCamera(ann)
      const pick = async (nth) => {
        await ann.button('Microphone, camera and speaker').click(); const list = page.locator('.dialog select').nth(nth); await list.waitFor({ timeout: 8000 }); await wait(500)
        const all = await list.locator('option').evaluateAll((all) => all.map((one) => one.value)), now = await list.inputValue(), other = all.findLast((one) => one !== now && one !== 'default')
        if (other) { await page.evaluate((id) => { window.taken = id }, other); await list.selectOption(other); await wait(2500) }
        await page.evaluate(() => { window.taken = null }); await ann.button('Done').click(); await wait(300)
        return Boolean(other)
      }
      seen.mic = await pick(0); seen.heard = await alive(); seen.camera = await pick(1); seen.both = await alive()
      const other = () => cleo.page.evaluate(() => [...document.querySelectorAll('.call video')].filter((one) => one.videoWidth > 0 && !one.paused).map((one) => one.getVideoPlaybackQuality().totalVideoFrames))
      const [before] = [await other(), await wait(2500)], after = await other(); seen.moves = after.some((frames, at) => frames > (before[at] ?? 0))
      await ann.button('Leave the call').first().click(); await until(async () => !(await cleo.look()).call, 15_000)
      return { there: !seen.mic || !seen.camera ? null : !seen.heard.includes('audio') || seen.both !== 'audio,video' || !seen.moves, seen }
    },
  },
  B551: {
    words: '“Mark as read” does nothing for a missed call, and a missed call in a muted chat looks like one that was answered',
    async run(_, c) {
      const lena = (await c.add('lena', ['desktop'])).gadgets[0], hal = (await c.add('hal', ['desktop'])).gadgets[0], room = await c.together(hal.owner, [lena.owner]), seen = {}
      const row = lena.page.locator(`.chat-row[data-room="${room}"], [data-room="${room}"] .chat-row, [data-room="${room}"]`).first(), missed = async () => /Missed voice call/.test(await row.innerText())
      const ring = async () => {
        await lena.home(); await wait(1500)
        await hal.enter(room); await hal.button('Voice call').first().click(); await lena.page.getByTestId('incoming').waitFor({ timeout: 30_000 }).catch(() => {}); await wait(2000)
        await hal.button('Leave the call').first().click(); await wait(1500)
      }
      await lena.reload(); await until(async () => (await lena.look()).heading === 'home', 20_000)
      await ring(); if (!await until(missed, 20_000)) return { there: null, seen: { ...seen, row: await row.innerText() } }
      await row.click({ button: 'right' }); await lena.page.locator('.menu').getByText('Mark as read').click(); seen.read = Boolean(await until(async () => !(await missed()), 8000))
      await ask(lena, 'rooms.mute', { room, on: true }); await wait(2500)
      await ring(); seen.muted = Boolean(await until(missed, 10_000))
      if (seen.muted) { await row.click({ button: 'right' }); await lena.page.locator('.menu').getByText('Mark as read').click(); seen.mutedRead = Boolean(await until(async () => !(await missed()), 8000)) }
      return { there: !seen.read || !seen.muted || !seen.mutedRead, seen }
    },
  },
  B552: {
    words: 'A chat that was marked as unread is opened without a connection: it stays marked for ever, on every device',
    async run({ ann }, c) {
      const { lena, first, away } = await twoDevices(c), room = await c.together(ann.owner, [lena], `Tunnel ${Date.now() % 1000}`), seen = {}
      for (const g of [first, away]) { await g.crash(); await until(async () => (await g.look()).heading === 'home', 30_000) }
      const row = async (g) => (await ask(g, 'rooms.list')).rooms?.find((one) => one.id === room)
      await ask(ann, 'timeline.open', { room }); await ask(ann, 'timeline.send', { room, text: 'Read me first', mentions: [] })
      const event = await until(async () => (await ask(away, 'timeline.open', { room })).items?.findLast((one) => one.text === 'Read me first')?.event, 15_000)
      await ask(away, 'timeline.read', { room, event }); await until(async () => !(await row(away))?.unread, 8000); await wait(2000)
      await ask(away, 'rooms.mark_unread', { room, on: true })
      if (!event || !await until(async () => (await row(first))?.marked_unread && (await row(away))?.marked_unread, 10_000)) return { there: null, seen: { event, row: await row(first) } }
      away.engine.line.set('cut'); await wait(2500)
      await ask(away, 'timeline.read', { room, event }).catch(() => {}); await wait(800); seen.offline = (await row(away))?.marked_unread
      away.engine.line.set('good'); seen.gone = Boolean(await until(async () => !(await row(first))?.marked_unread && !(await row(away))?.marked_unread, 25_000))
      return { there: seen.offline || !seen.gone, seen }
    },
  },
  B553: {
    words: 'The open chat is marked as unread to come back to it later, and coming back to the window takes the mark off',
    async run({ ann, second }) {
      const { page } = ann, marked = async () => (await ask(ann, 'rooms.list')).rooms.find((one) => one.id === second)?.marked_unread, seen = {}
      await ann.enter(second); await wait(1500)
      await page.locator(`.chat-list [data-room="${second}"]`).click({ button: 'right' }); await page.locator('.menu').getByText('Mark as unread').click()
      if (!await until(marked, 8000)) return { there: null, seen: 'not marked' }
      await page.evaluate(() => dispatchEvent(new Event('focus'))); await wait(3000); seen.stays = await marked()
      await page.locator(`.chat-list [data-room="${second}"]`).click(); seen.goes = Boolean(await until(async () => !(await marked()), 8000))
      return { there: !seen.stays || !seen.goes, seen }
    },
  },
  B554: {
    words: '“New chat” with someone whose chat is in the archive: it opens, and afterwards it’s nowhere in the list',
    async run({ ann, cleo, second }) {
      const row = async () => (await ask(ann, 'rooms.list')).rooms.find((one) => one.id === second), seen = {}
      await ask(ann, 'rooms.archive', { room: second, on: true }); if (!await until(async () => (await row())?.archived, 10_000)) return { there: null, seen: 'not archived' }
      seen.room = (await ask(ann, 'rooms.start_chat', { user: cleo.owner.user })).room === second; seen.back = Boolean(await until(async () => !(await row())?.archived, 10_000))
      if (!seen.back) await ask(ann, 'rooms.archive', { room: second, on: false })
      return { there: !seen.room ? null : !seen.back, seen }
    },
  },
  B555: {
    words: 'The camera that was chosen in a call is pulled out: “Turn the camera on” asks for a permission from then on, although another camera is there',
    async run({ ann, cleo, second }) {
      const { page } = ann, seen = {}
      await ann.enter(second); await ann.button('Video call').first().click(); await cleo.button('Answer').first().click({ timeout: 30_000 })
      await page.locator('section.call[data-status=on]').waitFor({ timeout: 40_000 })
      await secondCamera(ann); await ann.button('Microphone, camera and speaker').click(); const list = page.locator('.dialog select').nth(1); await list.waitFor({ timeout: 8000 }); await wait(500)
      const now = await list.inputValue(), other = (await list.locator('option').evaluateAll((all) => all.map((one) => one.value))).findLast((one) => one !== now && one !== 'default')
      if (!other) return { there: null, seen: 'only one camera' }
      await list.selectOption(other); await wait(1500); await ann.button('Done').click()
      await ann.button('Turn the camera off').click(); await wait(1000)
      await page.evaluate(() => { window.gone = true })
      await ann.button('Turn the camera on').click(); seen.on = Boolean(await until(async () => await ann.button('Turn the camera off').count(), 8000)); seen.said = (await ann.look()).toasts
      await ann.button('Leave the call').first().click(); await until(async () => !(await cleo.look()).call, 15_000)
      return { there: !seen.on, seen }
    },
  },
  B556: {
    words: 'Whoever is added to a group during its call stands there with a piece of their address instead of their name',
    async run({ ann, cleo }, c) {
      const hal = (await c.add('hal', ['desktop'])).gadgets[0], room = await c.together(ann.owner, [cleo.owner], `Call ${Date.now() % 1000}`), seen = {}
      await ann.enter(room); await ann.button('Voice call').first().click(); await cleo.button('Answer').first().click({ timeout: 30_000 }); await ann.page.locator('section.call[data-status=on]').waitFor({ timeout: 40_000 })
      await ask(ann, 'rooms.invite', { room, user: hal.owner.user }); await until(async () => (await ask(hal, 'rooms.list')).rooms?.some((one) => one.id === room), 20_000); seen.accepted = await ask(hal, 'rooms.accept', { room })
      if (!await until(async () => (await hal.rooms())?.some((one) => one.id === room && !one.invited), 20_000)) return { there: null, seen: { ...seen, row: (await hal.rooms())?.find((one) => one.id === room) } }
      await wait(1000); await hal.enter(room); await wait(1500); await hal.page.getByRole('button', { name: /^(Join|Voice call)/ }).first().click()
      const names = () => ann.page.locator('section.call').innerText(); const short = hal.owner.user.slice(1).split(':')[0]
      seen.there = Boolean(await until(async () => (await names()).toLowerCase().includes(short.slice(0, 3)), 30_000)); await wait(3000); seen.names = await names()
      for (const g of [hal, cleo, ann]) await g.button('Leave the call').first().click().catch(() => {})
      return { there: !seen.there ? null : !seen.names.includes('Hal'), seen }
    },
  },
  B557: {
    words: 'Someone is changing a message when the app locks: afterwards the old words stand there, and nobody says that the change is gone',
    async run({ ann, pair }) {
      const code = '314159', seen = {}; let on = false
      try {
        await ann.enter(pair); await ann.field.fill('the old words'); await ann.button('Send').click(); await until(async () => (await ann.messages()).some((one) => one.text === 'the old words' && one.event), 10_000)
        await settings(ann, 'App lock'); await ann.page.getByLabel('Passcode', { exact: true }).fill(code); await ann.page.getByLabel('Again').fill(code); await ann.button('Turn on').click(); await ann.button('Lock now').waitFor(); on = true
        await ann.home(); await ann.enter(pair); await ann.page.locator('.bubble', { hasText: 'the old words' }).last().click({ button: 'right' }); await ann.page.locator('.menu').getByText('Edit').click(); await wait(300)
        await ann.field.fill('the old words, and many new ones'); await wait(300)
        // As when nobody has touched it for a while.
        await ann.page.evaluate(() => { const now = Date.now; Date.now = () => now() + 24 * 3_600_000 }); if (!await until(async () => (await ann.look()).heading === 'Locked.', 15_000)) return { there: null, seen: 'it doesn’t lock' }
        await ann.page.evaluate(() => { const now = Date.now; Date.now = () => now() - 24 * 3_600_000 }); await unlock(ann, code)
        seen.said = Boolean(await until(async () => (await ann.look()).toasts.some((one) => /before your change was saved/.test(one.text ?? one)), 5000))
        return { there: !seen.said, seen }
      } finally {
        await ann.reload()
        // With a passcode a new page is always locked. On a slow machine it takes a moment until it says so.
        if (on && await until(async () => (await ann.look()).heading === 'Locked.', 40_000)) await unlock(ann, code)
        if (on) { await settings(ann, 'App lock'); await ann.button('Turn app lock off').click(); await ann.page.getByLabel('Your passcode').fill(code); await ann.button('Turn off').click(); await wait(1500) }
      }
    },
  },
  B559: {
    words: 'Someone reads further up when the connection is gone for a while: afterwards they stand at the newest messages, and what they never got to counts as read',
    async run({ ann, ben }, c) {
      const room = await longChat(c, ann, ben, 'Long break', 150), seen = {}
      await ann.enter(room); await until(async () => (await ann.messages()).length > 20, 10_000); await wait(1000)
      for (let n = 0; n < 6; n++) { await ann.page.locator('.timeline').hover(); await ann.page.mouse.wheel(0, -900); await wait(250) }
      const before = await reading(ann); ann.engine.line.set('cut'); await wait(2000)
      await sayMany(ben, room, 'Meanwhile', 160); ann.engine.line.set('good')
      const unread = async () => (await ann.rooms())?.find((one) => one.id === room)?.unread ?? 0
      if (!await until(async () => (await unread()) >= 150, 45_000)) return { there: null, seen: { ...seen, unread: await unread() } }
      const after = await until(async () => { const now = await reading(ann); return now.text === before.text && now }, 12_000); await wait(1500)
      Object.assign(seen, { before, after: after || await reading(ann), unread: await unread(), badge: await ann.page.locator('.to-end .badge').innerText().catch(() => '') })
      return { there: !after || Math.abs(after.at - before.at) > 60 || seen.unread < 150 || !/^(1[56]\d|99)/.test(seen.badge), seen }
    },
  },
  B560: {
    words: 'Someone opens a chat with 45 new messages through the search: the arrow doesn’t say that anything waits, and takes them past all of it',
    async run({ ann, ben, second }, c) {
      const word = `osprey${Date.now() % 10_000}`, room = await longChat(c, ann, ben, 'Searched', 60, `The ${word} was here`), seen = {}
      await ann.enter(second); await sayMany(ben, room, 'New', 45); await until(async () => ((await ann.rooms())?.find((one) => one.id === room)?.unread ?? 0) >= 45, 30_000)
      const field = ann.page.locator('.chat-list input[type=search]'), results = ann.page.locator('.chat-list .chat-row', { hasText: word })
      await field.fill(word); if (!await until(async () => await results.count(), 15_000)) { await field.fill(''); return { there: null, seen: 'not found' } }
      await results.last().click(); const badge = ann.page.locator('.to-end .badge'); await until(async () => (await ann.messages()).some((one) => one.text?.includes(word)), 10_000); await wait(1500); await field.fill('')
      seen.badge = await badge.innerText({ timeout: 1000 }).catch(() => ''); await ann.page.locator('.to-end').click(); await wait(1500)
      seen.line = await ann.page.evaluate(() => { const at = document.querySelector('.new-line')?.getBoundingClientRect(); return Boolean(at && at.top > 0 && at.bottom < innerHeight) })
      await ann.page.locator('.to-end').click(); seen.end = Boolean(await until(async () => !(await ann.page.locator('.to-end').count()), 5000))
      return { there: Number(seen.badge) < 40 || !seen.line || !seen.end, seen }
    },
  },
  B561: {
    words: 'Someone reads further up and makes the window narrower: another part of the chat stands there',
    async run({ ann, ben }, c) {
      const room = await longChat(c, ann, ben, 'Narrow', 90, 'Hello', 'and this goes on for a while, so that it needs more lines when the window gets narrower, as most things that people write to each other do'), seen = {}
      await ann.enter(room); await until(async () => (await ann.messages()).length > 20, 10_000); await wait(800)
      for (let n = 0; n < 5; n++) { await ann.page.locator('.timeline').hover(); await ann.page.mouse.wheel(0, -900); await wait(250) }
      const size = ann.page.viewportSize() ?? await ann.page.evaluate(() => ({ width: innerWidth, height: innerHeight })); seen.before = await reading(ann)
      await ann.page.setViewportSize({ width: 760, height: size.height }); await wait(1200); seen.after = await reading(ann)
      await ann.page.setViewportSize(size); await wait(1200); seen.back = await reading(ann)
      return { there: seen.after.text !== seen.before.text || seen.back.text !== seen.before.text, seen }
    },
  },
  B562: {
    words: 'The last message disappears while someone reads further up: the arrow says that something new is there',
    async run({ ann, ben }, c) {
      const room = await longChat(c, ann, ben, 'Goes away', 60), seen = {}; await ann.enter(room); await wait(1000)
      await ask(ben, 'timeline.send', { room, text: 'Gone in a moment', mentions: [], disappearing: 12 }); if (!await until(async () => (await ann.messages()).at(-1)?.text === 'Gone in a moment', 10_000)) return { there: null, seen: 'it didn’t come' }
      await wait(1500); await ann.page.locator('.timeline').hover(); await ann.page.mouse.wheel(0, -900); await wait(800)
      if (!await until(async () => !(await ann.messages()).some((one) => one.text === 'Gone in a moment'), 25_000)) return { there: null, seen: 'it stays' }
      await wait(500); const badge = () => ann.page.locator('.to-end .badge').innerText({ timeout: 500 }).catch(() => ''); seen.first = await badge(); await ann.page.mouse.wheel(0, 60); await wait(1000); seen.then = await badge()
      return { there: Boolean(seen.first || seen.then), seen }
    },
  },
  B563: {
    words: 'After a jump to a message far back everything from there to the end is drawn, and the app stands still for seconds',
    async run({ ann, ben }, c) {
      const word = `puffin${Date.now() % 10_000}`, room = await longChat(c, ann, ben, 'Far back', 520, `The ${word} was here`), seen = {}
      await ann.enter(room); await wait(1000); const field = ann.page.locator('.chat-list input[type=search]'), results = ann.page.locator('.chat-list .chat-row', { hasText: word })
      await field.fill(word); if (!await until(async () => await results.count(), 15_000)) { await field.fill(''); return { there: null, seen: 'not found' } }
      await results.last().click(); await until(async () => (await ann.messages()).some((one) => one.text?.includes(word)), 30_000); await wait(800); await field.fill('')
      const rows = () => ann.page.locator('.timeline .message').count(); seen.rows = await rows(); seen.place = await reading(ann)
      // Everything is still there for whoever scrolls down.
      for (let n = 0; n < 60 && await ann.page.locator('.to-end').count(); n++) { await ann.page.locator('.timeline').hover(); await ann.page.mouse.wheel(0, 2500); await wait(60) }
      seen.end = (await ann.messages()).at(-1)?.text; seen.arrow = await ann.page.locator('.to-end').count()
      seen.engine = (await lastOf(room, ann, ben)).map((one) => one.at(-1)); seen.view = await ann.page.evaluate(() => { const view = document.querySelector('.timeline'); return [view.scrollHeight - view.scrollTop - view.clientHeight, view.querySelectorAll('.message').length] })
      return { there: seen.rows > 350 || seen.arrow > 0 || !/5[12]\d$/.test(seen.end ?? ''), seen }
    },
  },
  B564: {
    words: 'Someone presses the same emoji three times in the picker, and three different ones stand there',
    async run({ ann, second }) {
      await ann.enter(second); await ann.field.fill(''); await ann.button('Emoji').click(); const grid = ann.page.locator('.emoji-picker .emoji-grid button')
      for (const nth of [20, 40, 60]) await grid.nth(nth).click(); await ann.page.keyboard.press('Escape'); await ann.field.fill(''); await ann.button('Emoji').click()
      const box = await grid.nth(2).boundingBox(); for (let n = 0; n < 3; n++) { await ann.page.mouse.click(box.x + box.width / 2, box.y + box.height / 2); await wait(150) }
      const said = [...new Intl.Segmenter().segment(await ann.field.inputValue())].map((one) => one.segment); await ann.page.keyboard.press('Escape'); await ann.field.fill('')
      return { there: said.length !== 3 ? null : new Set(said).size > 1, seen: said }
    },
  },
  B565: {
    words: 'In a call the app says to compare pictures, and the other one never learns that they were asked',
    async run({ ann, cleo }, c) {
      const hal = (await c.add('hal', ['desktop'])).gadgets[0], room = await c.together(ann.owner, [hal.owner]), seen = {}
      await ann.enter(room); await ann.button('Voice call').first().click(); await hal.button('Answer').first().click({ timeout: 30_000 }); await hal.page.locator('section.call[data-status=on]').waitFor({ timeout: 40_000 })
      await ask(ann, 'trust.verify', { user: hal.owner.user }); const toasts = async () => (await hal.look()).toasts.map((one) => one.text ?? one)
      seen.said = Boolean(await until(async () => (await toasts()).some((one) => /wants to compare pictures/.test(one)), 10_000)); if (!seen.said) seen.toasts = await toasts()
      await ann.button('Leave the call').first().click(); await until(async () => !(await hal.look()).call, 15_000); await wait(1500); seen.later = await hal.button('Start').count(); await hal.tidy(); await ann.tidy()
      return { there: !seen.later && !seen.said ? null : !seen.said, seen }
    },
  },
  B566: {
    words: 'A sound file from elsewhere is sent: it can’t be played, says a wrong length, or has another name when it’s saved',
    async run({ ann, ben, pair }) {
      const seen = {}, rate = 8000, seconds = 4, wav = Buffer.alloc(44 + rate * seconds * 2); wav.write('RIFF', 0); wav.writeUInt32LE(wav.length - 8, 4); wav.write('WAVEfmt ', 8); wav.writeUInt32LE(16, 16); wav.writeUInt16LE(1, 20); wav.writeUInt16LE(1, 22); wav.writeUInt32LE(rate, 24); wav.writeUInt32LE(rate * 2, 28); wav.writeUInt16LE(2, 32); wav.writeUInt16LE(16, 34); wav.write('data', 36); wav.writeUInt32LE(wav.length - 44, 40)
      for (let at = 0; at < rate * seconds; at++) wav.writeInt16LE(Math.round(8000 * Math.sin(at / 3)), 44 + at * 2)
      const name = `rain${Date.now() % 10_000}.wav`; await ann.enter(pair); await ann.page.getByTestId('files').setInputFiles({ name, mimeType: 'audio/wav', buffer: wav })
      await ann.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click()
      await ben.enter(pair); const row = ben.page.locator('.message', { hasText: name }).last(); if (!await until(async () => await row.count(), 20_000)) return { there: null, seen: { ...seen, chat: await lastOf(pair, ann, ben) } }
      await row.getByRole('button', { name: /^Play/ }).first().click(); await wait(1500); seen.playing = await row.getByRole('button', { name: /^(Pause|Stop)/ }).count(); await wait(4000); seen.over = await row.getByRole('button', { name: /^Play/ }).count(); seen.words = (await row.innerText()).replace(/\s+/g, ' '); seen.toasts = (await ben.look()).toasts
      return { there: !seen.playing || !seen.over || !/0:04/.test(seen.words), seen }
    },
  },
  B567: {
    words: '“Change passcode”: a wrong old one isn’t said at its field, or the old one still opens the app afterwards',
    async run({ ann }) {
      const seen = {}, [one, two] = ['161803', '141421']; let code = null; const { page } = ann
      try {
        await settings(ann, 'App lock'); await page.getByLabel('Passcode', { exact: true }).fill(one); await page.getByLabel('Again').fill(one); await ann.button('Turn on').click(); await ann.button('Lock now').waitFor(); code = one
        const change = async (now, next) => { await page.getByLabel('Passcode now').fill(now); await page.getByLabel('New passcode').fill(next); await page.getByLabel('Again').fill(next); await page.getByRole('button', { name: 'Change', exact: true }).click() }
        await wait(700); await ann.button('Change passcode').click(); await change('000000', two); seen.wrong = await until(async () => (await page.locator('.field', { hasText: 'Passcode now' }).innerText()).split('\n').slice(1).join(' '), 8000)
        await wait(1500); await change(one, two); seen.changed = Boolean(await until(async () => await ann.button('Change passcode').count(), 30_000)); if (seen.changed) code = two
        await ann.button('Lock now').click(); await until(async () => (await ann.look()).heading === 'Locked.', 15_000)
        await page.getByLabel('Passcode').fill(one); await ann.button('Unlock').click(); await wait(2500); seen.old = (await ann.look()).heading === 'Locked.' ? 'refused' : 'opens'; await wait(1500)
        if (seen.old === 'refused') { await unlock(ann, two); seen.opens = Boolean(await until(async () => (await ann.look()).heading === 'home', 15_000)) }
        return { there: !seen.wrong || !seen.changed || seen.old !== 'refused' || !seen.opens, seen }
      } catch (error) {
        // What the page shows after the clean-up says nothing about where it stood.
        return { there: null, seen: { ...seen, error: error.message.split('\n')[0], page: (await page.locator('.dialog, dialog, [role=dialog]').last().innerText().catch(() => page.locator('body').innerText())).slice(0, 900), state: await ask(ann, 'app.state') } }
      } finally {
        if ((await ann.look()).heading === 'Locked.') await unlock(ann, code)
        if (code) { await settings(ann, 'App lock'); await wait(700); await ann.button('Turn app lock off').click(); await page.getByLabel('Your passcode').fill(code); await wait(700); await ann.button('Turn off').click(); await until(async () => !(await ask(ann, 'app.state')).has_passcode, 15_000); await wait(700) }
      }
    },
  },
  B568: {
    words: 'Someone who has chats, but no group, reads “Start your first chat” under “Groups”; and a reply can’t be seen while a voice message waits',
    async run({ ben }, c) {
      const ida = (await c.add('ida', ['desktop'])).gadgets[0], room = await c.together(ben.owner, [ida.owner]), seen = {}; await ida.home()
      await ida.page.getByRole('tab', { name: 'Groups' }).click(); await wait(500); seen.groups = await ida.page.locator('.chat-list .empty').innerText().catch(() => ''); await ida.page.getByRole('tab', { name: 'All' }).click()
      await ask(ben, 'timeline.open', { room }); await ask(ben, 'timeline.send', { room, text: 'Say something', mentions: [] }); await ida.enter(room); await until(async () => (await ida.messages()).some((one) => one.text === 'Say something'), 10_000)
      const other = await c.together(ben.owner, [ida.owner], `Other ${Date.now() % 1000}`); await ida.enter(room)
      await ida.button('Record a voice message').click(); await wait(2000); await ida.page.locator(`.chat-list [data-room="${other}"]`).click(); await wait(1500); await ida.page.locator(`.chat-list [data-room="${room}"]`).click(); await wait(1000)
      if (!await ida.page.getByText('Not sent', { exact: true }).count()) return { there: null, seen: { ...seen, waits: false } }
      await ida.page.locator('.bubble', { hasText: 'Say something' }).last().click({ button: 'right' }); await ida.page.locator('.menu').getByText('Reply').click(); await wait(400)
      seen.reply = await ida.page.locator('.composer .editing').innerText({ timeout: 1000 }).catch(() => ''); await ida.button('Throw away').click(); await wait(400); seen.after = await ida.page.locator('.composer .editing').count()
      return { there: /first chat/.test(seen.groups) || !/Reply to/.test(seen.reply) || !seen.after, seen }
    },
  },
  B569: {
    words: 'The first new message is longer than the screen: the arrow to the end never goes there',
    async run({ ann, ben, pair }, c) {
      const room = await longChat(c, ann, ben, 'Long one', 20), seen = {}; await ann.enter(pair); await ask(ben, 'timeline.open', { room })
      await ask(ben, 'timeline.send', { room, text: `Very long\n${'and on it goes\n'.repeat(90)}`, mentions: [] }); await sayMany(ben, room, 'After it', 12)
      seen.counted = Boolean(await until(async () => ((await ann.rooms())?.find((one) => one.id === room)?.unread ?? 0) >= 13, 45_000)); await ann.enter(room); await wait(1200)
      const arrow = ann.page.locator('.to-end'); if (!await arrow.count()) return { there: null, seen: { ...seen, ...await reading(ann), unread: (await ann.rooms())?.find((one) => one.id === room)?.unread, ...await ann.page.evaluate(() => { const view = document.querySelector('.timeline'); return { left: view.scrollHeight - view.scrollTop - view.clientHeight, line: document.querySelectorAll('.new-line').length } }) } }
      for (seen.presses = 0; seen.presses < 4 && await arrow.count(); seen.presses++) { await arrow.click(); await wait(900) }
      return { there: Boolean(await arrow.count()), seen }
    },
  },
  B570: {
    words: 'The disk is full for a moment while a photo is on its way: whoever sent it never sees it any more',
    async run({ ann, pair, second }, c) {
      const seen = [], look = () => ann.page.evaluate(() => [...document.querySelectorAll('.message')].filter((one) => /shore \d/.test(one.innerText)).map((one) => `${one.innerText.match(/shore \d+/)[0]} ${one.querySelector('img') ? 'shown' : one.querySelector('.picture-gone')?.dataset.why ?? 'waits'} ${one.dataset.state ?? ''}`))
      for (let n = 0; n < 12; n++) {
        await ann.enter(pair); await ann.page.getByTestId('files').setInputFiles(file(c, 'photo', `full${n}`)); await ann.page.getByRole('dialog').getByLabel('Caption').fill(`shore ${n}`)
        await ann.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click()
        await wait([200, 300, 400, 500, 600, 700, 900, 1100, 1300, 1600, 2000, 3000][n]); ann.engine.fullDisk(true); if (n % 3 === 1) { await ann.enter(second); await wait(300); await ann.enter(pair) }
        await wait(2000); seen.push((await look()).at(-1)); ann.engine.fullDisk(false); await wait(500); await until(async () => !await ann.page.getByRole('dialog').count(), 20_000); await ann.tidy()
      }
      // A picture far above the window isn't opened before somebody comes near it.
      const all = async () => {
        const each = ann.page.locator('.message', { hasText: /shore \d/ }), said = []
        for (let n = 0; n < await each.count(); n++) { const one = each.nth(n); await one.scrollIntoViewIfNeeded(); await until(async () => await one.locator('img').count(), 6000, 100); said.push(await one.evaluate((one) => `${one.innerText.match(/shore \d+/)[0]} ${one.querySelector('img') ? 'shown' : one.querySelector('.picture-gone')?.dataset.why ?? 'waits'} ${one.dataset.state ?? ''}`)) }
        return said
      }
      await wait(2000); const after = await all(); await ann.enter(second); await ann.enter(pair); await wait(1500); const again = await all()
      return { there: !again.length || again.some((one) => !/shown/.test(one)), seen: { seen, after, again } }
    },
  },
  B571: {
    words: 'As long as the disk is full no picture opens, neither one that is on the device nor one that comes',
    async run({ ann, ben, pair }, c) {
      const send = async (name) => {
        await ann.enter(pair); await ann.page.getByTestId('files').setInputFiles(file(c, 'photo', name)); await ann.page.getByRole('dialog').getByLabel('Caption').fill(name)
        await ann.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click(); return until(async () => (await texts(ben)).includes(name), 20_000)
      }
      const shown = (name) => ben.page.locator('.message', { hasText: name }).locator('.picture-button img').count()
      await ben.enter(pair); await send('lighthouse'); if (!(await until(() => shown('lighthouse'), 15_000))) return { there: null, seen: 'it never came' }
      await ben.home(); await wait(1500); ben.engine.fullDisk(true)
      try {
        await ben.reload(); await until(async () => (await ben.look()).heading === 'home'); await ben.enter(pair)
        const old = Boolean(await until(() => shown('lighthouse'), 8000)); return { there: !old, seen: { old, problems: (await ben.look()).problems } }
      } finally { ben.engine.fullDisk(false) }
    },
  },
  B572: {
    words: '“Cancel” in a question that is already under way only hides it: the device is removed, or the account deleted, all the same',
    async run({ ann }, c) {
      const seen = {}; await settings(ann, 'Devices'); await ann.button('Rename').first().click(); const box = ann.page.getByRole('dialog', { name: 'Rename device' })
      await box.getByLabel('Name').fill('A desk'); const engine = await tamper(ann, { 'trust.rename_device': { hold: true } })
      await box.getByRole('button', { name: 'Save' }).click(); await until(() => engine.held(), 5000)
      await box.getByRole('button', { name: 'Cancel' }).click({ timeout: 1500 }).catch(() => {}); await ann.page.keyboard.press('Escape'); await wait(500)
      seen.stays = await box.count(); await engine.honest(); seen.goes = Boolean(await until(async () => !await box.count(), 8000)); await ann.home()
      return { there: !seen.stays || !seen.goes, seen }
    },
  },
  B573: {
    words: 'A new password doesn’t go through after its page was closed, and nobody hears of it',
    async run({ ann }, c) {
      await settings(ann, 'Account'); const box = ann.page.locator('.settings')
      await box.getByLabel('Password now').fill('not this one at all'); await box.getByLabel('New password').fill('a longer phrase 1'); await box.getByLabel('Again').fill('a longer phrase 1')
      ann.engine.line.far = 2500; await ann.button('Change password').click(); await wait(400); await ann.home()
      const said = await until(async () => (await ann.look()).toasts.map((one) => one.text).find((one) => /password/.test(one)), 25_000); ann.engine.line.far = 0
      return { there: !said, seen: said }
    },
  },
  B574: {
    words: 'Two people press “Verify” at the same moment, or one of them twice, and the check is stopped on both sides',
    async run({ ann }, c) {
      const gus = (await c.add('gus', ['phone'])).gadgets[0], room = await c.together(ann.owner, [gus.owner]), seen = {}; await ann.enter(room); await gus.enter(room); await wait(1500)
      const all = [ann, gus]; for (const g of all) g.engine.line.far = 700
      seen.asked = await Promise.all([ask(ann, 'trust.verify', { user: gus.owner.user }), ask(gus, 'trust.verify', { user: ann.owner.user })])
      const looks = () => Promise.all(all.map(async (g) => (await g.page.getByRole('dialog').first().innerText({ timeout: 1000 }).catch(() => '')).replace(/\s+/g, ' ').slice(0, 160)))
      await until(async () => (await looks()).some((one) => /Start|stopped/.test(one)), 15_000); await wait(3000); seen.looks = await looks(); for (const g of all) g.engine.line.far = 0
      const start = await Promise.all(all.map((g) => pressing(g, 'Start', 1500)))
      seen.pictures = Boolean(await until(async () => (await ann.page.getByTestId('emoji').count()) && (await gus.page.getByTestId('emoji').count()), 25_000)); seen.start = start.map(Boolean)
      for (const g of all) { await g.page.keyboard.press('Escape'); await wait(300) } await wait(1500); for (const g of all) await pressing(g, 'Close', 1500)
      const twice = await Promise.all([ask(ann, 'trust.verify', { user: gus.owner.user }), ask(ann, 'trust.verify', { user: gus.owner.user })]); seen.same = twice[0].flow === twice[1].flow
      seen.after = await until(async () => { const now = await looks(); return /Start/.test(now[1]) && !/stopped/.test(now[0]) && now }, 10_000); for (const g of all) { await g.page.keyboard.press('Escape'); await wait(300) }
      return { there: !seen.pictures || !seen.same || !seen.after, seen }
    },
  },
  B575: {
    words: 'The search finds no Latin word in a Chinese sentence, and no word whose accents a Mac wrote on their own; and a corrected message has the day of its correction there',
    async run({ ann, ben, pair }, c) {
      const seen = {}, id = Date.now() % 10000, find = async (query) => (await ask(ann, 'timeline.search', { query })).results ?? []
      await ask(ben, 'timeline.open', { room: pair }); for (const text of [`明天用Zoom${id}开会`, `Ча\u{438}\u{306}ник${id}.pdf`, `lihgthouse${id}`]) await ask(ben, 'timeline.send', { room: pair, text, mentions: [] })
      const mine = async (g, text) => (await ask(g, 'timeline.open', { room: pair })).items?.find((one) => one.text === text)
      const first = await until(() => mine(ben, `lihgthouse${id}`).then((one) => one?.event && one), 10_000); await wait(4000); await ask(ben, 'timeline.edit', { room: pair, event: first.event, item: first.id, text: `lighthouse${id}`, mentions: [] })
      if (!await until(() => mine(ann, `lighthouse${id}`), 15_000)) return { there: null, seen: 'the correction didn’t come' }
      seen.zoom = Boolean(await until(async () => (await find(`zoom${id}`)).length, 8000)); seen.accent = Boolean(await until(async () => (await find('чайник')).length, 5000))
      const hit = await until(async () => (await find(`lighthouse${id}`))[0], 8000); seen.late = hit && hit.at - first.at
      return { there: !hit ? null : !seen.zoom || !seen.accent || Math.abs(seen.late) > 2500, seen }
    },
  },
  B576: {
    words: 'Somebody is named with an @ in a group and sees nothing of it in the list; and “typing” doesn’t show to whoever opens the chat after it began',
    async run({ ann, ben, cleo, pair }, c) {
      const seen = {}, room = await c.together(ben.owner, [ann.owner, cleo.owner], 'Who is meant'); await ann.enter(pair)
      const badge = () => ann.page.locator('.chat-row', { hasText: 'Who is meant' }).locator('.badge').innerText({ timeout: 1000 }).catch(() => '')
      await ask(ben, 'timeline.open', { room }); await ask(ben, 'timeline.send', { room, text: 'nobody in particular', mentions: [] }); await until(async () => /1/.test(await badge()), 15_000); seen.plain = await badge()
      await ask(ben, 'timeline.send', { room, text: '@Ann can you come?', mentions: [ann.owner.user] }); await until(async () => /2/.test(await badge()), 15_000); seen.named = await badge()
      await ask(ben, 'timeline.typing', { room, on: true }); await wait(1500); await ann.enter(room); const typed = setInterval(() => void ask(ben, 'timeline.typing', { room, on: true }).catch(() => {}), 2000); seen.typing = Boolean(await until(async () => /typing/i.test(await ann.page.locator('.conversation').innerText()), 15_000)); clearInterval(typed); await ask(ben, 'timeline.typing', { room, on: false })
      return { there: /@/.test(seen.plain) || !/@/.test(seen.named) || !seen.typing, seen }
    },
  },
  B577: {
    words: 'The picture of a group can’t be taken off again; and whoever left has only their address under a reaction',
    async run({ ann, ben, cleo }, c) {
      const seen = {}, room = await c.together(ann.owner, [ben.owner, cleo.owner], 'With a picture'); await ann.enter(room)
      await ask(cleo, 'timeline.open', { room }); await ask(cleo, 'timeline.send', { room, text: 'I go soon', mentions: [] }); const event = await until(async () => (await ann.messages()).find((one) => one.text === 'I go soon')?.event, 15_000)
      await until(async () => !(await ask(cleo, 'timeline.react', { room, event, key: '👍' })).code, 10_000, 500); const chip = ann.page.locator(`.message[data-event="${event}"] .reactions button`).first(); await until(() => chip.count(), 10_000)
      await ann.page.locator('.conversation-title').click(); const details = ann.page.locator('.details'); await details.locator('input[type=file]').setInputFiles(file(c, 'photo', 'group577'))
      const picture = async () => (await ann.rooms()).find((one) => one.id === room)?.avatar, off = details.getByRole('button', { name: 'Remove the picture' })
      if (!await until(picture, 20_000)) return { there: null, seen: 'no picture' }
      seen.button = Boolean(await until(() => off.count(), 3000)); if (seen.button) { await off.click(); seen.off = Boolean(await until(async () => !await picture(), 15_000)) }
      await ann.page.keyboard.press('Escape'); await ask(cleo, 'rooms.leave', { room }); await until(async () => ((await ask(ann, 'rooms.info', { room })).people ?? []).length === 2, 20_000); await wait(1000)
      await chip.click({ button: 'right' }); await wait(400); seen.who = await ann.page.locator('.menu [role=menuitem]').allInnerTexts(); seen.title = await chip.getAttribute('title').catch(() => null); seen.label = await chip.getAttribute('aria-label').catch(() => null); await ann.page.keyboard.press('Escape')
      return { there: !seen.off || !/Cleo/.test(JSON.stringify([seen.who, seen.title, seen.label])), seen }
    },
  },
  B578: {
    words: 'A question stands over a message, or a voice message plays, when the connection comes back after a while: the window closes by itself, and the sound stops',
    async run({ ann, ben }, c) {
      const room = await c.together(ben.owner, [ann.owner], `Held ${Date.now() % 1000}`), seen = {}; await ann.enter(room); await ann.field.fill('take this away'); await ann.button('Send').click()
      const event = await until(async () => (await ann.messages()).find((one) => one.text === 'take this away' && one.event)?.event, 10_000); await wait(1000)
      await ann.page.locator('.bubble', { hasText: 'take this away' }).last().click({ button: 'right' }); await ann.page.locator('.menu').getByText('Delete for everyone').click()
      const question = ann.page.getByRole('dialog', { name: 'Delete for everyone?' }); await question.waitFor()
      ann.engine.line.set('cut'); await sayMany(ben, room, 'Meanwhile', 70); await until(async () => /sent/.test((await lastOf(room, ben))[0].at(-1)), 30_000); await wait(1500); ann.engine.line.set('good')
      let gone = 0; const rows = () => ann.page.locator(`.message[data-event="${event}"]`).count()
      await until(async () => { if (!await question.count()) gone++; seen.away ||= !await rows(); return (await ann.rooms())?.find((one) => one.id === room)?.preview?.content.text?.startsWith('Meanwhile') && (await lastOf(room, ann))[0].at(-1).includes('Meanwhile') }, 40_000, 100); await wait(1500)
      seen.gone = gone; seen.stands = await question.count(); if (seen.stands) await question.getByRole('button', { name: 'Delete' }).click(); const began = Date.now()
      const now = async () => (await wholeChat(ben, room)).find((one) => one.event === event)?.kind
      seen.deleted = Boolean(await until(async () => (await now()) === 'deleted', 60_000)); seen.took = Date.now() - began; if (!seen.deleted) seen.kinds = await Promise.all([ann, ben].map(async (g) => { const items = (await ask(g, 'timeline.open', { room })).items ?? []; return [items.length, items.find((one) => one.event === event)?.kind ?? null] }))
      return { there: !seen.stands || Boolean(gone) || !seen.deleted, seen }
    },
  },
  B579: {
    words: 'Someone is taken out of a group where messages disappear, that is switched off, and they are asked back: what they write still disappears, for everybody',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], `Back again ${Date.now() % 1000}`), seen = {}, time = async (g) => (await ask(g, 'rooms.info', { room })).disappearing ?? 0
      await ask(ann, 'rooms.change', { room, disappearing: 86_400 }); await ask(ann, 'timeline.open', { room }); await ask(ann, 'timeline.send', { room, text: 'for a day', mentions: [] })
      if (!await until(async () => (await time(ben)) === 86_400, 20_000)) return { there: null, seen: 'no timer' }
      await wait(1500); await ask(ann, 'rooms.remove', { room, user: ben.owner.user }); await until(async () => (await ben.rooms())?.find((one) => one.id === room)?.left, 20_000)
      await ask(ann, 'rooms.change', { room, disappearing: 0 }); await wait(1500); seen.asked = (await ask(ann, 'rooms.invite', { room, user: ben.owner.user })).error ?? true
      if (!await until(async () => (await ben.rooms())?.find((one) => one.id === room)?.invited, 20_000)) return { there: null, seen: { ...seen, invited: false } }
      seen.accepted = (await ask(ben, 'rooms.accept', { room })).error ?? true; await until(async () => (await time(ben)) === 0, 15_000); seen.ben = await time(ben); seen.ann = await time(ann)
      return { there: seen.ann !== 0 ? null : seen.ben !== 0, seen }
    },
  },
  B580: {
    words: 'Someone archives a group, is taken out of it and asked back: after “Accept” it’s nowhere in the list',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], `Archive ${Date.now() % 1000}`), row = async () => (await ben.rooms())?.find((one) => one.id === room), seen = {}
      await ask(ben, 'rooms.archive', { room, on: true }); if (!await until(async () => (await row())?.archived, 10_000)) return { there: null, seen: 'not archived' }
      await ask(ann, 'rooms.remove', { room, user: ben.owner.user }); await until(async () => (await row())?.left, 20_000); await ask(ann, 'rooms.invite', { room, user: ben.owner.user })
      if (!await until(async () => (await row())?.invited, 20_000)) return { there: null, seen: 'not invited' }
      await ask(ben, 'rooms.accept', { room }); await until(async () => { const now = await row(); return now && !now.invited && !now.left && !now.archived }, 10_000); seen.row = await row()
      return { there: !seen.row || seen.row.archived, seen: { archived: seen.row?.archived, invited: seen.row?.invited, left: seen.row?.left } }
    },
  },
  B581: {
    words: 'Someone blocks a contact without a connection: the app says that it failed, they’re blocked all the same, and the chat stays for good',
    async run(_, c) {
      const lena = (await c.add('lena', ['phone'])).gadgets[0], hal = (await c.add('hal', ['phone'])).gadgets[0], room = await c.together(hal.owner, [lena.owner]), seen = {}
      await lena.enter(room); lena.engine.line.set('cut'); await wait(1500)
      try {
        await lena.button('Chat details').click(); await lena.page.getByText(/^Block /).click(); await lena.page.getByRole('dialog').getByRole('button', { name: 'Block', exact: true }).click()
        seen.said = await until(async () => (await lena.page.locator('.toast').allInnerTexts()).find((one) => /connection|reached/.test(one)), 20_000); await wait(5500)
      } finally { lena.engine.line.set('good') }
      seen.goes = Boolean(await until(async () => !(await lena.rooms())?.some((one) => one.id === room), 50_000)); await wait(700); seen.blames = (await lena.page.locator('.toast').allInnerTexts()).some((one) => /another device/.test(one)); await ask(lena, 'people.block', { user: hal.owner.user, on: false })
      return { there: !seen.said ? null : !/is blocked/.test(seen.said) || !seen.goes || seen.blames, seen }
    },
  },
  B582: {
    words: 'A second picture that is pasted while the first one waits for “Send” is lost without a word; and “@name” under a photo names nobody',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], `Pasted ${Date.now() % 1000}`), seen = {}; await ann.enter(room); await ask(ben, 'timeline.open', { room })
      const paste = () => ann.page.evaluate(async () => {
        const canvas = Object.assign(document.createElement('canvas'), { width: 40, height: 40 }); canvas.getContext('2d').fillRect(0, 0, 20, 20)
        const data = new DataTransfer(); data.items.add(new File([await new Promise((done) => canvas.toBlob(done))], 'image.png', { type: 'image/png' }))
        document.activeElement.dispatchEvent(new ClipboardEvent('paste', { clipboardData: data, bubbles: true, cancelable: true }))
      })
      await ann.field.click(); await paste(); const { page } = ann, caption = page.getByLabel('Caption'); await caption.waitFor(); await caption.click(); await paste(); await wait(800); seen.pictures = await page.locator('.file-previews figure').count()
      await caption.fill(`@${cleo.owner.name ?? 'Cleo'} is this yours?`); await page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click()
      seen.names = await until(async () => { const { items = [] } = await ask(cleo, 'timeline.open', { room }); const one = items.find((one) => /is this yours/.test(one.text ?? one.caption ?? '')); return one && { mentions: one.mentions ?? null, me: one.mentions_me } }, 20_000)
      return { there: !seen.names ? null : seen.pictures !== 2 || !seen.names.me, seen }
    },
  },
  B583: {
    words: 'Three files go out, and someone goes back to the list meanwhile: the rest is never sent, and nobody says so',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Going out ${Date.now() % 1000}`), seen = {}, { page } = ann; await ann.enter(room)
      await page.getByTestId('files').setInputFiles([file(c, 'big', 'go1'), file(c, 'big', 'go2'), file(c, 'photo', 'go3')]); await page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click(); await wait(250)
      await page.evaluate(() => history.back()); await wait(300); seen.away = !await page.getByTestId('files').count()
      const there = async () => (await ask(ben, 'timeline.open', { room })).items?.filter((one) => one.file || one.type === 'image' || one.type === 'file').length ?? 0
      await until(async () => (await there()) >= 3, 40_000); seen.came = await there(); await ann.enter(room)
      return { there: !seen.away ? null : seen.came < 3, seen }
    },
  },
  B584: {
    words: 'Photos wait for “Send” when the app locks itself: they are gone afterwards, and nobody says so',
    async run({ ann, pair }, c) {
      const seen = {}, { page } = ann; let on = false
      try {
        await settings(ann, 'App lock'); await page.getByLabel('Passcode', { exact: true }).fill('271828'); await page.getByLabel('Again').fill('271828'); await ann.button('Turn on').click(); await ann.button('Lock now').waitFor(); on = true
        await page.keyboard.press('Escape'); await ann.enter(pair); await page.getByTestId('files').setInputFiles([file(c, 'photo', 'wait1'), file(c, 'photo', 'wait2')]); await page.getByLabel('Caption').waitFor(); await wait(300)
        await page.evaluate(() => window.ear.run('app.lock')); if (!await until(async () => (await ann.look()).heading === 'Locked.', 10_000)) return { there: null, seen: 'not locked' }
        await unlock(ann, '271828'); seen.said = await until(async () => (await page.locator('.toast').allInnerTexts()).join(' '), 8000)
        return { there: !/2/.test(seen.said || ''), seen }
      } finally { if (on) { if ((await ann.look()).heading === 'Locked.') await unlock(ann, '271828'); await settings(ann, 'App lock'); await ann.button('Turn app lock off').click(); await page.getByLabel('Your passcode').fill('271828'); await ann.button('Turn off').click(); await wait(1500) } await ann.home() }
    },
  },
  B585: {
    words: 'Someone looks at a photo that fills the screen, or on a phone at the details of a chat: what comes meanwhile counts as read',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Behind it ${Date.now() % 1000}`), seen = {}; await ask(ann, 'timeline.open', { room }); await ben.enter(room); await ben.button('Chat details').click(); await wait(600)
      const unread = async () => (await ask(ben, 'rooms.list')).rooms?.find((one) => one.id === room)?.unread
      await ask(ann, 'timeline.send', { room, text: 'behind the details', mentions: [] }); seen.waits = Boolean(await until(async () => (await unread()) === 1, 10_000)); await wait(1500); seen.unread = await unread()
      await ben.button('Close details').click(); seen.read = Boolean(await until(async () => (await unread()) === 0, 10_000))
      return { there: seen.unread !== 1 || !seen.read, seen }
    },
  },
  B586: {
    words: '“Make admin” is done at one touch, and whoever became one that way can’t give it up',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], `Admins ${Date.now() % 1000}`), seen = {}; const admins = async (g) => ((await ask(g, 'rooms.info', { room })).people ?? []).filter((one) => one.admin).map((one) => one.user_id)
      const press = async (g, who, what) => { await g.enter(room); if (!(await g.look()).details) await g.button('Chat details').click(); await g.page.locator('.details .person', { hasText: who }).first().click({ timeout: 4000 }); await g.page.locator('.menu').getByText(what).click({ timeout: 4000 }) }
      const name = (await ask(ann, 'rooms.info', { room })).people.find((one) => one.user_id === ben.owner.user).name; await press(ann, name, 'Make admin'); await wait(1500); seen.asked = await ann.page.getByRole('dialog', { name: /^Make / }).count(); seen.already = (await admins(ann)).includes(ben.owner.user)
      if (seen.asked) await ann.page.getByRole('dialog').getByRole('button', { name: 'Make admin' }).click(); if (!await until(async () => (await admins(ben)).includes(ben.owner.user), 15_000)) return { there: null, seen }
      seen.menu = await press(ben, name, 'No longer be admin').then(() => true, () => false); if (seen.menu) await ben.page.getByRole('dialog').getByRole('button', { name: 'Give it up' }).click()
      seen.gaveUp = Boolean(await until(async () => !(await admins(cleo)).includes(ben.owner.user), 8000)); await ben.home(); await ann.home()
      return { there: !seen.asked || seen.already || !seen.gaveUp, seen }
    },
  },
  B587: {
    words: '“Remove from group”, and only the server’s answer gets lost: the app says that it failed, and the others never hear who took them out',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], `Lost answer ${Date.now() % 1000}`), seen = {}; await wait(2000)
      const { counts } = ann.engine.line, before = counts.unheard ?? 0; ann.engine.line.set('lost'); try { seen.answer = (await ask(ann, 'rooms.remove', { room, user: ben.owner.user })).error ?? true; seen.met = (counts.unheard ?? 0) > before } finally { ann.engine.line.set('good') }
      seen.out = Boolean(await until(async () => !((await ask(cleo, 'rooms.info', { room })).people ?? []).some((one) => one.user_id === ben.owner.user), 15_000))
      return { there: !seen.met || !seen.out ? null : seen.answer !== true, seen }
    },
  },
  B588: {
    words: 'Someone reads further up with a question open there when the connection comes back after a while: they stand somewhere else afterwards, and what they never got to counts as read',
    async run({ ann, ben }, c) {
      const room = await longChat(c, ann, ben, 'Held place', 120), seen = {}; await ann.enter(room); await until(async () => (await ann.messages()).length > 20, 10_000); await wait(1000)
      for (let n = 0; n < 5; n++) { await ann.page.locator('.timeline').hover(); await ann.page.mouse.wheel(0, -900); await wait(250) }
      const before = await reading(ann); await ann.page.locator('.bubble', { hasText: before.text }).first().click({ button: 'right' }); await ann.page.locator('.menu').getByText('Forward').click(); const window_ = ann.page.getByRole('dialog', { name: /^Forward to/ }); await window_.waitFor()
      ann.engine.line.set('cut'); await wait(1500); await sayMany(ben, room, 'Meanwhile', 160); ann.engine.line.set('good')
      const unread = async () => (await ann.rooms())?.find((one) => one.id === room)?.unread ?? 0
      if (!await until(async () => /^Meanwhile/.test((await ann.rooms())?.find((one) => one.id === room)?.preview?.content.text ?? ''), 45_000)) return { there: null, seen: 'no news' }
      await until(async () => (await unread()) >= 150, 15_000); seen.waiting = await unread()
      await wait(1500); seen.stands = await window_.count(); seen.behind = [await reading(ann), await unread()]; await ann.page.keyboard.press('Escape'); await window_.waitFor({ state: 'detached' })
      const after = await until(async () => { const now = await reading(ann); return now.text === before.text && now }, 12_000); await wait(1500)
      // They come one page after the other, and the number grows with them.
      await until(async () => (await unread()) >= 150, 40_000); Object.assign(seen, { before, after: after || await reading(ann), unread: await unread() })
      return { there: !seen.stands || !after || Math.abs(after.at - before.at) > 60 || seen.unread < 150, seen }
    },
  },
  B589: {
    words: 'Two admins give the role up one right after the other: nobody is left who can change anything in the group',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], `Last one ${Date.now() % 1000}`), seen = {}; for (const one of [ben, cleo]) await ask(ann, 'rooms.set_role', { room, user: one.owner.user, admin: true })
      const admins = async () => ((await ask(cleo, 'rooms.info', { room })).people ?? []).filter((one) => one.admin).length
      if (!await until(async () => (await admins()) === 3, 20_000)) return { there: null, seen: 'not three' }
      await wait(2000); await ask(ann, 'rooms.leave', { room }); await until(async () => (await admins()) === 2, 20_000)
      seen.first = (await ask(ben, 'rooms.set_role', { room, user: ben.owner.user, admin: false })).error ?? true; seen.second = (await ask(cleo, 'rooms.set_role', { room, user: cleo.owner.user, admin: false })).error ?? true; await wait(1500); seen.left = await admins()
      return { there: !seen.left, seen }
    },
  },
  B590: {
    words: 'A call begins to ring on the screen, and the person goes to another app: it rings on there, and nothing says who calls',
    async run({ ann, ben, pair }) {
      const seen = {}; await settings(ann, 'Notifications'); await listens(ann); await ann.home(); await ben.enter(pair)
      try {
        await ben.button('Voice call').click(); if (!await until(async () => (await ann.look()).incoming, 20_000)) return { there: null, seen: 'it doesn’t ring' }
        await wait(500); seen.before = await ann.page.evaluate(() => window.notes.length)
        await ann.page.evaluate(() => { document.hasFocus = () => false; document.dispatchEvent(new Event('visibilitychange')) }); await wait(700)
        seen.notes = await ann.page.evaluate(() => window.notes.map((one) => one.body)); seen.rings = (await ann.look()).incoming
      } finally { await ann.page.evaluate(() => { document.hasFocus = () => true }); await ben.button('Leave the call').click().catch(() => {}); await until(async () => !(await ann.look()).incoming, 10_000) }
      seen.goes = await ann.page.evaluate(() => window.notes.every((one) => one.closed || one.body !== 'Voice call'))
      return { there: seen.before || !seen.rings ? null : !seen.notes.includes('Voice call'), seen }
    },
  },
  B591: {
    words: 'Someone has a message in a chat that couldn’t be sent: what the others write there makes no notification any more',
    async run({ ann, ben, pair }) {
      const seen = {}; await ann.enter(pair); ann.engine.line.set('toolarge')
      await ask(ann, 'timeline.send', { room: pair, text: 'far too long for this server', mentions: [] }); seen.failed = Boolean(await until(async () => (await ann.messages()).at(-1)?.state === 'failed', 20_000)); ann.engine.line.set('good')
      await settings(ann, 'Notifications'); await listens(ann); await ann.home(); await ask(ben, 'timeline.open', { room: pair })
      try {
        await ann.page.evaluate(() => { document.hasFocus = () => false }); await ask(ben, 'timeline.send', { room: pair, text: 'can you hear me', mentions: [] })
        seen.notes = await until(async () => { const all = await ann.page.evaluate(() => window.notes.map((one) => one.body)); return all.length && all }, 12_000); await wait(5500); seen.all = await ann.page.evaluate(() => window.notes.length)
      } finally { await ann.page.evaluate(() => { document.hasFocus = () => true }) }
      const left = (await ask(ann, 'timeline.open', { room: pair })).items?.find((one) => one.state === 'failed'); if (left) await ask(ann, 'timeline.cancel', { room: pair, event: null, transaction: left.transaction })
      return { there: !seen.failed ? null : !seen.notes || seen.all !== 1, seen }
    },
  },
  B592: {
    words: 'A new phone loses the connection, or is closed, while it fetches the keys of the older messages: it never tries again, and they stay closed',
    async run({ ben }, c) {
      const ria = (await c.add('ria', ['phone'])).gadgets[0], seen = { whole: 0 }, { line } = ria.engine, room = await c.together(ben.owner, [ria.owner]); await ria.enter(room)
      await ask(ben, 'timeline.open', { room }); await ask(ben, 'timeline.send', { room, text: 'from before', mentions: [] }); await until(async () => (await ria.messages()).some((one) => one.text === 'from before'), 15_000); await wait(4000)
      const all = (request) => request.method === 'GET' && /\/room_keys\/keys\?/.test(request.url)
      line.late = { path: /\/room_keys\/keys\?/, ms: 40_000 }; line.heard = (request, from) => { if (all(request) && from.statusCode === 200) seen.whole++ }
      try {
        await c.lose(ria); seen.early = seen.whole; await wait(1500); line.late = null; await ria.crash(300); await until(async () => (await ria.look()).heading === 'home', 60_000)
        await until(async () => seen.whole > seen.early, 30_000, 200)
      } finally { line.late = null; line.heard = null }
      await ria.enter(room); seen.opens = Boolean(await until(async () => (await ria.messages()).some((one) => one.text === 'from before'), 15_000))
      return { there: seen.early ? null : !seen.whole, seen }
    },
  },
  B593: {
    words: 'The app is closed after somebody saved their new recovery key, and before “Done”: the key that they have is thrown away, and they must make another one',
    async run(_, c) {
      const ria = (await c.add('ria', ['phone'])).gadgets[0], { page } = ria, seen = {}, old = ria.owner.key, password = ria.owner.password ?? PASSWORD
      await settings(ria, 'Account'); await page.locator('.settings .row:not([role=switch])', { hasText: 'Someone saw my recovery key' }).click(); await page.getByLabel('Your password').fill(password); await ria.button('Get new keys').click()
      const make = ria.button('Create recovery key'), shown = page.getByTestId('recovery-key'); await make.waitFor({ timeout: 40_000 }); await wait(500); await make.click(); await shown.waitFor({ timeout: 40_000 })
      const key = (await shown.locator('span').allTextContents()).join(' '); await wait(1000); await ria.crash(300); await make.waitFor({ timeout: 60_000 })
      const link = page.getByRole('button', { name: 'I already kept the one from before' }); seen.asks = Boolean(await until(() => link.count(), 5000)); if (!seen.asks) { await make.click(); return { there: true, seen } }
      const type = async (words) => { await page.getByLabel('Recovery key').fill(words); await page.getByRole('dialog').getByRole('button', { name: 'Go on' }).click(); await wait(2500) }
      await link.click(); await type(old); seen.wrong = await page.getByRole('dialog').getByText('isn’t the one that the server shows').count(); seen.stays = (await ria.look()).state
      await type(key); seen.goes = Boolean(await until(async () => (await ria.look()).heading === 'home', 20_000)); if (seen.goes) ria.owner.key = key
      return { there: !seen.wrong || seen.stays !== 'needs_recovery' || !seen.goes, seen }
    },
  },
  B594: {
    words: 'Someone changes a message on their computer, and changes it again on their phone: after the next start the phone shows the words from the computer',
    async run({ ben }, c) {
      const { gadgets: [desk, phone] } = await c.add('ria', ['desktop', 'phone']), room = await c.together(ben.owner, [desk.owner]), seen = {}
      await desk.enter(room); await phone.enter(room); await ask(desk, 'timeline.send', { room, text: 'first', mentions: [] })
      const item = async (g) => (await ask(g, 'timeline.open', { room })).items?.find((one) => one.event === event), event = await until(async () => (await desk.messages()).find((one) => one.text === 'first' && one.event)?.event, 10_000)
      const says = (g, words) => until(async () => (await item(g))?.text === words, 15_000); if (!event || !await says(phone, 'first')) return { there: null, seen: 'not there' }
      await ask(phone, 'timeline.send', { room, text: 'something else', mentions: [] }); await wait(1500)
      await ask(desk, 'timeline.edit', { room, event, transaction: null, text: 'second', mentions: [] }); if (!await says(phone, 'second')) return { there: null, seen: 'the first change didn’t come' }
      await wait(1500); await ask(phone, 'timeline.edit', { room, event, transaction: null, text: 'third', mentions: [] }); await says(ben, 'third'); await wait(3000); await phone.crash(500); await phone.enter(room); await says(phone, 'third'); await says(desk, 'third'); await until(async () => (await phone.messages()).find((one) => one.event === event)?.text === 'third', 15_000)
      for (const g of [phone, desk, ben]) seen[g.name] = (await item(g))?.text
      seen.page = (await phone.messages()).find((one) => one.event === event)?.text
      return { there: Object.values(seen).some((text) => text !== 'third'), seen }
    },
  },
  B595: {
    words: 'Someone changes their name, or declines a call: every chat that they haven’t read counts as read on all their devices, and the others see “Read”',
    async run({ ben }, c) {
      const rosa = (await c.add('rosa', ['desktop'])).gadgets[0], seen = {}, room = await c.together(ben.owner, [rosa.owner], `Not read ${Date.now() % 1000}`)
      const mine = async () => (await rosa.rooms())?.find((one) => one.id === room)?.unread, said = async () => (await ask(ben, 'timeline.open', { room })).items?.findLast((one) => one.text === 'for later')
      await rosa.reload(); await until(async () => (await rosa.look()).heading === 'home', 30_000); await ask(ben, 'timeline.open', { room }); await ask(ben, 'timeline.send', { room, text: 'for later', mentions: [] }); if (!await until(async () => (await mine()) === 1, 20_000)) return { there: null, seen: await mine() }
      await wait(1500); await ask(rosa, 'account.set_profile', { name: 'Rosa Klee' }); await wait(5000); seen.named = await mine(); seen.read = (await said())?.read_by
      await ben.enter(room); await ben.button('Voice call').first().click(); if (await until(async () => (await rosa.look()).incoming, 20_000)) { await rosa.button('Decline').click(); await wait(4000); seen.declined = await mine() } else seen.declined = null
      await ben.button('Leave the call').first().click().catch(() => {})
      return { there: seen.declined === null && seen.named === 1 ? null : seen.named !== 1 || seen.declined !== 1 || Boolean(seen.read?.length), seen }
    },
  },
  B596: {
    words: 'A call rings while the app lock is about to go on: the app locks, stops ringing, and nothing is left to answer',
    async run({ ann, cleo }, c) {
      const room = await c.together(cleo.owner, [ann.owner], 'Rings on'), seen = {}; await ann.page.evaluate(() => window.ear.run('app.set_passcode', { passcode: '271828' }))
      const skip = (ms) => ann.page.evaluate((ms) => { const now = Date.now; Date.now = () => now() + ms }, ms), locked = async () => (await ann.look()).heading === 'Locked.'
      await settings(ann, 'App lock'); await ann.page.getByLabel('Lock after').selectOption('1'); await ann.home(); await cleo.enter(room)
      try {
        await cleo.button('Voice call').first().click(); if (!(await until(async () => (await ann.look()).incoming, 20_000))) return { there: null, seen: 'it didn’t ring' }
        for (let n = 0; n < 11; n++) { await skip(7000); await wait(1100) }
        seen.locked = await locked(); seen.rings = (await ann.look()).incoming; await cleo.button('Leave the call').first().click(); seen.after = Boolean(await until(locked, 20_000))
        return { there: seen.locked || !seen.rings || !seen.after, seen }
      } finally {
        if (await locked()) { await ann.page.getByLabel('Passcode').fill('271828'); await ann.button('Unlock').click(); await until(async () => !(await locked()), 20_000) }
        await ann.page.evaluate(() => window.ear.run('app.set_passcode', { passcode: null, current: '271828' })); await ann.reload()
      }
    },
  },
  B597: {
    words: 'The newer of two unread messages is deleted: the notification goes, though the other one still waits to be read',
    async run({ ann, ben }, c) {
      const room = await c.together(ben.owner, [ann.owner], 'Two of them'), seen = {}; await settings(ann, 'Notifications'); await listens(ann); await ann.home(); await ask(ben, 'timeline.open', { room })
      const open = () => ann.page.evaluate(() => window.notes.filter((one) => !one.closed).map((one) => one.body)), say = (text) => ask(ben, 'timeline.send', { room, text, mentions: [] })
      try {
        await ann.page.evaluate(() => { document.hasFocus = () => false }); await say('the first'); if (!await until(async () => (await open()).length, 15_000)) return { there: null, seen: 'no notification' }
        await wait(5000); await say('the second'); await wait(5500); seen.before = await open(); const { event } = (await ask(ben, 'timeline.open', { room })).items.findLast((one) => one.text === 'the second')
        await ask(ben, 'timeline.delete', { room, event }); await wait(5000); seen.after = await open(); seen.unread = (await ann.rooms()).find((one) => one.id === room)?.unread
        return { there: seen.unread !== 1 ? null : !seen.after.length, seen }
      } finally { await ann.page.evaluate(() => { document.hasFocus = () => true }) }
    },
  },
  B598: {
    words: 'After a call in a group that somebody didn’t join, the next ordinary message looks as if it named them, with an @',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Called ${Date.now() % 1000}`), seen = {}, chat = async () => (await ben.rooms())?.find((one) => one.id === room)
      await ben.reload(); await until(async () => (await ben.look()).heading === 'home', 30_000); await ann.enter(room); await ann.button('Voice call').first().click(); if (!await until(async () => (await ben.look()).incoming, 20_000)) return { there: null, seen: 'it didn’t ring' }
      await wait(1500); await ann.button('Leave the call').first().click(); await wait(3000); await ask(ann, 'timeline.send', { room, text: 'hi', mentions: [] }); if (!await until(async () => (await chat())?.unread === 1, 15_000)) return { there: null, seen: await chat() }
      await wait(1500); seen.mentions = (await chat()).mentions; await ask(ann, 'timeline.send', { room, text: 'Ben!', mentions: [ben.owner.user] }); seen.named = Boolean(await until(async () => (await chat())?.mentions === 1, 15_000)); await ben.reload()
      return { there: seen.mentions !== 0 || !seen.named, seen }
    },
  },
  B599: {
    words: 'The open chat is marked as unread, and the settings are opened and closed: the mark is gone',
    async run({ ann, second }) {
      const { page } = ann, marked = async () => (await ask(ann, 'rooms.list')).rooms.find((one) => one.id === second)?.marked_unread, seen = {}
      await ann.enter(second); await wait(1500); await page.locator(`.chat-list [data-room="${second}"]`).click({ button: 'right' }); await page.locator('.menu').getByText('Mark as unread').click()
      if (!await until(marked, 8000)) return { there: null, seen: 'not marked' }
      await page.getByRole('button', { name: 'Settings' }).first().click(); await page.locator('dialog[open]').first().waitFor({ timeout: 8000 }); await wait(800); await page.keyboard.press('Escape'); await wait(3500); seen.stays = await marked()
      await page.locator(`.chat-list [data-room="${second}"]`).click(); seen.goes = Boolean(await until(async () => !(await marked()), 8000))
      return { there: !seen.stays || !seen.goes, seen }
    },
  },
  B600: {
    words: 'A message that hasn’t gone out has another time each time the app starts, so that yesterday’s stands there as written just now',
    async run({ ben, pair: room }) {
      const text = `waits ${Date.now()}`, at = async () => (await ask(ben, 'timeline.open', { room })).items?.findLast((one) => one.text === text)?.at, seen = {}; await ben.enter(room); ben.engine.line.set('cut')
      try {
        await ask(ben, 'timeline.send', { room, text, mentions: [] }); seen.first = await until(at, 8000); if (!seen.first) return { there: null, seen }
        await wait(5000); await ben.crash(500); await until(async () => (await ben.look()).heading === 'home', 30_000); seen.later = (await until(at, 15_000)) - seen.first
        return { there: !(Math.abs(seen.later) < 1500), seen }
      } finally { ben.engine.line.set('good'); await wait(2000) }
    },
  },
  B601: {
    words: 'Messages disappeared while a device was off, and the time for them was switched off after that: there they all stand as “Message deleted”',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Short ${Date.now() % 1000}`), seen = {}, time = async (g) => (await ask(g, 'rooms.info', { room })).disappearing ?? 0
      await ben.enter(room); await ask(ann, 'timeline.open', { room }); await ask(ann, 'rooms.change', { room, disappearing: 20 }); if (!await until(async () => (await time(ben)) === 20, 20_000)) return { there: null, seen: 'no timer' }
      await wait(2500); ben.engine.line.set('cut')
      try {
        for (const n of [1, 2, 3]) await ask(ann, 'timeline.send', { room, text: `gone ${n}`, mentions: [] })
        const left = async () => (await ask(ann, 'timeline.open', { room })).items.filter((one) => /^gone/.test(one.text ?? '')).length; await wait(20_000); if (!await until(async () => !(await left()), 30_000)) return { there: null, seen: 'not gone' }
        await wait(6000); await ask(ann, 'rooms.change', { room, disappearing: 0 }); await ask(ann, 'timeline.send', { room, text: 'after that', mentions: [] })
      } finally { ben.engine.line.set('good') }
      if (!await until(async () => (await texts(ben)).includes('after that'), 40_000)) return { there: null, seen: 'nothing came' }
      await wait(4000); seen.deleted = await ben.page.locator('.conversation, main').first().getByText('Message deleted').count(); seen.time = await time(ben)
      return { there: seen.deleted > 0, seen }
    },
  },
  B602: {
    words: 'Someone changes a message without a connection, and much is written meanwhile: back online the old words stand there again until the change has gone out',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Busy ${Date.now() % 1000}`), seen = { words: [] }, item = async (event) => (await ask(ann, 'timeline.open', { room })).items?.find((one) => one.event === event)
      await ann.enter(room); await ask(ben, 'timeline.open', { room }); await ask(ann, 'timeline.send', { room, text: 'old words', mentions: [] }); const { event } = await until(async () => (await ann.messages()).find((one) => one.text === 'old words' && one.event), 10_000)
      await wait(2000); const { line } = ann.engine; line.set('cut')
      try {
        for (let n = 0; n < 45; n++) await ask(ben, 'timeline.send', { room, text: `meanwhile ${n}`, mentions: [] })
        await ask(ann, 'timeline.edit', { room, event, transaction: null, text: 'new words', mentions: [] }); if (!await until(async () => (await ann.messages()).some((one) => one.text === 'new words'), 8000)) return { there: null, seen: 'the change doesn’t show' }
        await wait(3000); line.late = { path: /\/send\/m\.room\.encrypted/, ms: 15_000 }; line.set('good'); await ann.page.evaluate(() => dispatchEvent(new Event('online')))
        if (!await until(async () => (await texts(ann)).includes('meanwhile 44'), 40_000)) return { there: null, seen: 'nothing came' }
        for (let n = 0; n < 12; n++) { const one = await item(event); if (one) seen.words.push(`${one.text} ${one.state}`); await wait(500) }
      } finally { line.late = null; line.set('good') }
      seen.words = [...new Set(seen.words)]; seen.ben = Boolean(await until(async () => (await ask(ben, 'timeline.open', { room })).items?.find((one) => one.event === event)?.text === 'new words', 40_000))
      return { there: !seen.words.length ? null : seen.words.some((one) => one.startsWith('old')) || !seen.ben, seen }
    },
  },
  B603: {
    words: 'Someone takes a reaction back on a line that hangs, and gives another one: it doesn’t show for half a minute',
    async run({ ann, pair: room }) {
      const text = `liked twice ${Date.now()}`; await ann.enter(room); await post(ann, room, text); const { event } = (await ann.messages()).findLast((one) => one.text === text); await ask(ann, 'timeline.react', { room, event, key: '👍' })
      const row = ann.page.locator('.message', { hasText: text }).last(), all = row.locator('.reactions button'); await all.first().waitFor({ timeout: 15_000 }); await wait(2500); ann.engine.line.set('hang')
      try {
        await all.first().click(); await wait(500); await row.locator('.bubble').click({ button: 'right' }); await ann.page.getByRole('menuitem', { name: 'React with ❤️' }).click()
        const since = Date.now(), shows = await until(async () => (await all.allInnerTexts()).some((one) => one.includes('❤')), 12_000); return { there: !shows, seen: { after: Date.now() - since } }
      } finally { ann.engine.line.set('good') }
    },
  },
  B604: {
    words: 'A message with a slip waits for the connection: it can’t be corrected, only thrown away',
    async run({ ann, ben, pair: room }) {
      const text = `a slpi ${Date.now()}`, seen = {}, { page } = ann; await ann.enter(room); await ask(ben, 'timeline.open', { room }); await wait(1000); ann.engine.line.set('cut')
      try {
        await type(ann, text); await page.keyboard.press('Enter'); const row = page.locator('.message', { hasText: text }).last(); await row.waitFor({ timeout: 8000 }); await wait(500)
        await row.locator('.bubble').click({ button: 'right' }); const edit = page.locator('.menu').getByText('Edit', { exact: true }); seen.offers = await edit.count(); if (!seen.offers) { await page.keyboard.press('Escape'); return { there: true, seen } }
        await edit.click(); await wait(400); await page.keyboard.press('Control+a'); await page.keyboard.type(text.replace('slpi', 'slip')); await page.keyboard.press('Enter'); await wait(1500); seen.here = (await texts(ann)).filter((one) => one.startsWith('a sl')).slice(-1)
      } finally { ann.engine.line.set('good') }
      seen.ben = Boolean(await until(async () => (await ask(ben, 'timeline.open', { room })).items?.some((one) => one.text === text.replace('slpi', 'slip')), 30_000))
      if (!seen.ben) seen.has = (await ask(ben, 'timeline.open', { room })).items?.slice(-2).map((one) => [one.text, one.edited, one.state]); seen.own = (await ann.messages()).slice(-2).map((one) => [one.text, one.edited, one.state])
      return { there: !seen.ben, seen }
    },
  },
  B605: {
    words: 'A missed call isn’t in the number beside the app’s name; and read without a connection, it still counts as missed',
    async run(_, c) {
      const lena = (await c.add('lena', ['desktop'])).gadgets[0], hal = (await c.add('hal', ['desktop'])).gadgets[0], room = await c.together(hal.owner, [lena.owner]), seen = {}
      const row = lena.page.locator(`[data-room="${room}"]`).first(), missed = async () => /Missed voice call/.test(await row.innerText()); await lena.reload(); await until(async () => (await lena.look()).heading === 'home', 20_000)
      for (const muted of [false, true]) {
        if (muted) { await lena.reload(); await until(async () => (await lena.look()).heading === 'home', 30_000); await ask(lena, 'rooms.mute', { room, on: true }); await wait(2500) }
        await hal.enter(room); await hal.button('Voice call').first().click(); await lena.page.getByTestId('incoming').waitFor({ timeout: 30_000 }).catch(() => {}); await wait(2000); await hal.button('Leave the call').first().click()
        if (!await until(missed, 20_000)) return { there: null, seen: { ...seen, muted, row: await row.innerText() } }
        await wait(1000); const name = muted ? 'muted' : 'loud'; seen[name] = { title: await lena.page.title() }; lena.engine.line.set('cut'); await wait(1500)
        try { await lena.enter(room); await wait(1500); await lena.home(); seen[name].read = Boolean(await until(async () => (await row.getAttribute('data-unread') ?? await row.locator('[data-unread]').first().getAttribute('data-unread')) !== 'true', 6000)) } finally { lena.engine.line.set('good') }
        await wait(3000); seen[name].stays = !(await missed())
      }
      return { there: !/\(1\)/.test(seen.loud.title) || /\(1\)/.test(seen.muted.title) || !seen.loud.read || !seen.muted.read, seen }
    },
  },
  B606: {
    words: 'The line hangs while messages with a time end: what somebody else wrote in another chat stays in the list for minutes after its end',
    async run({ ann, ben, cleo }, c) {
      const mine = await c.together(ann.owner, [ben.owner], `Mine ${Date.now() % 1000}`), theirs = await c.together(ben.owner, [ann.owner], `Theirs ${Date.now() % 1000}`), seen = {}, last = async () => (await ann.rooms()).find((one) => one.id === theirs)?.preview?.content
      await ann.home(); await ask(ann, 'rooms.change', { room: mine, disappearing: 25 }); await ask(ben, 'rooms.change', { room: theirs, disappearing: 25 }); if (!await until(async () => (await ask(ann, 'rooms.info', { room: theirs })).disappearing === 25, 20_000)) return { there: null, seen: 'no timer' }
      await ask(ann, 'timeline.open', { room: mine }); await ask(ben, 'timeline.open', { room: theirs }); for (const n of [1, 2, 3, 4]) await ask(ann, 'timeline.send', { room: mine, text: `mine ${n}`, mentions: [] })
      await ask(ben, 'timeline.send', { room: theirs, text: 'only for you', mentions: [] }); const sent = Date.now(); if (!await until(async () => (await last())?.text === 'only for you', 15_000)) return { there: null, seen: await last() }
      await wait(3000); ann.engine.line.set('hang')
      try { await wait(Math.max(0, sent + 25_000 - Date.now())); const gone = await until(async () => (await last())?.text !== 'only for you', 40_000, 300); seen.after = gone ? Math.round((Date.now() - sent - 25_000) / 100) / 10 : null } finally { ann.engine.line.set('good') }
      return { there: seen.after === null || seen.after > 8, seen }
    },
  },
  B607: {
    words: '“Get new keys” with a wrong password on a slow line, and the window is closed meanwhile: nobody says that the keys are still the old ones',
    async run(_, c) {
      const mona = (await c.add('mona', ['desktop'])).gadgets[0], { page } = mona, seen = {}; await settings(mona, 'Account'); await page.locator('.settings .row:not([role=switch])', { hasText: 'Someone saw my recovery key' }).click()
      await page.getByLabel('Your password').fill('not the right one'); mona.engine.line.late = { path: /_matrix/, ms: 12_000 }
      try { await mona.button('Get new keys').click(); const close = page.getByRole('button', { name: 'Close, it goes on' }); await close.waitFor({ timeout: 20_000 }); await close.click(); seen.said = await until(async () => (await mona.look()).toasts.map((one) => one.text).find((text) => /new keys/.test(text)), 40_000, 200) } finally { mona.engine.line.late = null }
      return { there: !seen.said, seen }
    },
  },
  B608: {
    words: 'Someone wants to compare pictures, and nobody is there who could answer: the window waits for ten minutes',
    async run(_, c) {
      const mona = (await c.add('alone608', ['desktop'])).gadgets[0], seen = {}; const began = Date.now(), said = await ask(mona, 'trust.verify', {}); seen.said = said.error ?? 'waits'; seen.after = Date.now() - began
      if (!said.error) await ask(mona, 'trust.verify_cancel', { flow: said.flow })
      return { there: !/approved device of yours\. Use your recovery key/.test(seen.said), seen }
    },
  },
  B609: {
    words: 'A new password that the server doesn’t take, with “Sign out my other devices”: the others are signed out and clear themselves, and the old password still counts',
    async run(_, c) {
      const { gadgets: [desk, phone], ...owner } = await c.add('nora609', ['desktop', 'phone']), seen = {}; await wait(1500); desk.engine.line.set('weak')
      seen.said = (await ask(desk, 'account.change_password', { old: owner.password ?? PASSWORD, new: 'short one', sign_out_others: true })).error ?? 'done'; desk.engine.line.set('good'); await wait(6000); seen.phone = (await phone.look()).state
      return { there: seen.said === 'done' ? null : seen.phone !== 'ready', seen }
    },
  },
  B610: {
    words: '“New group” is pressed with the keyboard: what somebody types next goes nowhere. The same after a row in the settings',
    async run({ ann }) {
      const { page } = ann, seen = {}, at = () => page.evaluate(() => document.activeElement?.tagName + ' ' + (document.activeElement?.className ?? '')); await ann.tidy(); await page.getByRole('button', { name: 'New chat' }).first().click()
      const row = page.getByRole('dialog').getByText('New group'); await row.waitFor({ timeout: 8000 }); await page.getByRole('dialog').locator('button.row', { hasText: 'New group' }).focus(); await page.keyboard.press('Enter'); await wait(400); await page.keyboard.type('cleo'); await wait(300)
      seen.typed = await page.getByLabel('Find people').inputValue(); await page.keyboard.press('Escape'); await ann.tidy(); await settings(ann); await page.locator('.settings button.row').first().focus(); await page.keyboard.press('Enter'); await wait(500); seen.settings = await at(); await ann.tidy()
      return { there: seen.typed !== 'cleo' || /^BODY/.test(seen.settings), seen }
    },
  },
  B611: {
    words: 'Someone closes the window that waits for the other one to compare pictures: a second one opens and says that the check was stopped',
    async run({ ann, ben }) {
      const seen = {}, dialogs = (g) => g.page.getByRole('dialog').allInnerTexts().then((all) => all.map((one) => one.replace(/\s+/g, ' ').slice(0, 200))), said = await ask(ann, 'trust.verify', { user: ben.owner.user }); if (!said.flow) return { there: null, seen: said }
      if (!await until(async () => (await dialogs(ann)).some((one) => /Accept the request/.test(one)), 10_000)) return { there: null, seen: await dialogs(ann) }
      await wait(1500); await ann.page.keyboard.press('Escape'); await wait(3500); seen.after = await dialogs(ann); await ann.tidy(); await ben.tidy()
      return { there: seen.after.length > 0, seen }
    },
  },
  B612: {
    words: 'Someone picks their own address for a new group, and gets a group with nobody else in it',
    async run({ ann }) {
      const { page } = ann, seen = {}; await ann.tidy(); await page.getByRole('button', { name: 'New chat' }).first().click(); await page.getByRole('dialog').getByText('New group').click(); await page.getByLabel('Find people').fill(ann.owner.user)
      const row = page.locator('.dialog .person', { hasText: ann.owner.user }).first(); await row.waitFor({ timeout: 15_000 }); await row.click(); await wait(500); seen.picked = await page.locator('.picked button').count(); seen.said = await page.locator('.dialog [role=alert]').allInnerTexts(); await ann.tidy()
      return { there: seen.picked > 0 || !seen.said.length, seen }
    },
  },
  B613: {
    words: 'A message isn’t taken after its writer has gone to another chat and come back: its words are nowhere',
    async run({ ann, ben, cleo, pair, second }, c) {
      const other = second, room = pair, seen = {}; await ann.enter(room)
      const page = await tamper(ann, { 'timeline.send': { hold: true, error: { code: 'no_keys', message: 'There is no key for them.' } } }), words = `come back to me ${Date.now()}`
      try { await ann.field.fill(words); await ann.button('Send').click(); await until(() => page.held(), 4000); await ann.enter(other); await ann.enter(room); await wait(500) } finally { await page.honest() }
      seen.box = await until(async () => (await ann.field.inputValue()).includes(words), 4000); await ann.field.press('End'); await ann.page.keyboard.type(' now'); await ann.enter(other); await ann.enter(room); seen.later = await ann.field.inputValue(); await ann.field.fill('')
      return { there: !seen.box || !seen.later.includes(words), seen }
    },
  },
  B614: {
    words: 'A voice message isn’t taken after its speaker has gone to another chat and come back: nothing there says that it still waits',
    async run({ ann, ben, cleo, pair, second }, c) {
      const other = second, room = pair, seen = {}; await ann.enter(room)
      const page = await tamper(ann, { 'timeline.send_file': { hold: true, error: { code: 'no_keys', message: 'There is no key for them.' } } }), waits = ann.page.getByRole('button', { name: 'Send voice message' })
      try { await ann.button('Record a voice message').click(); await wait(1500); await waits.click(); if (!await until(() => page.held(), 8000)) return { there: null, seen: 'nothing sent' }; await ann.enter(other); await ann.enter(room); await wait(500) } finally { await page.honest() }
      seen.waits = Boolean(await until(() => waits.count(), 4000)); if (seen.waits) await waits.click()
      return { there: !seen.waits, seen }
    },
  },
  B615: {
    words: 'Somebody joined since the message that is being changed, and its writer leaves the chat before they’re asked: the new words are gone',
    async run({ ann, ben, cleo, pair, second }, c) {
      const other = pair, room = await c.together(ann.owner, [ben.owner, cleo.owner], 'Changed late'), seen = {}, words = `the better words ${Date.now()}`; await ann.enter(room); await ask(ann, 'timeline.send', { room, text: 'the first words', mentions: [] })
      const event = await until(async () => (await ann.messages()).find((one) => one.text === 'the first words')?.event, 10_000)
      const edit = async () => { await ann.menu(event, 'Edit'); await wait(300) }
      const page = await tamper(ann, { 'timeline.edit': { hold: true, ok: { newcomers: [ben.owner.user] } } })
      try { await edit(); await ann.field.fill(words); await ann.field.press('Enter'); await until(() => page.held(), 4000); await ann.enter(other) } finally { await page.honest() }
      await wait(500); seen.said = (await ann.look()).toasts.map((one) => one.text); await ann.enter(room); await edit(); seen.box = await ann.field.inputValue(); await ann.page.keyboard.press('Escape')
      return { there: seen.box !== words, seen }
    },
  },
  B616: {
    words: 'A chat with the wrong person is still being made, and the group that was begun meanwhile is thrown away when it’s there',
    async run({ ann, ben }) {
      const seen = {}, { page } = ann; await ann.home(); const engine = await tamper(ann, { 'rooms.start_chat': { hold: true } })
      try {
        await ann.button('New chat').click(); await page.getByLabel('Find people').fill(ben.owner.user); await page.locator('.dialog .person').first().click(); await until(() => engine.held(), 4000)
        await page.locator('.dialog').getByText('New group', { exact: true }).click({ timeout: 1500 }).catch(() => {}); await wait(300); seen.group = await page.getByRole('dialog', { name: 'New group' }).count()
      } finally { await engine.honest() }
      await wait(1500); await page.keyboard.press('Escape')
      return { there: seen.group > 0, seen }
    },
  },
  B617: {
    words: 'Somebody answers at the moment the caller gives up, and calls them back without wanting to',
    async run({ ann, ben, pair }) {
      const room = pair, seen = {}; await ann.home(); await ben.home()
      // What the engine says of a ring that was taken back a moment ago.
      const page = await tamper(ben, {}); await page.say('calls.ringing', { room, room_name: 'Ann', from: ann.owner.user, me: ben.owner.user, video: false, event: '$over:pqc.localhost', call: 'over', began: Date.now(), until: Date.now() + 30_000 }); await page.honest()
      await ben.page.getByTestId('incoming').getByRole('button', { name: 'Answer' }).click({ timeout: 8000 })
      seen.rings = Boolean(await until(() => ann.page.getByTestId('incoming').count(), 10_000)); seen.said = (await ben.look()).toasts.map((one) => one.text)
      if (seen.rings) { await ben.button('Leave the call').click({ timeout: 3000 }).catch(() => {}); await ask(ben, 'calls.leave') }
      return { there: seen.rings, seen }
    },
  },
  B618: {
    words: 'Somebody signs in where another person had switched the read receipts off, and theirs are off as well',
    async run(_, c) {
      const one = (await c.add('quietone', ['desktop'])).gadgets[0], two = await c.add('openone', ['phone']), seen = {}
      const set = (g) => g.page.evaluate(() => window.ear.run('account.receipts')), shown = async (g) => { await settings(g, 'Notifications'); const on = await g.page.getByRole('switch', { name: /read/i }).first().getAttribute('aria-checked').catch(() => null); await g.page.keyboard.press('Escape'); return on }
      await settings(one, 'Notifications'); const toggle = one.page.getByRole('switch', { name: /read/i }).first(); if (await toggle.getAttribute('aria-checked') !== 'true') return { there: null, seen: 'not on' }
      await toggle.click(); await wait(1500); await one.page.keyboard.press('Escape'); seen.first = await set(one)
      await one.page.evaluate(() => window.ear.run('account.logout')); const other = Object.create(one); other.owner = two; await c.signIn(other)
      await wait(2500); seen.second = await shown(one)
      return { there: seen.second !== 'true', seen }
    },
  },
  B619: {
    words: 'Two devices ask to compare pictures at once: when the first is done, nothing says that the second still waits',
    async run({ ann, ben, cleo }) {
      const seen = {}, page = await tamper(ann, {}), dialog = ann.page.locator('dialog[open] .verify'), of = (flow, user, step, more = {}) => ({ flow, user, step, own_device: false, incoming: true, ...more }); await ann.home()
      try {
        await page.say('trust.verification', of('one', ben.owner.user, 'asked')); await page.say('trust.verification', of('one', ben.owner.user, 'compare', { emoji: [['🐶', 'Dog']] })); await page.say('trust.verification', of('two', cleo.owner.user, 'asked')); await wait(200)
        await page.say('trust.verification', of('one', ben.owner.user, 'done')); await wait(300); seen.done = await dialog.innerText(); await ann.page.locator('dialog[open]').getByRole('button', { name: /^(Done|Close)$/ }).first().click(); seen.second = await until(async () => (await dialog.count()) && dialog.innerText({ timeout: 500 }).catch(() => ''), 4000)
        await page.say('trust.verification', of('two', cleo.owner.user, 'cancelled')); await wait(300); await ann.page.keyboard.press('Escape')
      } finally { await page.honest() }
      return { there: !(seen.second || '').includes(cleo.owner.user), seen }
    },
  },
  B620: {
    words: 'With the app lock on, damaged files look like a problem with the passcode, and “I forgot the passcode” is the only way on',
    async run(_, c) {
      const g = (await c.add('broken', ['desktop'])).gadgets[0], seen = {}; await ask(g, 'app.set_passcode', { passcode: '271828' }); await ask(g, 'app.lock'); await g.page.getByLabel('Passcode').waitFor({ timeout: 10_000 })
      const page = await tamper(g, { 'app.unlock': { error: { code: 'damaged', message: 'What Nacre keeps on this device can’t be opened.' } } })
      try { await g.page.getByLabel('Passcode').fill('271828'); await g.button('Unlock').click(); await wait(800); seen.shows = await g.page.locator('h1').first().innerText(); seen.copy = /copy of the app’s folder/.test(await g.page.locator('body').innerText()) } finally { await page.honest() }
      await g.button('Try again').click({ timeout: 2000 }).catch(() => {}); seen.again = Boolean(await until(() => g.page.getByLabel('Passcode').count(), 5000)); await unlock(g).catch(() => {})
      return { there: !seen.copy || !seen.again, seen }
    },
  },
  B621: {
    words: 'A change couldn’t be sent, and nothing says in which chat',
    async run({ ann, ben, cleo, pair, second }, c) {
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], 'Where it was'), seen = {}, page = await tamper(ann, {}); await ann.home(); await page.say('timeline.not_changed', { room, why: 'refused' }); await page.honest(); await wait(300)
      seen.said = (await ann.look()).toasts.map((one) => one.text); return { there: !seen.said.some((text) => text.includes('Where it was')), seen }
    },
  },
  B622: {
    words: 'A voice message that isn’t on the device yet: “Play” shows nothing while it comes',
    async run({ ann, ben, pair }) {
      const room = pair, seen = {}, all = ben.page.getByRole('button', { name: 'Play voice message' }); await ben.enter(room); await wait(500); const before = await all.count(); await ann.enter(room); await ann.button('Record a voice message').click(); await wait(1500); await ann.page.getByRole('button', { name: 'Send voice message' }).click()
      const play = all.last(); if (!await until(async () => await all.count() > before, 20_000)) return { there: null, seen: 'no voice message' }; await wait(500); const real = await tamper(ben, { 'media.get': { hold: true }, 'media.open': { hold: true }, 'media.fetch': { hold: true } })
      try { await play.click(); await wait(400); seen.held = await real.held(); seen.busy = await play.getAttribute('aria-busy') } finally { await real.honest() }
      return { there: seen.held ? seen.busy !== 'true' : null, seen }
    },
  },
  B623: {
    words: 'Somebody hangs up on a slow line and calls again at once: for seconds nothing shows, and it can’t be stopped',
    async run({ ann, ben, pair }) {
      const room = pair, seen = {}; await ann.enter(room); const page = await tamper(ann, { 'calls.leave': { hold: true } }), leave = ann.page.getByRole('button', { name: 'Leave the call' })
      try {
        await ann.button('Voice call').click(); await leave.waitFor({ timeout: 20_000 }); await wait(1000); await leave.click(); await leave.waitFor({ state: 'detached', timeout: 5000 }); await ann.button('Voice call').click()
        seen.shows = Boolean(await until(() => leave.count(), 8000)); if (seen.shows) { await leave.click(); seen.stopped = Boolean(await until(async () => !await leave.count(), 8000)) }
      } finally { await page.honest() }
      await wait(1500); seen.still = await leave.count(); if (seen.still) await leave.click().catch(() => {})
      return { there: !seen.shows || !seen.stopped || seen.still > 0, seen }
    },
  },
  B624: {
    words: 'A chat doesn’t open once, because the disk is full: what was half written there is gone afterwards',
    async run({ ann, ben, cleo, pair, second }, c) {
      const other = second, room = pair, seen = {}; await ann.enter(room); await ann.field.fill('half a thought 624'); await wait(900); await ann.enter(other); await ann.reload(); await until(async () => (await ann.look()).heading === 'home', 20_000); await ann.home()
      const page = await tamper(ann, { 'timeline.open': { error: { code: 'unknown', message: 'The disk is full.' } } }), row = () => ann.page.locator(`.chat-row[data-room="${room}"]`)
      try { await row().click(); await wait(800); seen.problem = (await ann.look()).problems; seen.empty = await ann.field.count() } finally { await page.honest() }
      await ann.enter(other); await ann.enter(room); await wait(800); seen.box = await ann.field.inputValue(); await ann.field.fill('')
      return { there: seen.box !== 'half a thought 624', seen }
    },
  },
  B625: {
    words: 'Someone’s line breaks in a call, the other one calls once more meanwhile: nothing rings and nobody comes together',
    async run({ ann, ben, pair }) {
      const media = await lines(ann), seen = {}, leave = async (g) => { if ((await g.look()).call) await g.button('Leave the call').first().click().catch(() => {}) }
      try {
        await ann.enter(pair); await ben.enter(pair); await ann.button('Voice call').first().click(); await ben.button('Answer').first().click({ timeout: 30_000 }); await ann.page.locator('section.call[data-status=on]').waitFor({ timeout: 40_000 }); await wait(1500)
        ann.engine.line.set('hang'); await media.fail(99); await ann.page.evaluate(() => window.media.forEach((one) => one.close())); if (!await until(async () => (await ann.look()).call === 'reconnecting', 20_000)) return { there: null, seen: { ...seen, call: (await ann.look()).call } }
        // The server takes her out after half a minute.
        await until(async () => ((await ask(ben, 'calls.members', { room: pair })).members ?? []).every((one) => one.user !== ann.owner.user), 60_000, 1000); await leave(ben); await wait(700)
        await ben.button('Voice call').first().click(); await wait(1500); seen.first = (await ann.look()).call; if (seen.first !== 'reconnecting') return { there: null, seen }
        ann.engine.line.set('good'); await media.fail(0); seen.on = Boolean(await until(async () => (await ben.look()).call === 'on', 50_000)); seen.ann = (await ann.look()).call
        return { there: !seen.on, seen }
      } finally { ann.engine.line.set('good'); await media.fail(0); await media.back(); await leave(ann); await leave(ben) }
    },
  },
  B626: {
    words: 'A laptop sleeps through the end of a group’s call, and goes back into it: alone, with the microphone on',
    async run({ ann, ben, group }) {
      const media = await lines(ann), seen = {}, leave = async (g) => { if ((await g.look()).call) await g.button('Leave the call').first().click().catch(() => {}) }
      try {
        await ann.enter(group); await ben.enter(group); await ann.button('Voice call').first().click(); await ben.button('Answer').first().click({ timeout: 30_000 }); await ann.page.locator('section.call[data-status=on]').waitFor({ timeout: 40_000 }); await wait(1500)
        await media.fail(99); await ann.page.evaluate(() => window.media.forEach((one) => one.close())); if (!await until(async () => (await ann.look()).call === 'reconnecting', 20_000)) return { there: null, seen: { ...seen, call: (await ann.look()).call } }
        await leave(ben); await wait(2000); await media.fail(0); seen.over = Boolean(await until(async () => !(await ann.look()).call, 45_000)); seen.call = (await ann.look()).call; return { there: !seen.over, seen }
      } finally { await media.fail(0); await media.back(); await leave(ann); await leave(ben) }
    },
  },
  B627: {
    words: 'Somebody else calls during a call and gives up just when “Answer” is pressed: both calls are gone',
    async run({ ann, ben, cleo, pair, second }) {
      const seen = {}, leave = async (g) => { if ((await g.look()).call) await g.button('Leave the call').first().click().catch(() => {}) }
      try {
        await ann.enter(pair); await ann.button('Voice call').first().click(); await ben.button('Answer').first().click({ timeout: 30_000 }); await ann.page.locator('section.call[data-status=on]').waitFor({ timeout: 40_000 }); await wait(1000)
        const page = await tamper(ann, {}); await page.say('calls.ringing', { room: second, room_name: 'Cleo', from: cleo.owner.user, me: ann.owner.user, video: false, event: '$late:pqc.localhost', call: 'late', began: Date.now(), until: Date.now() + 30_000 }); await page.honest()
        await ann.page.getByTestId('incoming').getByRole('button', { name: 'Answer' }).click({ timeout: 8000 }); await wait(6000); seen.ann = (await ann.look()).call; seen.ben = (await ben.look()).call; return { there: seen.ann !== 'on' || seen.ben !== 'on', seen }
      } finally { await leave(ann); await leave(ben); await leave(cleo) }
    },
  },
  B628: {
    words: 'Somebody is named by a change to a message that they have read: nothing tells them',
    async run({ ann, ben, group, pair }) {
      const seen = {}, row = () => ben.page.locator(`.chat-row[data-room="${group}"] .badge`), text = `who can come ${Date.now()}`; await ben.enter(group); await ask(ann, 'timeline.open', { room: group }); await ask(ann, 'timeline.send', { room: group, text, mentions: [] })
      const event = await until(async () => (await ben.messages()).find((one) => one.text === text)?.event, 15_000); await wait(1500); await ben.home(); await wait(500); seen.before = await row().count()
      await ask(ann, 'timeline.edit', { room: group, event, text: `@${ben.owner.name} can you come`, mentions: [ben.owner.user] }); seen.badge = await until(async () => (await row().count()) && row().first().innerText(), 10_000)
      await ben.enter(group); await wait(1500); await ben.home(); seen.after = await until(async () => !(await row().count()), 5000); return { there: !/@/.test(seen.badge || '') || !seen.after, seen }
    },
  },
  B629: {
    words: 'The search is given one letter, looks nowhere, and says “Nothing found”',
    async run({ ann }) {
      await ann.home(); const field = ann.page.getByLabel('Search chats and messages'); await field.fill('7'); await wait(700); const said = await ann.page.locator('.chat-list').innerText(); await field.fill(''); return { there: /Nothing found/.test(said), seen: said.slice(-160) }
    },
  },
  B630: {
    words: 'A search for a Hindi word finds messages that only have the end of it, and one for “⏰” finds nothing',
    async run({ ann, ben, pair }) {
      const seen = {}, stamp = Date.now(); await ask(ann, 'timeline.open', { room: pair }); for (const text of [`यार, पानी लाओ ${stamp}`, `बहुत प्यार ${stamp}`, `wake up at ⏰ ${stamp}`]) await ask(ann, 'timeline.send', { room: pair, text, mentions: [] })
      const found = async (query) => ((await ask(ann, 'timeline.search', { query: `${query} ${stamp}` })).results ?? []).map((one) => one.content.text); await until(async () => (await found('यार')).length, 15_000); await wait(1000)
      seen.love = await found('प्यार'); seen.clock = await found('⏰'); return { there: seen.love.length !== 1 || seen.clock.length !== 1, seen }
    },
  },
  B631: {
    words: 'A large file goes out on a slow line, and for minutes nothing says how far it is',
    async run({ ann, pair }) {
      const seen = {}, large = join(mkdtempSync(join(tmpdir(), 'large-')), 'large.bin'); writeFileSync(large, Buffer.alloc(40_000_000, 7)); await ann.enter(pair); ann.engine.line.uploads = 3_000_000
      try {
        await ann.page.getByTestId('files').setInputFiles(large)
        await ann.page.locator('.dialog').getByRole('button', { name: /^Send/ }).last().click(); const last = ann.page.locator('.message', { hasText: 'large.bin' }).last()
        seen.says = await until(async () => /\d+%/.exec(await last.locator('.meta').innerText({ timeout: 500 }).catch(() => ''))?.[0], 25_000)
      } finally { ann.engine.line.uploads = 0; rmSync(dirname(large), { recursive: true }) }
      seen.sent = Boolean(await until(async () => (await ann.messages()).findLast((one) => one.file)?.state === 'sent', 40_000)); seen.after = await ann.page.locator('.message', { hasText: 'large.bin' }).last().locator('.meta').innerText()
      return { there: !seen.says || /%/.test(seen.after), seen }
    },
  },
  B632: {
    words: 'A chat is opened while the new messages are still coming: it stands at the end, and the first new ones count as read without a word',
    async run({ ann, ben, pair }, c) {
      const room = await longChat(c, ann, ben, 'Coming in', 20), seen = {}; await ann.enter(pair); await ask(ben, 'timeline.open', { room }); await wait(500); ann.engine.line.set('cut')
      try {
        await ask(ben, 'timeline.send', { room, text: 'the first new one', mentions: [] }); await sayMany(ben, room, 'New here', 34); ann.engine.line.late = { path: /\/messages/, ms: 3000 }; ann.engine.line.set('good')
        seen.counted = Boolean(await until(async () => ((await ann.rooms())?.find((one) => one.id === room)?.unread ?? 0) >= 35, 45_000)); if (!seen.counted) return { there: null, seen: { unread: (await ann.rooms())?.find((one) => one.id === room)?.unread } }
        await ann.enter(room); seen.had = (await ann.messages()).filter((one) => /^New here|first new/.test(one.text ?? '')).length; await wait(7000)
        seen.after = await ann.page.evaluate(() => { const line = document.querySelector('.new-line'), view = document.querySelector('.timeline').getBoundingClientRect(); let next = line; while (next && !next.matches?.('.message')) next = next.nextElementSibling ?? next.parentElement; return { line: line && Math.round(line.getBoundingClientRect().top - view.top), next: next?.innerText.slice(0, 40), arrow: document.querySelectorAll('.to-end').length } })
      } finally { ann.engine.line.late = null; ann.engine.line.set('good') }
      return { there: !(seen.after.line >= 0 && seen.after.line < 700 && seen.after.arrow), seen }
    },
  },
  B633: {
    words: 'On a slow device the list of chats says 12 new messages, and 13 are there: the line stands below the first one, and that one counts as read',
    async run({ ann, ben, pair }, c) {
      const room = await longChat(c, ann, ben, 'Behind', 20), seen = {}; await ann.enter(room); await wait(1500)
      await until(async () => { await ann.page.locator('.to-end').click({ timeout: 300 }).catch(() => {}); return (await ann.rooms())?.find((one) => one.id === room)?.unread === 0 }, 15_000, 300); seen.rest = [(await ann.rooms())?.find((one) => one.id === room)?.unread, (await ask(ann, 'rooms.list')).rooms.find((one) => one.id === room)?.unread, (await reading(ann))]; await ann.enter(pair); const page = await tamper(ann, {}); await ask(ben, 'timeline.open', { room })
      await ask(ben, 'timeline.send', { room, text: `The first new one\n${'and on it goes\n'.repeat(90)}`, mentions: [] }); await sayMany(ben, room, 'After it', 12)
      seen.counted = Boolean(await until(async () => ((await ann.rooms())?.find((one) => one.id === room)?.unread ?? 0) >= 13, 45_000)); await wait(1500)
      const list = await ask(ann, 'rooms.list'); seen.said = list.rooms.find((one) => one.id === room).unread; await page.say('rooms.list', { ...list, order: undefined, rooms: list.rooms.map((one) => (one.id === room ? { ...one, unread: 12 } : one)) }); await wait(300)
      await ann.enter(room); await wait(1200); seen.unread = (await ann.rooms())?.find((one) => one.id === room)?.unread; seen.drawn = (await ann.messages()).length
      seen.next = await ann.page.evaluate(() => { let next = document.querySelector('.new-line'); while (next && !next.querySelector?.('.text') && !next.matches?.('.message')) next = next.nextElementSibling ?? next.parentElement; return next?.innerText.slice(0, 40) })
      if (!seen.counted) return { there: null, seen }
      return { there: !/first new one/.test(seen.next ?? '') || !seen.unread, seen }
    },
  },
  B634: {
    words: 'Whoever gets new keys while a call goes on in the small window can’t press “Create recovery key”: the window lies over it',
    async run({ ann, ben }, c) {
      const g = (await c.add(`kim${Date.now() % 10000}`, ['desktop'])).gadgets[0], seen = {}
      const room = await c.together(g.owner, [ben.owner], `Kim ${Date.now() % 1000}`); await g.enter(room); await g.button('Voice call').first().click(); await until(async () => (await g.look()).call === 'waiting', 15_000); await g.button('Make the call small').click()
      await settings(g, 'Account'); await g.page.locator('.settings .row:not([role=switch])', { hasText: 'Someone saw my recovery key' }).click(); await g.page.getByLabel('Your password').fill(PASSWORD); await g.button('Get new keys').click()
      const create = g.button('Create recovery key'); if (!await create.waitFor({ timeout: 30_000 }).then(() => true, () => false)) return { there: null, seen: { heading: (await g.look()).heading } }
      await wait(1500); seen.over = await create.evaluate((button) => { const { x, y, width, height } = button.getBoundingClientRect(); return [0.05, 0.5, 0.95].map((part) => document.elementFromPoint(x + width * part, y + height / 2)?.closest('.small-call, button')?.className) })
      seen.call = (await g.look()).call; await g.shot(join(out, 'shots', 'B634-now.png')); seen.made = await create.click({ timeout: 4000 }).then(() => true, () => false) && await g.page.getByTestId('recovery-key').waitFor({ timeout: 30_000 }).then(() => true, () => false)
      return { there: !seen.made, seen }
    },
  },
  B635: {
    words: 'A message is deleted by hand, and a timer was set in the chat after it was written: it vanishes without “Message deleted”',
    async run({ ann, ben }, c) {
      const room = await c.together(ben.owner, [ann.owner], `Taken back ${Date.now() % 1000}`), seen = {}; await ann.enter(room); await ask(ben, 'timeline.open', { room })
      await ask(ben, 'timeline.send', { room, text: 'written before the timer', mentions: [] }); let event; if (!await until(async () => (event = (await ann.messages()).find((one) => one.text === 'written before the timer')?.event), 20_000)) return { there: null, seen }
      await wait(6000); seen.set = await ask(ben, 'rooms.change', { room, disappearing: 5 }); await wait(2500); seen.gone = await ask(ben, 'timeline.delete', { room, event })
      seen.says = Boolean(await until(() => ann.page.evaluate((event) => /Message deleted/.test(document.querySelector(`[data-event="${event}"]`)?.innerText ?? ''), event), 15_000)); await wait(1500)
      seen.stays = await ann.page.evaluate((event) => document.querySelector(`[data-event="${event}"]`)?.innerText ?? null, event); return { there: !/Message deleted/.test(seen.stays ?? ''), seen }
    },
  },
  B636: {
    words: 'A double click on a quoted message begins an answer to the one that quotes it',
    async run({ ann, ben, pair }) {
      const word = `quoted ${Date.now() % 10000}`; await ann.enter(pair); await ask(ben, 'timeline.open', { room: pair }); await ask(ben, 'timeline.send', { room: pair, text: word, mentions: [] })
      let event; if (!await until(async () => (event = (await ann.messages()).find((one) => one.text === word)?.event), 20_000)) return { there: null, seen: {} }
      await ask(ben, 'timeline.send', { room: pair, text: `about ${word}`, mentions: [], reply_to: event }); const quote = ann.page.locator('.message', { hasText: `about ${word}` }).locator('.quoted'); await quote.waitFor({ timeout: 20_000 })
      await quote.dblclick(); await wait(500); const answers = await ann.page.locator('.editing').count(); if (answers) await ann.field.press('Escape'); return { there: Boolean(answers), seen: { answers } }
    },
  },
  B637: {
    words: '“Forward” is open while the message is deleted: the window stays, and a press on a chat shows “missing field `text`”',
    async run({ ann, ben, pair }) {
      const word = `to forward ${Date.now() % 10000}`; await ann.enter(pair); await ask(ben, 'timeline.open', { room: pair }); await ask(ben, 'timeline.send', { room: pair, text: word, mentions: [] })
      let event; if (!await until(async () => (event = (await ann.messages()).find((one) => one.text === word)?.event), 20_000)) return { there: null, seen: {} }
      await ann.menu(event, 'Forward'); const open = ann.page.getByRole('dialog'); await open.waitFor({ timeout: 8000 }); await ask(ben, 'timeline.delete', { room: pair, event })
      const closes = Boolean(await until(async () => !await open.count(), 12_000)), toasts = (await ann.look()).toasts; if (!closes) await ann.page.keyboard.press('Escape'); return { there: !closes, seen: { closes, toasts } }
    },
  },
  B638: {
    words: 'Whoever corrects a message that they had forwarded: the list of chats shows it as their own words, without “Forwarded”',
    async run({ ann, ben, pair }) {
      const word = `passed on ${Date.now() % 10000}`, seen = {}; await ann.enter(pair); await ann.home(); await ask(ben, 'timeline.open', { room: pair }); await ask(ben, 'timeline.send', { room: pair, text: word, mentions: [], forwarded: true })
      const preview = async () => (await ann.rooms())?.find((one) => one.id === pair)?.preview?.content; seen.before = await until(async () => { const one = await preview(); return one?.text === word && one }, 20_000)
      let event; await until(async () => (event = (await ask(ben, 'timeline.open', { room: pair })).items?.findLast((one) => one.text === word)?.event), 10_000); if (!seen.before?.forwarded || !event) return { there: null, seen }
      await ask(ben, 'timeline.edit', { room: pair, event, text: `${word} corrected`, mentions: [] }); seen.after = await until(async () => { const one = await preview(); return one?.text === `${word} corrected` && one }, 20_000)
      return { there: !seen.after?.forwarded, seen }
    },
  },
  B639: {
    words: 'Someone changes a message on their computer, and after a break it isn’t loaded any more: what they changed on the phone meanwhile is replaced without a word',
    async run({ ben }, c) {
      const vera = await c.add(`vera${Date.now() % 10000}`, ['desktop', 'phone']), [desk, phone] = vera.gadgets, room = await c.together(vera, [ben.owner], `Twice ${Date.now() % 1000}`), seen = {}
      await desk.enter(room); await phone.enter(room); await ask(desk, 'timeline.send', { room, text: 'the first words', mentions: [] }); let event
      if (!await until(async () => (event = (await phone.messages()).find((one) => one.text === 'the first words')?.event), 20_000)) return { there: null, seen }
      await ask(phone, 'timeline.edit', { room, event, text: 'from the phone', mentions: [] }); if (!await until(async () => (await desk.messages()).find((one) => one.event === event)?.text === 'from the phone', 20_000)) return { there: null, seen }
      // This is what the page asks when the message isn't loaded there any more.
      seen.first = await ask(desk, 'timeline.edit', { room, event, text: 'from the computer', mentions: [], began: 'the first words' }); await wait(3000); seen.stays = (await phone.messages()).find((one) => one.event === event)?.text
      seen.second = await ask(desk, 'timeline.edit', { room, event, text: 'from the computer', mentions: [], began: 'from the phone' }); seen.then = Boolean(await until(async () => (await phone.messages()).find((one) => one.event === event)?.text === 'from the computer', 20_000))
      return { there: seen.first?.changed !== 'from the phone' || seen.stays !== 'from the phone' || !seen.then, seen }
    },
  },
  B640: {
    words: 'Chats that were archived or muted on the phone stand in the list of a new device as any other, until the app starts again',
    async run({ ben }, c) {
      const vic = await c.add(`vic${Date.now() % 10000}`, ['desktop']), desk = vic.gadgets[0], room = await c.together(vic, [ben.owner], `Set aside ${Date.now() % 1000}`), seen = {}
      seen.archived = await ask(desk, 'rooms.archive', { room, on: true }); seen.muted = await ask(desk, 'rooms.mute', { room, on: true }); await wait(3000)
      const phone = await c.another(vic, 'phone', `${vic.id}-new`); vic.gadgets.push(phone)
      const now = async () => { const one = (await ask(phone, 'rooms.list')).rooms?.find((one) => one.id === room); return one && [one.archived, one.muted] }
      seen.takes = Date.now(); seen.same = Boolean(await until(async () => (await now())?.every(Boolean), 15_000)); seen.takes = Date.now() - seen.takes; seen.now = await now(); return { there: !seen.same, seen }
    },
  },
  B641: {
    words: 'Somebody changes a message that was read and names you in it: “Mark as read” on that chat does nothing',
    async run({ ann, ben, group }) {
      const word = `named later ${Date.now() % 10000}`, seen = {}; await ann.enter(group); await ask(ben, 'timeline.open', { room: group }); await ask(ben, 'timeline.send', { room: group, text: word, mentions: [] }); let event
      if (!await until(async () => (event = (await ann.messages()).find((one) => one.text === word)?.event), 20_000)) return { there: null, seen }
      await wait(1500); await ann.home(); await ask(ben, 'timeline.edit', { room: group, event, text: `${word} @Ann`, mentions: [ann.owner.user] })
      const named = async () => (await ann.rooms())?.find((one) => one.id === group)?.mentions; if (!await until(named, 20_000)) return { there: null, seen: { mentions: await named() } }
      await ann.page.locator(`[data-room="${group}"]`).first().click({ button: 'right' }); await ann.page.getByRole('menuitem', { name: 'Mark as read' }).click(); seen.gone = Boolean(await until(async () => !await named(), 10_000))
      return { there: !seen.gone, seen }
    },
  },
  B642: {
    words: 'On a line that hangs, a chat is marked as unread: what is read in another chat meanwhile still counts as unread after the app was closed',
    async run({ ann, ben, pair, second }, c) {
      const room = await c.together(ben.owner, [ann.owner], `Read meanwhile ${Date.now() % 1000}`), seen = {}; await ann.enter(pair); await ask(ben, 'timeline.open', { room }); await ask(ben, 'timeline.send', { room, text: 'read this', mentions: [] })
      const unread = async () => (await ask(ann, 'rooms.list')).rooms?.find((one) => one.id === room)?.unread; if (!await until(async () => await unread() === 1, 20_000)) return { there: null, seen }
      ann.engine.line.set('hang')
      try { void ask(ann, 'rooms.mark_unread', { room: second, on: true }).catch(() => {}); await wait(700); void ask(ann, 'timeline.open', { room }).then(() => ask(ann, 'timeline.read', { room, quietly: false })).catch(() => {}); seen.goes = Boolean(await until(async () => await unread() === 0, 6000)) } finally { ann.engine.line.set('cut'); await wait(300); ann.engine.line.set('good'); await wait(3000) }
      return { there: !seen.goes, seen }
    },
  },
  B643: {
    words: 'In a chat whose messages disappear, the app goes through all that ever disappeared there each time the chat is opened, and with very many it never ends',
    async run({ ann, ben }, c) {
      const room = await c.together(ben.owner, [ann.owner], `Gone by itself ${Date.now() % 1000}`), seen = {}; await ann.enter(room); await ask(ben, 'timeline.open', { room }); await ask(ben, 'rooms.change', { room, disappearing: 30 }); await until(async () => ann.page.locator('.disappears').count(), 15_000)
      await sayMany(ben, room, 'Over soon', 400); await until(async () => !(await ask(ben, 'timeline.open', { room })).items?.some((one) => one.text?.startsWith('Over soon') && one.state !== 'sent') && (await ask(ben, 'account.unsent')).unsent === 0, 290_000); await wait(38_000); await ann.home()
      // A new start: what is still loaded in the engine isn't asked for.
      await ann.crash(); await until(async () => (await ann.look()).heading === 'home', 30_000)
      await ann.page.evaluate(() => { const { send } = WebSocket.prototype; window.asked = 0; WebSocket.prototype.send = function (text) { if (String(text).includes('"timeline.older"')) window.asked++; return send.call(this, text) } })
      await ann.enter(room); await wait(9000); seen.asked = await ann.page.evaluate(() => window.asked); seen.stays = (await ann.messages()).length; seen.some = (await ask(ann, 'timeline.open', { room })).items.slice(-3).map(({ text, at, expires_at, kind }) => [kind, text, expires_at - at, Date.now() - at]); seen.heading = (await ann.look()).title; seen.begins = await ann.page.locator('.timeline').getByText('started the chat').count()
      const view = await ann.page.locator('.timeline').boundingBox(); await ann.page.mouse.move(view.x + 200, view.y + 200); for (let turn = 0; turn < 12; turn++) { await ann.page.mouse.wheel(0, -300); await wait(500) } seen.pulled = await ann.page.evaluate(() => window.asked)
      if (!seen.asked) return { there: null, seen }
      // The server answers with more or less at once. With much, the beginning is there before anything pauses.
      return { there: seen.asked > 12 || (!seen.begins && seen.pulled <= seen.asked), seen }
    },
  },
  B644: {
    words: 'Something counts as unread that doesn’t show: whoever opens the chat and reads the newest messages has read nothing for 15 seconds',
    async run({ ann, ben, pair }, c) {
      const room = await longChat(c, ann, ben, 'Counts too much', 120), seen = {}; await ann.enter(pair); await wait(500)
      const count = async () => (await ask(ann, 'rooms.list')).rooms?.find((one) => one.id === room)?.unread, open = await tamper(ann, { 'timeline.open': { with: { unread: 1 } } })
      try {
        await ann.enter(room); await wait(300); await ask(ben, 'timeline.send', { room, text: 'read me', mentions: [] }); if (!await until(async () => (await texts(ann)).includes('read me'), 15_000)) return { there: null, seen: 'it didn’t come' }
        const began = Date.now(); seen.read = Boolean(await until(async () => (await count()) === 0, 25_000)); seen.ms = Date.now() - began
      } finally { await open.honest() }
      return { there: !seen.read || seen.ms > 7000, seen }
    },
  },
  B645: {
    words: 'Someone sends files, and “Back”, Escape or a press beside the window drops the rest without a word. Before “Send” it throws away all they picked and wrote',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Slipped ${Date.now() % 1000}`), seen = {}, { page } = ann, tag = Date.now() % 10_000; await ann.enter(room)
      const dialog = page.getByRole('dialog'), send = () => dialog.getByRole('button', { name: 'Send', exact: true }).click(), there = async () => (await ask(ben, 'timeline.open', { room })).items?.filter((one) => one.file).length ?? 0
      await page.getByTestId('files').setInputFiles([file(c, 'text', `s1${tag}`), file(c, 'photo', `s2${tag}`)]); await page.getByLabel('Caption').fill('from the pier'); await page.keyboard.press('Escape'); await wait(300); seen.asks = await dialog.last().innerText().catch(() => '')
      if (/Go back/.test(seen.asks)) { await ann.button('Go back').click(); await wait(300) }
      seen.caption = await page.getByLabel('Caption').inputValue({ timeout: 1000 }).catch(() => null); if (seen.caption !== null) await dialog.getByRole('button', { name: 'Cancel' }).click(); await wait(300); seen.gone = !await dialog.count()
      await page.getByTestId('files').setInputFiles([file(c, 'big', `s3${tag}`), file(c, 'big', `s4${tag}`), file(c, 'text', `s5${tag}`)]); await send(); await wait(200); await page.evaluate(() => window.nacreBack()); await wait(400); seen.hidden = !await dialog.count()
      await until(async () => (await there()) >= 3, 40_000); seen.came = await there()
      // The first one takes a while.
      const engine = await tamper(ann, { 'timeline.send_file': { hold: true } }); await page.getByTestId('files').setInputFiles([file(c, 'big', `s6${tag}`), file(c, 'big', `s7${tag}`), file(c, 'big', `s8${tag}`)]); await send(); await until(() => engine.held(), 10_000); await wait(700); await dialog.getByRole('button', { name: 'Cancel' }).click().catch(() => {}); await wait(300); await engine.honest(); seen.says = Boolean(await until(async () => (await ann.look()).toasts.some((one) => /sent\.$/.test(one.text)), 15_000, 200))
      return { there: seen.caption !== 'from the pier' || !seen.gone || seen.came < 3 || !seen.says, seen }
    },
  },
  B646: {
    words: 'Someone begins to make a new recovery key and closes the app at once: from then on it asks them to make one, although the old one still works',
    async run(_, c) {
      const vera = await c.add('vera', ['desktop']), [desk] = vera.gadgets, seen = {}
      const held = await tamper(desk, { 'trust.create_recovery': { hold: true, error: { code: 'unknown', message: 'It never got there' } } })
      await settings(desk, 'Account'); await desk.page.locator('.settings .row', { hasText: 'Make a new recovery key' }).click(); await desk.page.getByLabel('Your password').fill(PASSWORD); await desk.button('Go on').click()
      await desk.button('Create recovery key').click(); await wait(500); if (!await held.held()) return { there: null, seen: 'it was never asked for' }
      await desk.reload(); await wait(3000); seen.shows = (await desk.look()).heading; seen.asks = await desk.button('Create recovery key').count(); seen.phase = (await ask(desk, 'app.state')).phase
      return { there: seen.phase !== 'ready' ? null : seen.asks > 0, seen }
    },
  },
  B647: {
    words: 'A new recovery key was begun and not finished, and there’s no connection: nobody gets to the chats that are on the device',
    async run(_, c) {
      const wim = await c.add('wim', ['desktop']), yara = await c.add('yara', ['phone']), [desk] = wim.gadgets, seen = {}, room = await c.together(wim, [yara])
      await ask(yara.gadgets[0], 'timeline.send', { room, text: 'still here', mentions: [] }); await wait(1500); await ask(desk, 'account.prove', { password: PASSWORD }); if (!(await ask(desk, 'trust.create_recovery')).recovery_key) return { there: null, seen: 'no key' }
      await desk.reload(); if (!await until(async () => await desk.button('Create recovery key').count(), 15_000)) return { there: null, seen: 'it doesn’t ask' }
      desk.engine.line.set('cut')
      try {
        const link = desk.page.getByRole('button', { name: /Look at your chats/ }); seen.offers = Boolean(await until(() => link.count(), 15_000)); if (!seen.offers) return { there: true, seen }
        await link.click(); await desk.enter(room); seen.reads = Boolean(await until(async () => (await texts(desk)).includes('still here'), 15_000)); seen.says = (await desk.page.locator('.timeline').innerText().catch(() => '')).slice(-200)
      } finally { desk.engine.line.set('good') }
      seen.again = Boolean(await until(async () => await desk.button('Create recovery key').count(), 30_000))
      return { there: !seen.reads || !seen.again, seen }
    },
  },
  B648: {
    words: 'Without a connection someone tries to change their name: afterwards the settings know neither their name nor their picture',
    async run({ cleo }) {
      const seen = {}, { name } = await ask(cleo, 'account.profile'); await wait(500)
      try {
        cleo.engine.line.set('cut'); await wait(800); seen.said = (await ask(cleo, 'account.set_profile', { name: 'Not now' })).error ?? 'fine'; seen.name = (await ask(cleo, 'account.profile')).name ?? null
      } finally { cleo.engine.line.set('good') }
      return { there: seen.said === 'fine' ? null : seen.name !== name, seen: { ...seen, name: seen.name, was: name } }
    },
  },
  B649: {
    words: 'A song says “0:00” until it’s played, and a press into the middle of it plays from the beginning',
    async run({ ann, ben, pair }) {
      const seen = {}, rate = 8000, seconds = 8, wav = Buffer.alloc(44 + rate * seconds * 2); wav.write('RIFF', 0); wav.writeUInt32LE(wav.length - 8, 4); wav.write('WAVEfmt ', 8); wav.writeUInt32LE(16, 16); wav.writeUInt16LE(1, 20); wav.writeUInt16LE(1, 22); wav.writeUInt32LE(rate, 24); wav.writeUInt32LE(rate * 2, 28); wav.writeUInt16LE(2, 32); wav.writeUInt16LE(16, 34); wav.write('data', 36); wav.writeUInt32LE(wav.length - 44, 40)
      const name = `tide${Date.now() % 10_000}.wav`; await ann.enter(pair); await ann.page.getByTestId('files').setInputFiles({ name, mimeType: 'audio/wav', buffer: wav }); await ann.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click()
      await ben.enter(pair); const row = ben.page.locator('.message', { hasText: name }).last(); if (!await until(async () => await row.count(), 20_000)) return { there: null, seen: 'it didn’t come' }
      seen.before = await row.locator('.sound small').innerText(); const wave = await row.locator('.wave').boundingBox(); await ben.page.mouse.click(wave.x + wave.width / 2, wave.y + wave.height / 2); await until(async () => /0:0[4-7]/.test(await row.locator('.sound small').innerText()), 8000, 100); seen.at = await row.locator('.sound small').innerText()
      await row.getByRole('button', { name: /^Pause/ }).click().catch(() => {})
      return { there: seen.before !== '0:08' || !/0:0[4-7]/.test(seen.at), seen }
    },
  },
  B650: {
    words: 'Signing out throws away a voice message or files that wait in a chat, and doesn’t say so',
    async run({ ann, pair, second }, c) {
      const seen = {}, { page } = ann; await ann.enter(second); await ann.button('Record a voice message').click(); await ann.page.locator('.recording').waitFor({ timeout: 20_000 }); await wait(2200); await page.locator(`[data-room="${pair}"]`).click()
      seen.waits = Boolean(await until(async () => (await ann.look()).toasts.some((one) => /waits in its chat/.test(one.text)), 10_000)); if (!seen.waits) return { there: null, seen }
      await ann.home(); await ann.button('Settings').last().click(); await page.locator('.settings .row', { hasText: 'Sign out' }).click(); const asks = page.getByRole('dialog', { name: 'Sign out?' }).or(page.getByRole('alertdialog', { name: 'Sign out?' })).last(); await asks.waitFor(); await wait(600)
      seen.text = await asks.innerText(); await asks.getByRole('button', { name: 'Cancel' }).click(); await ann.home(); await ann.enter(second); await page.getByRole('button', { name: /^(Delete|Throw|Discard)/ }).last().click({ timeout: 3000 }).catch(() => {})
      return { there: !/hasn’t been sent yet/.test(seen.text), seen }
    },
  },
  B651: {
    words: 'On a phone the first emoji brings up the keyboard, and the next press lands on that. And the keyboard closes after every message',
    async run({ ben, pair }) {
      const seen = {}, { page } = ben; await page.evaluate(() => { const media = window.matchMedia.bind(window); window.matchMedia = (what) => (what.includes('coarse') ? { matches: true } : media(what)) }); await ben.enter(pair); const box = ben.field; await box.fill('so good'); await box.evaluate((one) => one.setSelectionRange(2, 2)); await box.blur()
      await ben.button('Emoji').click(); await page.locator('.emoji-grid button').filter({ hasText: /^\p{Emoji_Presentation}$/u }).first().waitFor()
      for (let n = 0; n < 2; n++) { await page.locator('.emoji-grid button').filter({ hasText: /^\p{Emoji_Presentation}$/u }).nth(3 + n).click(); await wait(150) }
      seen.keyboard = await box.evaluate((one) => document.activeElement === one); seen.text = await box.inputValue(); if (await page.locator('.emoji-picker').count()) await ben.button('Emoji').click()
      await box.fill('and on'); await box.focus(); await ben.button('Send').click(); await wait(400); seen.stays = await box.evaluate((one) => document.activeElement === one)
      await ben.reload()
      return { there: seen.keyboard || !/^so\p{Emoji_Presentation}{2} good$/u.test(seen.text) || !seen.stays, seen }
    },
  },
  B652: {
    words: 'Someone opens a video while they record a voice message: its sound goes into the recording',
    async run({ ann, ben, pair }, c) {
      const seen = {}, tag = `v${Date.now() % 10_000}`; await ben.enter(pair); await ben.page.getByTestId('files').setInputFiles(file(c, 'video', tag)); await ben.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click()
      await ann.enter(pair); const film = ann.page.locator('.picture-button[aria-label^="Open video"]').last(); if (!await until(async () => await film.count(), 25_000)) return { there: null, seen: 'it didn’t come' }
      await ann.button('Record a voice message').click(); await wait(800); await film.click(); await wait(800); seen.opens = await ann.page.locator('dialog.viewer').count(); seen.says = (await ann.look()).toasts.map((one) => one.text)
      if (seen.opens) await ann.page.keyboard.press('Escape'); await ann.page.getByRole('button', { name: /^(Delete|Throw|Discard)/ }).last().click({ timeout: 3000 }).catch(() => {}); await wait(300)
      return { there: seen.opens > 0 || !seen.says.some((one) => /recording/.test(one)), seen }
    },
  },
  B653: {
    words: 'Someone speaks to a contact who leaves the chat meanwhile: “It waits in its chat”, but nobody can get to it there',
    async run(_, c) {
      const olga = await c.add('olga', ['desktop']), rudi = await c.add('rudi', ['phone']), [desk] = olga.gadgets, [phone] = rudi.gadgets, seen = {}, room = await c.together(olga, [rudi]); await desk.enter(room); await wait(500)
      await desk.button('Record a voice message').click(); await desk.page.locator('.recording').waitFor({ timeout: 20_000 }); await wait(2200); await ask(phone, 'rooms.leave', { room }); const anew = desk.button('Start a new one'); if (!await until(() => anew.count(), 15_000)) return { there: null, seen: 'nobody hears of it' }
      await wait(1000); seen.toasts = (await desk.look()).toasts.map((one) => one.text); await anew.click(); seen.waits = Boolean(await until(async () => await desk.button('Send voice message').count(), 10_000))
      seen.shows = (await desk.page.locator('.conversation').innerText().catch(() => '')).slice(-200)
      return { there: !seen.waits, seen }
    },
  },
  B654: {
    words: 'A call comes while someone looks whether they know a new device: afterwards nobody asks them any more',
    async run(_, c) {
      const gwen = await c.add('gwen', ['phone', 'desktop', 'tablet']), [phone, , tablet] = gwen.gadgets, uma = (await c.add('uma', ['phone'])).gadgets[0], room = await c.together(gwen, [uma.owner]), seen = {}, ask1 = phone.page.getByRole('dialog', { name: /^Did you add / })
      // Right after one was removed it asks about the others. Otherwise only after an hour.
      const known = async (g) => (await ask(g, 'trust.devices')).devices ?? []; await until(async () => (await known(phone)).filter((one) => one.approved).length === 3, 30_000)
      seen.removed = (await ask(phone, 'trust.remove_device', { device: (await known(tablet)).find((one) => one.this)?.id, password: PASSWORD })).error ?? true
      if (!await until(() => ask1.count(), 30_000)) return { there: null, seen: 'nobody asked' }
      await ask1.getByRole('button', { name: /^No/ }).click(); await wait(600); seen.page = (await phone.look()).dialogs
      await uma.enter(room); await uma.button('Voice call').first().click(); const call = phone.page.getByTestId('incoming'); if (!await until(() => call.count(), 25_000)) return { there: null, seen: { ...seen, call: false } }
      await call.getByRole('button', { name: 'Answer', exact: true }).first().click(); await wait(2500); await uma.button('Leave the call').first().click(); await until(async () => !(await phone.look()).call, 15_000)
      seen.asks = Boolean(await until(() => ask1.count(), 8000))
      return { there: !seen.asks, seen }
    },
  },
  B655: {
    words: 'Someone leaves a chat right after it was made, and “Start a new one” there does nothing for 20 seconds',
    async run(_, c) {
      const nora = await c.add('nora', ['desktop']), paul = await c.add('paul', ['phone']), [desk] = nora.gadgets, [phone] = paul.gadgets, room = await c.together(nora, [paul])
      const first = (await ask(desk, 'rooms.start_chat', { user: paul.user })).room; await desk.enter(room); const left = (await ask(phone, 'rooms.leave', { room: first })).error ?? true; if (!await until(() => desk.button('Start a new one').count(), 10_000)) return { there: null, seen: { left } }
      const next = (await ask(desk, 'rooms.start_chat', { user: paul.user })).room
      return { there: !next || next === first, seen: { room, first, next } }
    },
  },
  B656: {
    words: 'Someone reads a chat on a line that hangs, and the app ends before the server has answered: afterwards it counts as unread again',
    async run({ ann, ben, pair, second }) {
      const count = async () => (await ann.rooms())?.find((one) => one.id === pair)?.unread, seen = {}; await ann.enter(second); await wait(500); await ask(ben, 'timeline.send', { room: pair, text: 'read, and gone', mentions: [] })
      if (!await until(async () => (await count()) > 0, 15_000)) return { there: null, seen: 'it didn’t come' }
      ann.engine.line.set('hang')
      try { await ann.enter(pair); await wait(1500); seen.read = await count(); await ann.crash(); await until(async () => (await ann.look()).heading === 'home', 30_000); await wait(2500); seen.after = await count() } finally { ann.engine.line.set('cut'); await wait(500); ann.engine.line.set('good'); await wait(3000) }
      return { there: seen.read !== 0 ? null : seen.after !== 0, seen }
    },
  },
  B657: {
    words: 'A keyboard loses its place: after “Clear search”, after “Stop” beside an answer, while a voice message is recorded, and after going back to the list on a small window',
    async run({ ann, ben, pair }) {
      const seen = {}, { page } = ann, at = (g = ann) => g.page.evaluate(() => { const one = document.activeElement; return one === document.body ? 'nowhere' : one?.getAttribute('aria-label') ?? one?.dataset.room ?? one?.tagName })
      await ann.home(); const search = page.getByLabel('Search chats and messages'); await search.fill('zzz'); await page.getByLabel('Clear search').click(); await wait(200); seen.search = await at()
      await ann.enter(pair); await ask(ben, 'timeline.send', { room: pair, text: 'which one?', mentions: [] }); const row = page.locator('.message', { hasText: 'which one?' }).last(); await row.waitFor({ timeout: 15_000 }); await wait(500)
      await row.locator('.bubble').click({ button: 'right' }); await page.getByRole('menuitem', { name: 'Reply' }).click(); await page.locator('.editing button').last().click(); await wait(200); seen.stop = await at()
      await ann.button('Record a voice message').focus(); await page.keyboard.press('Enter'); await page.locator('.recording').waitFor({ timeout: 20_000 }); await wait(300); seen.records = await at(); await ann.button('Throw away').click(); await wait(300)
      await ben.enter(pair); await ben.button('Back to chats').focus(); await ben.page.keyboard.press('Enter'); await wait(600); seen.back = await at(ben)
      return { there: seen.search !== 'Search chats and messages' || seen.stop !== 'Message' || seen.records !== 'Recording' || seen.back !== pair, seen }
    },
  },
  B658: {
    words: 'Someone who can’t see the screen hears nothing of the pictures that are compared, nor of the same words said twice, nor how many hits a search has',
    async run({ ann, ben, pair }, c) {
      const seen = {}, vic = await c.add('vic', ['desktop']), wanda = await c.add('wanda', ['phone']), [one] = vic.gadgets, [two] = wanda.gadgets, room = await c.together(vic, [wanda]), says = (g) => g.page.locator('[role=status]').allInnerTexts().then((all) => all.join(' | '))
      await one.enter(room); await wait(800); await one.page.locator('.conversation-title').click(); await one.button('Verify').click(); await wait(500); seen.waits = /has to be accepted/.test(await one.page.locator('dialog [role=status]').first().innerText()); await pressing(two, 'Start', 20_000); await until(() => one.page.getByTestId('emoji').count(), 30_000); await wait(300)
      const names = (await one.page.getByTestId('emoji').locator('small').allInnerTexts()).join(', '); seen.pictures = (await says(one)).includes(names) && names.length > 10
      await ann.enter(pair); await ann.page.evaluate(() => { window.said = 0; new MutationObserver(() => window.said++).observe(document.querySelector('.conversation > .unseen[role=status], .unseen[role=status]').parentElement, { childList: true, subtree: true }) })
      const heard = () => ann.page.locator('span[role=status] > span').first().evaluate((one) => (one.mine ??= Math.random())).catch(() => null)
      await ask(ben, 'timeline.send', { room: pair, text: 'ok', mentions: [] }); await wait(2500); const first = await heard(); await ask(ben, 'timeline.send', { room: pair, text: 'ok', mentions: [] }); await wait(2500); const next = await heard(); seen.again = Boolean(first && next && first !== next)
      await ann.home(); await ann.page.getByLabel('Search chats and messages').fill('ok'); seen.hits = Boolean(await until(async () => /\d+ messages?/.test(await says(ann)), 10_000)); await ann.page.getByLabel('Clear search').click()
      return { there: !seen.waits || !seen.pictures || !seen.again || !seen.hits, seen }
    },
  },
  B659: {
    words: 'Someone accepts a chat for two, the answer to that gets lost, and they press it again: the chat is a group for good on this device, and nobody can write in it',
    async run({ ann }, c) {
      const xena = await c.add('xena', ['phone']), [phone] = xena.gadgets, line = phone.engine.line, seen = {}
      await ask(ann, 'people.search', { query: xena.user }); const { room } = await ask(ann, 'rooms.start_chat', { user: xena.user })
      if (!room || !await until(async () => (await phone.rooms())?.some((one) => one.id === room && one.invited), 20_000)) return { there: null, seen: { room } }
      line.mutes = /\/join(\/|\?|$)/; const at = Date.now(); seen.first = (await ask(phone, 'rooms.accept', { room })).code ?? 'done'; line.mutes = null; seen.took = Date.now() - at; seen.lost = line.counts.unanswered
      seen.next = (await ask(phone, 'rooms.accept', { room })).code ?? 'done'; await wait(4000); const now = (await phone.rooms()).find((one) => one.id === room); Object.assign(seen, { direct: now?.direct, contact: now?.contact === ann.owner.user })
      seen.sent = (await ask(phone, 'timeline.send', { room, text: 'here I am', mentions: [] })).error ?? 'fine'; seen.came = Boolean(await until(async () => (await ask(ann, 'timeline.open', { room })).items?.some((one) => one.text === 'here I am'), 15_000))
      return { there: !seen.lost ? null : !seen.direct || !seen.contact || !seen.came, seen }
    },
  },
  B660: {
    words: 'Someone leaves a group and closes the app at once: they stay in it, and nobody else there can write any more',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Gone in a hurry'), line = ben.engine.line, seen = {}; await ask(ben, 'timeline.open', { room }); await wait(1500)
      line.heard = (request) => { if (/\/send\/|sendToDevice/.test(request.url)) line.hangs = /\/(state|leave|members|joined_members)(\/|\?|$)/ }
      try { void ben.page.evaluate((room) => { window.ear.run('rooms.leave', { room }).catch(() => {}) }, room); seen.told = Boolean(await until(async () => line.hangs, 8000)); await wait(1500) } finally { await ben.crash(); line.heard = line.hangs = null }
      await until(async () => (await ben.look()).heading === 'home', 30_000); const there = async () => (await ask(ann, 'rooms.info', { room })).people?.length
      seen.left = Boolean(await until(async () => await there() === 1, 40_000)); seen.listed = (await ben.rooms())?.some((one) => one.id === room); return { there: seen.told ? !seen.left || seen.listed : null, seen }
    },
  },
  B661: {
    words: 'Someone starts a chat, and the server never hears that it’s one for two: on their other devices it’s a group with a stranger',
    async run(_, c) {
      const { lena, first, away } = await twoDevices(c), yuri = await c.add('yuri', ['phone']), line = first.engine.line, seen = {}
      line.refuse = /\/account_data\/m\.direct/; let room; try { await ask(first, 'people.search', { query: yuri.user }); room = (await ask(first, 'rooms.start_chat', { user: yuri.user })).room } finally { line.refuse = null }
      if (!room) return { there: null, seen }
      const row = async () => (await away.rooms())?.find((one) => one.id === room); if (!await until(row, 20_000)) return { there: null, seen: { room, lena: lena.id } }
      seen.direct = Boolean(await until(async () => (await row())?.direct, 25_000)); return { there: !seen.direct, seen }
    },
  },
  B662: {
    words: 'A group gets a new name or picture, and the answer to that gets lost: it keeps the old one for good, for everybody',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Before'), line = ann.engine.line, seen = {}; line.mutes = /\/state\/m\.room\.name/
      try { seen.said = (await ask(ann, 'rooms.change', { room, name: 'Afterwards' })).code ?? 'done' } finally { line.mutes = null }
      const called = (g) => until(async () => (await g.rooms())?.find((one) => one.id === room)?.name === 'Afterwards', 15_000).then(Boolean); [seen.ann, seen.ben] = await Promise.all([ann, ben].map(called)); return { there: !seen.ann || !seen.ben, seen }
    },
  },
  B663: {
    words: 'Someone was taken out of a group with one other person: the chat says “Only you” there, though it’s everybody but them',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], 'Two of us'), seen = {}; await ben.enter(room); await ask(ben, 'timeline.send', { room, text: 'so there is something to read', mentions: [] }); await wait(1500); await ask(ann, 'rooms.remove', { room, user: ben.owner.user })
      if (!await until(async () => (await ben.rooms())?.find((one) => one.id === room)?.over, 20_000)) return { there: null, seen: (await ben.rooms())?.find((one) => one.id === room) }
      await wait(1500); seen.head = await ben.page.locator('.conversation header').innerText(); return { there: /Only you/.test(seen.head), seen }
    },
  },
  B664: {
    words: 'The answer to “Create group” gets lost, the person changes the name and presses it again: there are two groups, and everyone is asked to both',
    async run({ ann, ben }) {
      const seen = {}, start = (name) => ask(ann, 'rooms.start_group', { name, people: [ben.owner.user] }), asked = async () => (await ben.rooms()).filter((one) => ['First thought', 'Second thought'].includes(one.name)).map((one) => one.name).join(', ')
      ann.engine.line.mutes = /\/createRoom/; ann.engine.line.set('nonews'); try { seen.first = (await start('First thought')).code ?? 'done' } finally { ann.engine.line.mutes = null; ann.engine.line.set('good') }
      seen.next = (await start('Second thought')).code ?? 'done'; seen.right = Boolean(await until(async () => await asked() === 'Second thought', 15_000)); await wait(2000); seen.ben = await asked(); seen.ann = (await ann.rooms()).filter((one) => / thought$/.test(one.name)).length
      return { there: seen.first === 'done' || seen.next !== 'done' ? null : seen.ben !== 'Second thought' || seen.ann !== 1, seen }
    },
  },
  B665: {
    words: 'A call that came while a device was out of reach: it says so nowhere but in the list, and nobody is told that they were called',
    async run({ ann, ben, pair }) {
      const seen = {}; await settings(ann, 'Notifications'); await listens(ann); await ann.home(); await ann.page.evaluate(() => { document.hasFocus = () => false }); ann.engine.line.set('cut')
      try {
        await ben.enter(pair); await ben.button('Voice call').first().click(); await wait(6000); await ben.button('Leave the call').first().click(); await wait(2000); ann.engine.line.set('good')
        seen.missed = Boolean(await until(async () => (await ann.rooms())?.find((one) => one.id === pair)?.mentions, 40_000)); await wait(6000); seen.notes = await ann.page.evaluate(() => window.notes.map((one) => one.body))
        return { there: seen.missed ? seen.notes.filter((one) => one === 'Missed call').length !== 1 : null, seen }
      } finally { ann.engine.line.set('good'); await ann.page.evaluate(() => { delete document.hasFocus }) }
    },
  },
  B666: {
    words: 'The clock of a device is set forward by three minutes: from then on no call rings there, also when the clock is right again',
    async run({ ann, ben, pair }) {
      const seen = {}, rings = async () => { await ann.enter(pair); await ann.button('Voice call').first().click(); const rang = Boolean(await until(() => ben.page.getByTestId('incoming').isVisible(), 12_000)); await ann.button('Leave the call').first().click(); await until(async () => !(await ben.page.getByTestId('incoming').count()), 10_000); await wait(1000); return rang }
      await ben.home(); seen.before = await rings(); await wait(20_000); ben.engine.clock(180); await wait(7000); ben.engine.clock(0); await wait(3000)
      try { await ask(ann, 'timeline.send', { room: pair, text: 'and now?', mentions: [] }); await wait(1500); seen.after = await rings() } finally { await ben.engine.kill(); await ben.engine.up(); await ben.reload() }
      return { there: seen.before ? !seen.after : null, seen }
    },
  },
  B667: {
    words: 'A device wakes up, or its lock is opened, and every chat with something new makes a sound of its own while the person looks at the list; and a message that could only be opened late makes two',
    async run({ ann, pair, second }) {
      const seen = {}; await settings(ann, 'Notifications'); await listens(ann); await ann.home(); await wait(5000)
      // The list as the engine would tell it, with all of it read: other tests leave something unread. What it says by itself after that is older, and doesn’t count.
      const says = (changes) => ann.page.evaluate(async (changes) => { const all = await window.ear.run('rooms.list'), list = all.rooms ?? all; window.later_ = (window.later_ ?? 0) + 1e9; window.ear.say('rooms.list', { ...all, order: [all.order[0], all.order[1] + window.later_], rooms: list.map((one) => ({ ...one, unread: 0, mentions: 0, ...changes[one.id] })) }) }, changes)
      const notes = () => ann.page.evaluate(() => window.notes.length), at = Date.now(), words = (text) => ({ content: { kind: 'message', type: 'text', text, mentions: [], edited: false }, sender: '@ben:pqc.localhost', name: 'Ben', own: false, twin: false })
      await says({}); await wait(300); await ann.page.evaluate(() => { document.hasFocus = () => true; window.dispatchEvent(new Event('online')) }); await wait(300); await says({ [pair]: { unread: 1, at, preview: words('one') }, [second]: { unread: 1, at, preview: words('two') } }); await wait(1500); seen.woke = await notes()
      await says({}); await wait(6000); await says({}); await wait(300); const before = await notes(), last = (await ann.rooms()).find((one) => one.id === pair).at
      await ann.page.evaluate(() => { document.hasFocus = () => false }); await says({ [pair]: { unread: 1, at: last } }); await wait(6500); seen.closed = await notes() - before; seen.row = await ann.page.locator(`.chat-row[data-room="${pair}"]`).first().innerText(); await says({ [pair]: { unread: 1, at: at + 9000, preview: words('late key') } }); await wait(6000)
      seen.then = await ann.page.evaluate((before) => window.notes.slice(before).map((one) => [one.body, one.silent]), before); await ann.page.evaluate(() => { delete document.hasFocus }); await ann.reload()
      return { there: seen.closed === 1 ? seen.woke !== 0 || seen.then.filter(([, silent]) => !silent).length !== 1 : null, seen }
    },
  },
  B668: {
    words: 'The search shows 20 messages of a chat and says they’re the newest; it says “Nothing found” while it’s still catching up; its words go when the time zone changes; and what was edited stays after its time',
    async run({ ann, ben, pair }, c) {
      const seen = {}; await ask(ann, 'timeline.open', { room: pair }); await ask(ben, 'timeline.open', { room: pair }); await many(ben, pair, 25, 'kumquat')
      seen.many = await until(async () => { const { results } = await ask(ann, 'timeline.search', { query: 'kumquat' }); return results?.length >= 25 && results.length }, 25_000) || (await ask(ann, 'timeline.search', { query: 'kumquat' })).results?.length
      const room = await c.together(ann.owner, [ben.owner], 'For a day'); await ask(ann, 'rooms.change', { room, disappearing: 86_400 }); await wait(1500); await ask(ben, 'timeline.open', { room }); await ask(ben, 'timeline.send', { room, text: 'the persimmon is ripe', mentions: [] })
      const mine = async () => (await ask(ben, 'timeline.open', { room })).items?.findLast((one) => /persimmon/.test(one.text) && one.event); const { event } = await until(mine, 15_000) || {}; if (!event) return { there: null, seen }
      await ask(ben, 'timeline.edit', { room, event, text: 'the persimmon is very ripe', mentions: [] }); const hit = await until(async () => (await ask(ann, 'timeline.search', { query: 'very ripe' })).results?.[0], 15_000); seen.ends = Boolean(hit?.expires_at)
      await ann.home(); const field = ann.page.getByLabel('Search chats and messages'), says = () => ann.page.locator('.list-scroll').innerText(), engine = await tamper(ann, { 'timeline.search': { ok: { results: [], behind: true } } })
      await field.fill('quincequince'); await wait(3000); seen.early = /Nothing found/.test(await says()); await engine.honest(); seen.found = Boolean(await until(async () => /Nothing found/.test(await says()), 8000))
      await ann.page.evaluate(() => { const { resolvedOptions } = Intl.DateTimeFormat.prototype; Intl.DateTimeFormat.prototype.resolvedOptions = function () { return { ...resolvedOptions.call(this), timeZone: 'Pacific/Apia' } } }); await wait(6000); seen.stands = await field.inputValue(); await ann.reload()
      return { there: !hit ? null : seen.many < 25 || !seen.ends || seen.early || !seen.found || seen.stands !== 'quincequince', seen }
    },
  },
  B669: {
    words: 'A file that the server doesn’t have any more looks as if it was here, and a tap on it says “The server doesn’t know that.”',
    async run({ ann, ben, pair }) {
      const seen = {}, line = ann.engine.line, name = `Gone ${Date.now() % 10_000}.bin`; line.forgot = /\/media\/.*download/
      try {
        await ask(ben, 'timeline.open', { room: pair }); await ask(ben, 'timeline.send_file', { room: pair, name, mime: 'application/octet-stream', data: Buffer.alloc(20_000, 5).toString('base64') }); await ann.enter(pair)
        const row = ann.page.locator('.message', { hasText: name }).last(); if (!await until(async () => await row.count(), 20_000)) return { there: null, seen: 'it didn’t come' }
        seen.note = Boolean(await until(async () => /Not on this device/.test(await row.innerText()), 12_000)); await row.locator('.file').click(); await wait(2500); seen.says = (await ann.look()).toasts.map((one) => one.text)
        return { there: !seen.note || !seen.says.some((one) => /has deleted this file/.test(one)), seen }
      } finally { line.forgot = null }
    },
  },
  B670: {
    words: 'The app is closed while a file is on its way: it only comes a minute after the next start, and an hour later if that fails',
    async run({ ann, ben, pair }) {
      const seen = {}, line = ann.engine.line, name = `Later ${Date.now() % 10_000}.bin`; await ask(ann, 'timeline.open', { room: pair }); await ask(ben, 'timeline.open', { room: pair }); line.refuse = /\/media\/.*download/
      const there = async () => (await ask(ann, 'timeline.open', { room: pair })).items?.find((one) => one.file?.name === name)
      try { await ask(ben, 'timeline.send_file', { room: pair, name, mime: 'application/octet-stream', data: Buffer.alloc(30_000, 6).toString('base64') }); if (!await until(there, 20_000)) return { there: null, seen: 'it didn’t come' }; await wait(2500) } finally { line.refuse = null }
      await ann.crash(); await until(async () => (await ann.look()).heading === 'home', 30_000); await wait(20_000); line.set('cut'); await wait(500)
      try { const { file } = await until(there, 10_000) || {}; seen.here = !(await ask(ann, 'media.get', { source: file.source, size: file.info?.size })).error } finally { line.set('good') }
      return { there: !seen.here, seen }
    },
  },
  B671: {
    words: 'Of two voice messages that still load, the second one that was tapped never plays; a film that loads while somebody calls plays over the ringing',
    async run({ ann, ben }, c) {
      const seen = {}, room = await c.together(ann.owner, [ben.owner], 'Loading'); for (let n = 0; n < 2; n++) { await c.move(ben, 'voice', { room, ms: 3000, away: false }); await wait(600) }
      await ben.enter(room); await ben.page.getByTestId('files').setInputFiles(file(c, 'video', 'loading')); await ben.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click(); await ann.enter(room)
      const plays = ann.page.getByRole('button', { name: 'Play voice message' }), film = ann.page.locator('.picture-button[aria-label^="Open video"]').last(); if (!await until(async () => await plays.count() === 2 && await film.count(), 40_000)) return { there: null, seen: 'they didn’t come' }
      await ann.page.evaluate(() => { window.sounds = []; const { Audio } = window; window.Audio = function (...args) { const one = new Audio(...args); window.sounds.push(one); return one } })
      let engine = await tamper(ann, { 'media.get': { hold: true } }); await plays.nth(0).click(); await wait(200); await plays.nth(1).click(); await wait(400); await engine.honest(); await wait(1500)
      seen.pause = await ann.page.locator('.sound button').evaluateAll((all) => all.map((one) => one.getAttribute('aria-label') === 'Pause')); await ann.page.evaluate(() => window.sounds.forEach((one) => one.pause()))
      engine = await tamper(ann, { 'media.get': { hold: true } }); await film.click(); await wait(400); await ben.button('Voice call').first().click(); await ann.page.getByTestId('incoming').waitFor({ timeout: 20_000 }); await engine.honest(); await until(() => ann.page.locator('.viewer video').count(), 8000); await wait(1000)
      seen.film = await ann.page.locator('.viewer video').evaluateAll((all) => all.map((one) => one.paused)); await ben.button('Leave the call').first().click(); await wait(1500); await ann.page.keyboard.press('Escape'); await wait(300)
      return { there: seen.pause.length !== 2 || seen.film.length !== 1 ? null : !seen.pause[1] || seen.pause[0] || !seen.film[0], seen }
    },
  },
  B672: {
    words: 'With one device only, a wrong password under “Change password” with “Sign out my other devices” on: the next start asks “Is your password changed?”',
    async run(_, c) {
      const seen = {}, [g] = (await c.add('petra', ['desktop'])).gadgets; seen.said = (await ask(g, 'account.change_password', { old: 'not this one', new: 'something quite long', sign_out_others: true })).code
      await wait(500); await g.crash(); await until(async () => (await g.look()).heading === 'home', 30_000); await wait(1500); seen.asks = (await g.look()).dialogs; seen.waits = (await ask(g, 'app.state')).password_waits ?? false
      return { there: seen.said !== 'wrong_password' ? null : seen.waits || seen.asks.length > 0, seen }
    },
  },
  B673: {
    words: 'Someone signs in, the line breaks, and they open the app again without a connection: “The server says that you have no security identity”, with a button that makes a new one',
    async run(_, c) {
      const seen = {}, owner = await c.add('quinn', ['phone']), [g] = (await c.blank('nils')).gadgets, line = g.engine.line, { page } = g; line.refuse = /\/keys\/query/
      try {
        await g.button('I already have an account').click(); await wait(500); await page.getByLabel('Server').fill(line.url); await page.getByLabel('Username').fill(owner.id); await page.getByLabel('Password').fill(owner.password ?? PASSWORD); await g.button('Sign in').last().click()
        seen.first = await until(async () => { const text = await page.locator('main').first().innerText(); return (/can’t be reached|doesn’t answer|Approve this device|No security identity/.exec(text) || [])[0] }, 60_000)
        await g.engine.kill(); line.set('cut'); await g.engine.up(); await g.reload(); await wait(6000); seen.then = (await page.locator('main').first().innerText()).slice(0, 160)
      } finally { line.refuse = null; line.set('good') }
      seen.later = Boolean(await until(async () => /Approve this device/.test(await page.locator('main').first().innerText()), 30_000)); return { there: !seen.first ? null : /No security identity/.test(seen.then) || !seen.later, seen }
    },
  },
  B674: {
    words: 'The server is slow, and each request takes four seconds: nobody can approve a device with their recovery key',
    async run(_, c) {
      const seen = {}, owner = await c.add('ruth', ['phone']), g = await c.another(owner, 'desktop', 'second', false), at = Date.now(); g.engine.line.far = 4000
      try { seen.said = (await ask(g, 'trust.unlock_recovery', { recovery_key: owner.key })).error ?? 'done' } finally { g.engine.line.far = 0 }
      seen.took = Math.round((Date.now() - at) / 1000); seen.state = (await ask(g, 'app.state')).phase; return { there: seen.said !== 'done' || seen.state !== 'ready', seen }
    },
  },
  B675: {
    words: 'Somebody answers late and is still connecting: the caller reads “didn’t answer” and the call ends for both',
    async run({ ann, ben, pair }, c) {
      const seen = {}; await ben.home(); await ann.enter(pair); await ann.button('Voice call').first().click(); await ben.page.getByTestId('incoming').waitFor({ timeout: 20_000 }); await wait(35_000)
      // The ringing is over after 45 seconds, and by then nobody has got through to the media server.
      c.world.freezeMedia()
      try { await ben.button('Answer').first().click(); await wait(14_000); seen.says = (await ann.look()).toasts.map((one) => one.text); seen.goes = Boolean((await ann.look()).call) } finally { c.world.wakeMedia() }
      seen.talk = Boolean(await until(async () => await ann.page.evaluate(() => document.querySelectorAll('section.call .tile').length > 1 && !/Not connected|Waiting for/.test(document.querySelector('section.call').innerText)), 40_000)); await ann.button('Leave the call').first().click({ timeout: 3000 }).catch(() => {}); await wait(1500); await ben.button('Leave the call').first().click({ timeout: 2000 }).catch(() => {})
      return { there: !seen.goes, seen }
    },
  },
  B676: {
    words: 'Two people take more than a minute to compare the pictures: “Not confirmed. Someone may be in between”',
    async run(_, c) {
      const seen = {}, sina = await c.add('sina', ['desktop']), theo = await c.add('theo', ['phone']), room = await c.together(sina, [theo]), [one] = sina.gadgets, [two] = theo.gadgets
      await one.enter(room); await wait(800); await one.page.locator('.conversation-title').click(); await one.button('Verify').click(); await pressing(two, 'Start', 20_000); if (!await until(async () => (await one.page.getByTestId('emoji').count()) && (await two.page.getByTestId('emoji').count()), 30_000)) return { there: null, seen: 'no pictures' }
      for (let n = 0; n < 8; n++) { await wait(10_000); await ask(two, 'timeline.open', { room }); await ask(two, 'timeline.send', { room, text: `still looking ${n}`, mentions: [] }) }
      seen.stands = await one.page.getByTestId('emoji').count(); seen.says = (await one.page.locator('.verdict').innerText().catch(() => '')).slice(0, 80); await pressing(one, 'They match', 3000); await pressing(two, 'They match', 3000)
      seen.good = Boolean(await until(async () => (await ask(one, 'trust.contact', { user: theo.user })).verified, 20_000)); return { there: !seen.good, seen }
    },
  },
  B677: {
    words: 'Someone at the end of a chat presses a hit of the search among the last messages: “Go to the end” appears, and the chat doesn’t follow what comes next',
    async run({ ann, ben, pair }) {
      const stamp = `quill${Date.now() % 100_000}`, seen = {}; for (let n = 0; n < 6; n++) await ask(ben, 'timeline.send', { room: pair, text: `${stamp} ${n}`, mentions: [] })
      await ann.enter(pair); await ann.page.getByText(`${stamp} 5`).last().waitFor({ timeout: 20_000 }); await wait(1500)
      await ann.page.getByLabel('Search chats and messages').fill(`${stamp} 4`); const hit = ann.page.locator('.list-scroll').getByText(`${stamp} 4`).first(); await hit.waitFor({ timeout: 15_000 }); await hit.click(); await wait(2000)
      seen.arrow = await ann.page.locator('.to-end').count(); await ask(ben, 'timeline.send', { room: pair, text: `${stamp} and on`, mentions: [] }); const next = ann.page.locator('.message', { hasText: `${stamp} and on` }).last(); await next.waitFor({ state: 'attached', timeout: 15_000 }); await wait(1200)
      seen.follows = await next.evaluate((row) => { const view = row.closest('.messages, .timeline, [data-testid=messages]') ?? row.parentElement.parentElement; return row.getBoundingClientRect().bottom <= view.getBoundingClientRect().bottom + 2 }); await ann.page.getByLabel('Search chats and messages').fill('')
      return { there: seen.arrow > 0 || !seen.follows, seen }
    },
  },
  B678: {
    words: 'Someone changes a message that still waits, and chooses “Don’t send” for it: “Edit message” stays there, and saving fails each time',
    async run({ ann, pair }) {
      const text = `waits ${Date.now() % 100_000}`, seen = {}; await ann.enter(pair); ann.engine.line.set('cut')
      try {
        await wait(1500); await ann.page.getByLabel('Message', { exact: true }).fill(text); await ann.page.keyboard.press('Enter'); const row = ann.page.locator('.message', { hasText: text }).last(); await row.waitFor({ timeout: 8000 })
        const menu = async (name) => { await row.locator('.bubble').click({ button: 'right' }); await ann.page.getByRole('menuitem', { name }).click() }
        await menu('Edit'); await ann.page.locator('.editing').waitFor({ timeout: 5000 }); await menu('Don’t send'); seen.gone = Boolean(await until(async () => !await row.count(), 8000)); await wait(500); seen.editing = await ann.page.locator('.editing').count()
      } finally { ann.engine.line.set('good') }
      await wait(3000); return { there: !seen.gone ? null : seen.editing > 0, seen }
    },
  },
  B679: {
    words: 'Both admins give the role up at the same moment: nobody is left who can change anything in the group',
    async run({ ann, ben, cleo }, c) {
      const rooms = [], seen = {}; for (const n of [1, 2, 3, 4]) { const room = await c.together(ann.owner, [ben.owner, cleo.owner], `Both go ${n} ${Date.now() % 1000}`); await ask(ann, 'rooms.set_role', { room, user: ben.owner.user, admin: true }); rooms.push(room) }
      const admins = async (room) => ((await ask(cleo, 'rooms.info', { room })).people ?? []).filter((one) => one.admin).length
      await until(async () => (await Promise.all(rooms.map(admins))).every((many) => many === 2), 20_000); await wait(4500); seen.before = await Promise.all(rooms.map(admins))
      // Far from the server, each reads the list before the other one's is written.
      for (const one of [ann, ben]) one.engine.line.far = 700
      try { for (const room of rooms) await Promise.all([ann, ben].map((one) => ask(one, 'rooms.set_role', { room, user: one.owner.user, admin: false }))) } finally { for (const one of [ann, ben]) one.engine.line.far = 0 }
      await wait(14_000); seen.left = await Promise.all(rooms.map(admins)); return { there: seen.before.some((many) => many !== 2) ? null : seen.left.some((many) => !many), seen }
    },
  },
  B680: {
    words: 'Someone who was mentioned changes their name: the mention is no mention any more, and is gone when a slip is corrected',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], `New name ${Date.now() % 1000}`), stamp = Date.now() % 10_000, was = (await ask(ben, 'account.profile', {})).name ?? 'Ben', seen = {}
      const name = (name) => ask(ben, 'account.set_profile', { name }), known = async (name) => (await ask(ann, 'rooms.info', { room })).people?.find((one) => one.user_id === ben.owner.user)?.name === name
      try {
        await name('Quillon'); await until(() => known('Quillon'), 20_000); await ann.enter(room); await wait(700); const box = ann.page.getByLabel('Message', { exact: true }); await box.fill(`@Quillon look at ${stamp}`); await ann.page.keyboard.press('Escape'); await ann.page.getByRole('button', { name: 'Send', exact: true }).click()
        const row = ann.page.locator('.message', { hasText: `look at ${stamp}` }).last(); await row.locator('.mention').waitFor({ timeout: 15_000 }); await until(async () => (await ask(cleo, 'timeline.open', { room })).items?.some((one) => one.text?.includes(stamp)), 15_000)
        await name('Other Person'); await until(() => known('Other Person'), 20_000); await wait(1500); seen.mention = await row.locator('.mention').allInnerTexts()
        await row.locator('.bubble').click({ button: 'right' }); await ann.page.getByRole('menuitem', { name: 'Edit' }).click(); await wait(400); await box.fill(`@Quillon please look at ${stamp}`); await ann.page.keyboard.press('Escape').catch(() => {}); if (!await ann.page.locator('.editing').count()) { await row.locator('.bubble').click({ button: 'right' }); await ann.page.getByRole('menuitem', { name: 'Edit' }).click(); await wait(400); await box.fill(`@Quillon please look at ${stamp}`) }
        await ann.page.getByRole('button', { name: /^(Save|Send)/ }).first().click(); const changed = async () => (await ask(cleo, 'timeline.open', { room })).items?.find((one) => one.text === `@Quillon please look at ${stamp}`); seen.still = (await until(changed, 15_000))?.mentions?.includes(ben.owner.user)
      } finally { await name(was) }
      return { there: !seen.mention?.length || !seen.still, seen }
    },
  },
  B681: {
    words: '“Back” on a phone during a search leaves the app instead of the search',
    async run({ ben }) {
      const field = ben.page.getByLabel('Search chats and messages'), seen = {}; await ben.home(); await field.fill('ann'); await wait(500); seen.stays = await ben.page.evaluate(() => window.nacreBack()); await wait(300); seen.field = await field.inputValue(); seen.leaves = !await ben.page.evaluate(() => window.nacreBack()); await field.fill('')
      return { there: !seen.stays || seen.field !== '' || !seen.leaves, seen }
    },
  },
  B682: {
    words: 'In a video call the other one’s connection breaks: the whole page goes, and “Something went wrong” stands there',
    async run({ ann, cleo, second }, c) {
      const seen = { errors: [] }, hear = (error) => seen.errors.push(String(error.message ?? error).slice(0, 120)); ann.page.on('pageerror', hear)
      try {
        await ann.enter(second); await ann.button('Video call').first().click(); await cleo.button('Answer').first().click({ timeout: 30_000 }); seen.sees = Boolean(await until(async () => await ann.page.locator('section.call .tile video').count() > 1, 30_000)); await wait(1500)
        // The other one's app ends, and their seat stays without a picture.
        await cleo.page.goto('about:blank'); const back = wait(9000).then(() => cleo.reload()); await wait(8000); seen.stands = await ann.page.locator('section.call').count(); seen.problems = (await ann.look()).problems; await back
      } finally { ann.page.off('pageerror', hear); await ann.button('Leave the call').first().click({ timeout: 3000 }).catch(() => {}); await cleo.button('Leave the call').first().click({ timeout: 2000 }).catch(() => {}) }
      await wait(1500); seen.after = (await ann.look()).heading
      return { there: !seen.sees ? null : seen.errors.some((one) => /removeChild/.test(one)) || seen.after === 'broken' || seen.problems.length > 0, seen }
    },
  },
  B683: {
    words: '“Sign out” says nothing about half-written messages, and they’re lost',
    async run({ ben }, c) {
      // Somebody of their own: whoever is in the other tests can have something unsent in a chat from one of those.
      const ann = (c.people.nora ?? await c.add('nora', ['desktop'])).gadgets[0], pair = await c.together(ann.owner, [ben.owner])
      const seen = {}, { page } = ann; await ann.enter(pair); await page.getByLabel('Message', { exact: true }).fill('half a sentence'); await wait(300); await ann.home()
      const asks = async () => { await ann.button('Settings').last().click(); await page.locator('.settings .row', { hasText: 'Sign out' }).click(); const says = page.locator('dialog[open]').last(); await wait(1200); const text = await says.innerText(); await page.keyboard.press('Escape'); await wait(300); await ann.home(); return /hasn’t been sent yet/.test(text) }
      seen.asks = await asks(); await ann.enter(pair); await page.getByLabel('Message', { exact: true }).fill(''); await wait(900); await ann.home(); seen.quiet = !await asks()
      return { there: !seen.asks || !seen.quiet, seen }
    },
  },
  B684: {
    words: 'A voice message goes out at the moment when the app locks: it’s gone, and nobody says so',
    async run({ ann, pair }) {
      const seen = {}, code = '271828'; await settings(ann, 'App lock'); await ann.page.getByLabel('Passcode', { exact: true }).fill(code); await ann.page.getByLabel('Again').fill(code); await ann.button('Turn on').click(); await ann.button('Lock now').waitFor()
      try {
        await ann.enter(pair); await ann.button('Record a voice message').click(); await ann.page.locator('.recording').waitFor({ timeout: 20_000 }); await wait(2200)
        const engine = await tamper(ann, { 'timeline.send_file': { hold: true, error: { code: 'locked', message: 'Unlock the app first.' } } }); await ann.page.locator('.recording').getByRole('button', { name: /^Send/ }).click(); await until(() => engine.held(), 10_000)
        await ask(ann, 'app.lock'); await until(async () => (await ann.look()).heading === 'Locked.', 10_000); await engine.honest(); await wait(600); seen.locked = (await ann.look()).toasts.map((one) => one.text)
        await unlock(ann, code); seen.says = Boolean(await until(async () => (await ann.look()).toasts.some((one) => /voice message wasn’t sent/.test(one.text)), 15_000))
      } finally {
        if ((await ann.look()).heading === 'Locked.') await unlock(ann, code)
        await settings(ann, 'App lock'); await wait(700); await ann.button('Turn app lock off').click(); await ann.page.getByLabel('Your passcode').fill(code); await wait(700); await ann.button('Turn off').click(); await until(async () => !(await ask(ann, 'app.state')).has_passcode, 15_000); await wait(700)
      }
      return { there: !seen.says || seen.locked.length > 0, seen }
    },
  },
  B685: {
    words: 'Whoever writes on in the search waits for all that they wrote before, and a common word loads hundreds of messages of every chat',
    async run({ ann, ben, pair, group }) {
      const word = `zest${Date.now() % 100_000}`, seen = {}; for (let n = 0; n < 5; n++) { await ask(ben, 'timeline.send', { room: pair, text: `${word} ${2 * n}`, mentions: [] }); await wait(60); await ask(ann, 'timeline.send', { room: group, text: `${word} ${2 * n + 1}`, mentions: [] }); await wait(60) }
      const find = async (more) => (await ask(ann, 'timeline.search', { query: word, ...more })); await until(async () => (await find()).results?.length === 10, 20_000)
      let first, last
      // Both at once, and a few times: one that is ready before the next one comes has nobody to make room for.
      for (seen.tries = 0; seen.tries < 60 && first?.code !== 'newer_search'; seen.tries++) [first, last] = await ann.page.evaluate((query) => { const from = performance.now(); return Promise.all([1, 2].map(() => window.ear.run('timeline.search', { query, typed: true }).catch(({ code }) => ({ code })).then((said) => ({ ...said, ms: Math.round(performance.now() - from) })))) }, word)
      seen.ms = [first.ms, last.ms]; seen.first = first.code ?? first.results?.length; seen.last = last.results?.map((one) => Number(one.content.text.split(' ')[1])).join(' '); seen.at = last.results?.every((one, index, all) => !index || all[index - 1].at >= one.at)
      return { there: seen.first !== 'newer_search' || last.results?.length !== 10 || !seen.at, seen }
    },
  },
  B686: {
    words: 'Somebody is taken out of a group while the app reads a lot: from then on the whole app answers nothing any more',
    async run({ ann, ben, cleo }, c) {
      const seen = { tries: 0 }, room = await c.together(ann.owner, [ben.owner], 'In and out'); let stop = false
      const reads = Promise.all(Array.from({ length: 24 }, async () => { while (!stop) await Promise.race([ask(ann, 'rooms.members', { room }), wait(20_000)]) }))
      const soon = (command, args) => Promise.race([ask(ann, command, args), wait(20_000).then(() => 'no answer')])
      try { for (; seen.tries < 14 && !seen.silent; seen.tries++) for (const command of ['rooms.invite', 'rooms.remove']) { const said = await soon(command, { room, user: cleo.owner.user }); if (said === 'no answer') seen.silent = command; await wait(command === 'rooms.remove' ? 700 : 50) } } finally { stop = true }
      await reads; seen.answers = await soon('account.profile', {}) !== 'no answer'
      if (!seen.answers) await ann.crash()
      return { there: Boolean(seen.silent) || !seen.answers, seen }
    },
  },
  B687: {
    words: 'The file that holds the photos is damaged: the app doesn’t open any more, though every chat is still there',
    async run({ ann, pair }) {
      const seen = {}, word = `kept ${Date.now()}`, store = join(ann.engine.folder, readdirSync(ann.engine.folder).find((one) => existsSync(join(ann.engine.folder, one, 'store'))), 'store'), media = join(store, 'matrix-sdk-media.sqlite3')
      await ask(ann, 'timeline.send', { room: pair, text: word, mentions: [] }); await wait(2500); await ann.engine.kill()
      for (const end of ['-wal', '-shm']) rmSync(media + end, { force: true })
      writeFileSync(media, Buffer.alloc(40_000, 7)); await ann.engine.up(); await ann.reload()
      seen.opens = Boolean(await until(async () => (await ann.look()).heading === 'home', 25_000))
      if (seen.opens) { await ann.enter(pair); seen.message = Boolean(await until(async () => (await ann.messages()).some((one) => one.text === word), 15_000)) } else { await ann.engine.kill(); rmSync(media); await ann.engine.up(); await ann.reload() }
      return { there: !seen.opens || !seen.message, seen }
    },
  },
  B688: {
    words: 'The folder of the app can’t be written: only the logo stands there, and nothing says why',
    async run({ ann }) {
      const seen = {}; await ann.page.addInitScript(() => { const send = WebSocket.prototype.send; WebSocket.prototype.send = function (text) { const { id, command } = String(text).startsWith('{"id"') && localStorage.noFolder ? JSON.parse(text) : {}; if (command !== 'app.start') return send.call(this, text); setTimeout(() => this.dispatchEvent(new MessageEvent('message', { data: JSON.stringify({ id, error: { code: 'storage', message: 'Nacre isn’t allowed to write in its folder.' } }) })), 50) } })
      await ann.page.evaluate(() => { localStorage.noFolder = 1 }); await ann.reload()
      try { seen.says = Boolean(await until(async () => /isn’t allowed to write/.test(await ann.page.locator('main').innerText()) && await ann.button('Try again').count(), 6000)); await wait(5500); seen.stays = await ann.button('Try again').count() > 0 } finally { await ann.page.evaluate(() => { delete localStorage.noFolder }) }
      seen.opens = Boolean(await until(async () => (await ann.look()).heading === 'home', 15_000))
      return { there: !seen.says || !seen.stays || !seen.opens, seen }
    },
  },
  B689: {
    words: 'Two people who can’t be added stand in the way of a new group, and it only says so of one',
    async run({ ann }) {
      const people = ['nobody-one', 'nobody-two'].map((name) => ann.owner.user.replace(/^@[^:]+/, `@${name}`)), said = await ask(ann, 'rooms.start_group', { name: 'Not yet', people })
      return { there: !people.every((one) => said.error?.includes(one)), seen: said }
    },
  },
  B690: {
    words: 'The connection is back before the search for people has given up: it says that it starts again, and doesn’t',
    async run({ ann }) {
      const seen = {}; await ann.home(); await ann.button('New chat').first().click()
      try {
        await tamper(ann, { 'people.search': { error: { code: 'offline', message: 'No connection.' } } }); await ann.page.getByLabel('Find people').fill('cleo'); seen.lost = Boolean(await until(async () => /No connection/.test(await ann.page.locator('dialog[open]').last().innerText()), 8000))
        await ann.page.evaluate(() => window.tampered.back()); seen.again = Boolean(await until(async () => !/No connection/.test(await ann.page.locator('dialog[open]').last().innerText()), 9000))
      } finally { await ann.page.keyboard.press('Escape'); await ann.home() }
      return { there: !seen.lost ? null : !seen.again, seen }
    },
  },
  B691: {
    words: 'A large photo becomes the profile picture for seconds, and meanwhile a second one can be picked',
    async run({ ann }) {
      const seen = {}; await settings(ann); await ann.page.locator('.profile-row').click(); await wait(800); await ann.page.evaluate(() => { const real = window.createImageBitmap; window.quickAgain = () => { window.createImageBitmap = real }; window.createImageBitmap = async (...all) => { await new Promise((done) => setTimeout(done, 3000)); return real(...all) } })
      const pixel = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==', 'base64'), change = ann.button('Change your picture')
      try { await ann.page.locator('.details-head input[type=file]').setInputFiles({ name: 'one.png', mimeType: 'image/png', buffer: pixel }); await wait(900); seen.busy = await change.isDisabled() || await change.getAttribute('aria-busy') === 'true'; seen.free = Boolean(await until(async () => await change.isEnabled() && await change.getAttribute('aria-busy') !== 'true', 25_000)) } finally { await ann.page.evaluate(() => window.quickAgain()); await ask(ann, 'account.set_profile', { picture: '' }); await ann.home() }
      return { there: !seen.busy || !seen.free, seen }
    },
  },
  B692: {
    words: 'A message that waited for a connection goes out, and whatever arrived meanwhile counts as read without having been seen',
    async run({ ann, ben, pair, second }) {
      const seen = {}, unread = async () => (await ann.rooms()).find((one) => one.id === pair)?.unread; await ann.enter(pair); await wait(1500); const words = `late ${Date.now()}`
      ann.engine.line.set('cut'); try { await ann.field.fill(words); await ann.page.keyboard.press('Enter'); await wait(400); await ann.enter(second); for (const text of ['one', 'two', 'three']) await ask(ben, 'timeline.send', { room: pair, text: `${text} meanwhile`, mentions: [] }); await wait(12_000) } finally { ann.engine.line.set('good') }
      await ben.enter(pair); seen.came = Boolean(await until(async () => (await ben.messages()).some((one) => one.text === words), 60_000)); await until(async () => await unread() === 3, 20_000); await wait(1500); seen.unread = await unread(); await ben.home()
      await ann.enter(pair); await wait(1500); seen.after = await until(async () => await unread() === 0, 15_000) ? 0 : await unread()
      // With the chat open it's all in front of them.
      ann.engine.line.set('cut'); try { await ann.field.fill(`${words} again`); await ann.page.keyboard.press('Enter'); await wait(400); await ask(ben, 'timeline.send', { room: pair, text: 'four meanwhile', mentions: [] }); await wait(12_000) } finally { ann.engine.line.set('good') }
      await until(async () => (await ann.messages()).some((one) => /four meanwhile/.test(one.text)), 60_000); await wait(2500); await until(async () => !await unread(), 15_000); seen.open = await unread()
      return { there: !seen.came ? null : seen.unread !== 3 || seen.after !== 0 || seen.open !== 0, seen }
    },
  },
  B693: {
    words: 'A message is passed on to a chat with new ones, and they count as read although nobody opened it',
    async run({ ann, cleo, pair, second }) {
      const seen = {}, unread = async () => (await ann.rooms()).find((one) => one.id === second)?.unread; await ann.enter(second); await wait(1200); await ann.enter(pair)
      for (const text of ['a', 'b']) await ask(cleo, 'timeline.send', { room: second, text, mentions: [] }); await until(async () => await unread() === 2, 20_000); seen.before = await unread()
      await ask(ann, 'timeline.open', { room: second }); seen.sent = await ask(ann, 'timeline.send', { room: second, text: 'passed on', mentions: [], forwarded: true }); await wait(4000); seen.unread = await unread(); await ann.reload()
      return { there: seen.unread !== 2, seen }
    },
  },
  B694: {
    words: 'Read without a connection and opened again: the chat stands far up at “New”, as if nothing had been read',
    async run({ ann, ben, pair, second }) {
      const seen = {}; await ann.enter(pair); await wait(1000); await ann.enter(second); for (let n = 0; n < 6; n++) await ask(ben, 'timeline.send', { room: pair, text: `offline ${n}`, mentions: [] }); await until(async () => (await ann.rooms()).find((one) => one.id === pair)?.unread === 6, 20_000)
      ann.engine.line.set('cut')
      try { await ann.enter(pair); await wait(2500); await ann.enter(second); await wait(1200); seen.list = (await ann.rooms()).find((one) => one.id === pair)?.unread; seen.opened = (await ask(ann, 'timeline.open', { room: pair })).unread } finally { ann.engine.line.set('good'); await ann.reload() }
      return { there: seen.opened !== 0, seen }
    },
  },
  B695: {
    words: 'Somebody calls on the phone and takes the call on the laptop: it rings again there, and a missed call stands in the chat',
    async run({ ben }, c) {
      const { lena, first, away } = await twoDevices(c), room = await c.together(lena, [ben.owner]), seen = {}; await ben.home(); await away.home(); await first.enter(room)
      const engine = await tamper(away, { 'calls.ring': { hold: true, ok: { ring: null } } }); await first.button('Voice call').first().click()
      try { await ben.page.getByTestId('incoming').waitFor({ timeout: 20_000 }); await until(() => away.enter(room), 20_000); await away.page.getByRole('button', { name: /^Join/ }).first().click({ timeout: 20_000 }); await wait(8000); seen.rings = await engine.held() } finally { await engine.honest(); for (const g of [away, first]) await g.button('Leave the call').first().click({ timeout: 3000 }).catch(() => {}); await wait(1500) }
      return { there: seen.rings > 0, seen }
    },
  },
  B696: {
    words: 'A clock that is days behind is put right, and the open chat keeps the wrong day',
    async run({ ann, ben }, c) {
      // A chat of its own: in a long one, the line with the day isn't among what's drawn.
      const seen = {}, room = await c.together(ben.owner, [ann.owner], `Which day ${Date.now() % 1000}`); await ask(ben, 'timeline.open', { room }); await ask(ben, 'timeline.send', { room, text: 'what day is it', mentions: [] }); await wait(1500); const last = async () => ann.page.locator('.day').last().innerText()
      ann.engine.clock(-3 * 86_400); try { await ann.crash(); await ann.enter(room); await wait(3000); seen.wrong = await last() } finally { ann.engine.clock(0) }
      seen.right = Boolean(await until(async () => /today/i.test(await last()), 25_000)); if (!seen.right) seen.now = await last(); await ann.crash()
      return { there: !seen.right, seen }
    },
  },
  B697: {
    words: 'In another time zone whatever somebody is filling in goes away',
    async run({ ann, pair }) {
      const seen = {}, cdp = await ann.page.context().newCDPSession(ann.page); await ann.enter(pair); const time = () => ann.page.locator('.message time').last().innerText()
      try {
        seen.before = await time(); await settings(ann, 'Account'); await cdp.send('Emulation.setTimezoneOverride', { timezoneId: 'America/New_York' }); await wait(6500); seen.stays = await ann.page.locator('dialog[open]').count() > 0
        await ann.page.keyboard.press('Escape'); await ann.home(); await ann.enter(pair); await cdp.send('Emulation.setTimezoneOverride', { timezoneId: 'Asia/Tokyo' }); const there = await time(); seen.anew = Boolean(await until(async () => await time() !== there, 8000))
      } finally { await cdp.send('Emulation.setTimezoneOverride', { timezoneId: '' }); await wait(5500); await cdp.detach() }
      return { there: !seen.stays || !seen.anew, seen }
    },
  },
  B698: {
    words: 'Signs that nobody can see go out as an empty message, and count as a name',
    async run({ ann, pair }) {
      const seen = { sent: await ask(ann, 'timeline.send', { room: pair, text: '\u200b\u2800', mentions: [] }), named: await ask(ann, 'account.set_profile', { name: '\u3164' }) }
      await ann.enter(pair); await wait(1500); const last = async () => (await ann.messages()).at(-1)?.event, before = await last(); await ann.field.fill('\u2060'); await ann.page.keyboard.press('Enter'); await wait(1500); seen.more = await last() !== before; await ann.field.fill('')
      return { there: seen.sent.code !== 'bad_request' || seen.named.code !== 'bad_request' || seen.more, seen }
    },
  },
  B699: {
    words: 'The clock of the device is put right during a call, and the call is an hour old at once',
    async run({ ann, cleo, second }) {
      const seen = {}; await cleo.home(); await ann.enter(second); await ann.button('Voice call').first().click(); await cleo.button('Answer').first().click({ timeout: 30_000 }); const clock = async () => /\b(?:\d+:)?\d+:\d\d\b/.exec(await ann.page.locator('section.call').innerText())?.[0]
      try {
        seen.runs = Boolean(await until(async () => await clock(), 30_000)); await ann.page.evaluate(() => { const real = Date.now; window.rightAgain = () => { Date.now = real }; Date.now = () => real() + 3_600_000 }); await wait(2500); seen.reads = await clock()
      } finally { await ann.page.evaluate(() => window.rightAgain?.()); for (const g of [ann, cleo]) await g.button('Leave the call').first().click({ timeout: 3000 }).catch(() => {}); await wait(1500) }
      return { there: !seen.runs ? null : !/^\d+:\d\d$/.test(seen.reads ?? ''), seen }
    },
  },
  B700: {
    words: 'A message is changed twice without a connection: the chat stays with the first change, and the list of chats shows none',
    async run({ ann, ben, pair }) {
      const seen = {}, mark = `${Date.now() % 100_000}`; await ann.enter(pair); await ask(ann, 'timeline.send', { room: pair, text: `at five ${mark}`, mentions: [] }); const mine = () => ann.messages().then((all) => all.findLast((one) => one.text.includes(mark))); await until(async () => (await mine())?.event, 15_000); const { event } = await mine()
      const inList = async () => (await ann.rooms()).find((one) => one.id === pair)?.preview?.content.text
      ann.engine.line.set('cut')
      try {
        for (const text of ['six', 'seven']) { await ask(ann, 'timeline.edit', { room: pair, event, text: `at ${text} ${mark}`, mentions: [] }); await wait(1200) }
        seen.chat = (await mine()).text; seen.list = await inList(); await ann.crash(); await ann.enter(pair); await until(async () => mine(), 15_000); await wait(1500); seen.again = (await mine())?.text
      } finally { ann.engine.line.set('good') }
      await ben.enter(pair); seen.there = Boolean(await until(async () => (await ben.messages()).some((one) => one.text === `at seven ${mark}`), 60_000)); await wait(1500); seen.end = (await mine())?.text; await ben.home()
      return { there: !seen.there ? null : [seen.chat, seen.list, seen.again, seen.end].some((one) => one !== `at seven ${mark}`), seen }
    },
  },
  B701: {
    words: 'A message can’t be sent, and the app is closed before that comes to light: the list of chats says nothing of it',
    async run({ ann, ben }, c) {
      const seen = {}, room = await c.together(ann.owner, [ben.owner], 'Not any more'), row = async () => (await ben.rooms())?.find((one) => one.id === room)?.preview; await ask(ann, 'timeline.send', { room, text: 'before', mentions: [] }); await until(async () => (await row())?.content.text === 'before', 20_000)
      await ben.enter(room); ben.engine.line.set('cut'); try { await ben.field.fill('too late'); await ben.field.press('Enter'); await wait(1000); await ask(ann, 'rooms.remove', { room, user: ben.owner.user }); await ben.crash() } finally { ben.engine.line.set('good') }
      seen.failed = Boolean(await until(async () => (await row())?.state === 'failed', 45_000)); await wait(1500); await ben.crash(); const now = await until(row, 30_000); seen.after = [now?.state, now?.content.text]
      return { there: !seen.failed || seen.after[0] !== 'failed', seen }
    },
  },
  B702: {
    words: 'A message is changed while it’s being sent on a slow line: its first words are back as soon as it’s through',
    async run({ ann, ben, pair }) {
      const seen = { was: [] }, mark = `${Date.now() % 100_000}`; await ann.enter(pair); await wait(800); const mine = () => ann.messages().then((all) => all.findLast((one) => one.text.includes(mark)))
      ann.engine.line.far = 2500
      try {
        await ann.field.fill(`at fvie ${mark}`); await ann.page.keyboard.press('Enter'); await until(mine, 5000); const { transaction } = (await ask(ann, 'timeline.open', { room: pair })).items?.findLast((one) => one.text?.includes(mark)) ?? {}; seen.waits = Boolean(transaction)
        await ask(ann, 'timeline.edit', { room: pair, transaction, text: `at five ${mark}`, mentions: [] }); await until(async () => (await mine())?.text.startsWith('at five'), 5000)
        for (const end = Date.now() + 22_000; Date.now() < end; await wait(150)) { const { text = 'nothing' } = (await mine()) ?? {}; if (seen.was.at(-1) !== text) seen.was.push(text) }
      } finally { ann.engine.line.far = 0 }
      await ben.enter(pair); seen.there = Boolean(await until(async () => (await ben.messages()).some((one) => one.text === `at five ${mark}`), 30_000)); await ben.home()
      return { there: !seen.there || !seen.waits ? null : seen.was.length !== 1, seen }
    },
  },
  B703: {
    words: 'Files go out in the background, and others are picked meanwhile: when the first ones are through, the new ones and their words are gone',
    async run({ ann, ben }, c) {
      const seen = {}, { page } = ann, room = await c.together(ann.owner, [ben.owner], `Two lots ${Date.now() % 1000}`), tag = `w${Date.now() % 10_000}`; await ann.enter(room)
      const figures = () => page.locator('.file-previews figure').count()
      const engine = await tamper(ann, { 'timeline.send_file': { hold: true } })
      await page.getByTestId('files').setInputFiles([file(c, 'photo', `${tag}a`), file(c, 'photo', `${tag}b`)]); await page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click(); await until(async () => await engine.held() > 0, 8000)
      await page.keyboard.press('Escape'); await until(async () => !await page.getByLabel('Caption').count(), 3000); seen.hidden = !await page.getByLabel('Caption').count()
      await page.getByTestId('files').setInputFiles([file(c, 'photo', `${tag}c`)]); await page.getByLabel('Caption').fill('from the pier'); await engine.honest();
      await until(async () => await ann.page.locator('.message img').count() >= 2, 30_000); await wait(2500)
      seen.stays = await figures(); seen.caption = await page.getByLabel('Caption').inputValue({ timeout: 1000 }).catch(() => null)
      await ann.reload(); return { there: !seen.hidden ? null : !seen.stays || seen.caption !== 'from the pier', seen }
    },
  },
  B704: {
    words: '“Leave group” on a line that hangs says that it failed, and later the group goes anyway, with all its messages',
    async run({ ann, ben, cleo }, c) {
      const seen = {}, { line } = ben.engine, room = await c.together(ann.owner, [ben.owner, cleo.owner], `Goes later ${Date.now() % 1000}`); for (const g of [ann, ben]) await ask(g, 'timeline.open', { room }); await ask(ann, 'timeline.send', { room, text: 'Who stays?', mentions: [] }); await ben.enter(room); await wait(2000)
      line.refuse = /\/rooms\/[^/]+\/leave/
      try {
        await ben.button('Chat details').first().click(); await ben.page.locator('.details .row', { hasText: 'Leave group' }).click(); await ben.page.getByRole('dialog').getByRole('button', { name: 'Leave', exact: true }).click()
        seen.said = await until(async () => (await ben.look()).toasts.map((one) => one.text).find((text) => /connection|reach|no longer/.test(text)), 75_000)
        await wait(500); seen.open = (await ben.look()).title
      } finally { line.refuse = null }
      seen.goes = Boolean(await until(async () => !(await ben.rooms()).some((one) => one.id === room), 90_000)); await ben.home()
      return { there: !/^You leave/.test(seen.said || '') || !seen.goes, seen }
    },
  },
  B705: {
    words: 'A group is opened for the first time without a connection: it says that fewer people are in it, and that stays so when the line is back',
    async run({ ann, ben, cleo }, c) {
      const seen = {}, room = await c.together(ann.owner, [ben.owner, cleo.owner], `All of us ${Date.now() % 1000}`); await wait(3000)
      const [g] = (await c.add('petra', ['phone'])).gadgets, { line } = g.engine; line.refuse = /\/members/
      try {
        await ask(ann, 'rooms.invite', { room, user: g.owner.user }); await until(async () => (await g.rooms()).some((one) => one.id === room), 20_000); await ask(g, 'rooms.accept', { room }); await wait(3000)
        await g.enter(room); await wait(2500); const info = await ask(g, 'rooms.info', { room }); seen.complete = info.complete; seen.known = info.people?.length; seen.head = await g.page.locator('.conversation-title').innerText()
      } finally { line.refuse = null }
      seen.then = Boolean(await until(async () => (await ask(g, 'rooms.info', { room })).people?.length === 4, 20_000)); await wait(1500); seen.after = await g.page.locator('.conversation-title').innerText()
      return { there: seen.known === 4 && seen.complete ? null : !/4 people/.test(seen.head) || !/4 people/.test(seen.after), seen }
    },
  },
  B706: {
    words: 'Adding people to a group goes one at a time: the window closes after each one, and who is pressed meanwhile is ignored',
    async run({ ann, ben }, c) {
      const seen = {}, { page } = ann, two = []; for (const who of ['vik', 'petra']) two.push((await c.add(who, ['phone'])).gadgets[0].owner.user)
      for (const user of two) await ask(ann, 'rooms.start_chat', { user })
      const room = await c.together(ann.owner, [ben.owner], `Grows ${Date.now() % 1000}`); await ann.enter(room); await ann.button('Chat details').first().click(); await page.locator('.details .row', { hasText: 'Add people' }).click()
      const rows = page.locator('.dialog .person'); await until(async () => (await rows.count()) >= 2, 10_000); for (const user of two) await rows.filter({ hasText: user }).click({ timeout: 4000 }).catch(() => {})
      seen.came = Boolean(await until(async () => { const { people = [] } = await ask(ann, 'rooms.info', { room }); return two.every((user) => people.some((one) => one.user_id === user)) }, 15_000)); seen.open = await page.locator('.dialog').count(); await ann.home()
      return { there: !seen.came, seen }
    },
  },
  B707: {
    words: '“@name” does nothing for somebody who hasn’t accepted the group yet',
    async run({ ann, ben }, c) {
      const seen = {}, { room } = await ask(ann, 'rooms.start_group', { name: `Tents ${Date.now() % 1000}`, people: [ben.owner.user] }); if (!room) return { there: null, seen: 'no group' }
      await ann.enter(room); await wait(1500); const name = (await ask(ann, 'rooms.info', { room })).people.find((one) => !one.me)?.name; await ann.field.fill(`@${name} `); await ann.field.pressSequentially('can you bring the tent?'); await ann.page.keyboard.press('Enter')
      const mine = await until(async () => (await ask(ann, 'timeline.open', { room })).items?.find((one) => one.event && /bring the tent/.test(one.text ?? '')), 15_000); seen.mentions = mine?.mentions
      return { there: !mine ? null : !seen.mentions?.includes(ben.owner.user), seen }
    },
  },
  B708: {
    words: 'Two admins at the same moment: one takes somebody out, the other makes them an admin, and they count as admin of a group they aren’t in',
    async run({ ann, ben, cleo }, c) {
      const seen = {}, room = await c.together(ann.owner, [ben.owner, cleo.owner], `Two heads ${Date.now() % 1000}`); await ask(ann, 'rooms.remove', { room, user: cleo.owner.user }); await wait(1500)
      seen.said = await ask(ann, 'rooms.set_role', { room, user: cleo.owner.user, admin: true }).then((said) => said.code ?? 'done'); seen.other = await ask(ann, 'rooms.set_role', { room, user: ben.owner.user, admin: true }).then((said) => said.code ?? 'done')
      return { there: seen.said !== 'not_here' || seen.other !== 'done', seen }
    },
  },
  B709: {
    words: 'A sound that this device can’t play: the button stays on “Pause”, and the app doesn’t lock itself meanwhile',
    async run({ ann, ben, pair }) {
      const seen = {}, name = `odd${Date.now() % 10_000}.mp3`; await ask(ben, 'timeline.open', { room: pair }); await ask(ben, 'timeline.send_file', { room: pair, name, mime: 'audio/mpeg', data: Buffer.alloc(9000, 6).toString('base64') })
      await ann.enter(pair); const play = ann.page.getByRole('button', { name: `Play ${name}` }); if (!await until(() => play.count(), 20_000)) return { there: null, seen: 'it didn’t come' }
      await ann.page.evaluate(() => { window.sounds = []; const { Audio } = window; window.Audio = function (...args) { const one = new Audio(...args); window.sounds.push(one); return one } })
      await play.click(); seen.said = Boolean(await until(async () => (await ann.look()).toasts.some((one) => /can’t play/.test(one.text)), 10_000)); await wait(800)
      seen.pause = await ann.page.locator('.sound button[aria-label=Pause]').count(); seen.goesOn = await ann.page.evaluate(() => window.sounds.some((one) => !one.paused))
      return { there: !seen.said ? null : seen.pause > 0 || seen.goesOn, seen }
    },
  },
  B710: {
    words: 'Space while a film plays opens the window for saving it, and the film goes on; a film without a small picture pulses for ever; a photo can’t be enlarged with the keyboard',
    async run({ ann, ben }, c) {
      const seen = {}, { page } = ann, room = await c.together(ann.owner, [ben.owner], `Films ${Date.now() % 1000}`); await ben.enter(room); await ben.page.getByTestId('files').setInputFiles(file(c, 'video', 'space')); await ben.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click()
      await ann.enter(room); const film = page.locator('.picture-button[aria-label^="Open video"]'); if (!await until(() => film.count(), 40_000)) return { there: null, seen: 'it didn’t come' }
      await film.last().click(); await until(() => page.locator('.viewer video').count(), 10_000); await wait(700); seen.focus = await page.evaluate(() => document.activeElement?.tagName); await page.keyboard.press('Escape'); await wait(400)
      await ask(ben, 'timeline.send_file', { room, name: 'old.avi', mime: 'video/x-msvideo', data: Buffer.alloc(40_000, 7).toString('base64') }); await until(async () => await film.count() === 2, 20_000); await wait(3000); seen.pulses = await film.last().locator('.picture-wait').count(); seen.words = await film.last().innerText()
      await ben.page.getByTestId('files').setInputFiles({ name: 'long.png', mimeType: 'image/png', buffer: await ben.page.screenshot() }); await ben.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click(); const photo = page.locator('.picture-button[aria-label^="Open photo"] img'); await until(() => photo.count(), 20_000)
      await page.setViewportSize?.({ width: 700, height: 420 }).catch(() => {}); await photo.last().click(); await page.locator('.viewer-stage img').waitFor(); await wait(600); await page.keyboard.press('Enter'); await wait(300); seen.large = await page.locator('.viewer-stage').getAttribute('data-large'); seen.stays = await page.locator('.viewer').count(); await page.keyboard.press('Escape'); await page.setViewportSize(ann.size); await ann.home()
      return { there: seen.focus !== 'VIDEO' || seen.pulses > 0 || !/^Video, /.test(seen.words) || !seen.stays, seen }
    },
  },
  B711: {
    words: 'A large picture that moves stays an empty box in the chat, also after somebody has looked at it',
    async run({ ann, ben, pair }) {
      const seen = {}, { page } = ann, gif = Buffer.from('R0lGODlhAQABAIAAAAUEBAAAACwAAAAAAQABAAACAkQBADs=', 'base64'), name = `waves${Date.now() % 10_000}.gif`
      await ask(ben, 'timeline.open', { room: pair }); await ask(ben, 'timeline.send_file', { room: pair, name, mime: 'image/gif', data: Buffer.concat([gif, Buffer.alloc(3_000_000)]).toString('base64'), width: 320, height: 200 })
      await ann.enter(pair); const box = page.locator('.picture-button[aria-label^="Open photo"]').last(); if (!await until(async () => /^Photo, /.test(await box.innerText().catch(() => '')), 30_000)) return { there: null, seen: { text: await box.innerText().catch(() => null) } }
      await box.click(); await page.locator('.viewer img').waitFor({ timeout: 20_000 }); await wait(500); await page.keyboard.press('Escape'); await wait(500); seen.shows = Boolean(await until(() => box.locator('img').count(), 10_000))
      return { there: !seen.shows, seen }
    },
  },
  B712: {
    words: 'Saving a file never says that it’s done; a file that the server deleted long ago is said to come “when you open it” while there’s no connection',
    async run({ ann, ben, pair }) {
      const seen = {}, { page } = ann, name = `list${Date.now() % 10_000}.bin`; await ask(ben, 'timeline.open', { room: pair }); await ask(ben, 'timeline.send_file', { room: pair, name, mime: 'application/octet-stream', data: Buffer.alloc(3000, 5).toString('base64') })
      await ann.enter(pair); const row = page.locator('.file', { hasText: name }); if (!await until(() => row.count(), 20_000)) return { there: null, seen: 'it didn’t come' }
      await row.click(); seen.said = Boolean(await until(async () => (await ann.look()).toasts.some((one) => /^Saved/.test(one.text)), 8000))
      const online = await ask(ann, 'account.server_keeps'); ann.engine.line.set('cut'); await wait(300); try { const offline = await ask(ann, 'account.server_keeps'); seen.days = [online.days, offline.days] } finally { ann.engine.line.set('good') }
      return { there: !seen.said || seen.days[0] !== seen.days[1], seen }
    },
  },
  B713: {
    words: 'A group call that others are in is announced as missed after 45 seconds, and “Answer” says that it’s over when the one who called has left',
    async run({ ann, ben, cleo }, c) {
      const seen = {}, room = await c.together(ann.owner, [ben.owner, cleo.owner], `Goes on ${Date.now() % 1000}`), end = async () => { for (const g of [ann, ben, cleo]) if ((await g.look()).call) await g.button('Leave the call').first().click().catch(() => {}); await wait(2500) }
      try {
        await ann.enter(room); await ann.button('Voice call').first().click(); if (!await until(async () => (await ben.look()).incoming && (await cleo.look()).incoming, 25_000)) return { there: null, seen: 'it didn’t ring' }
        await cleo.button('Answer').click(); await until(async () => (await cleo.look()).call === 'on', 20_000)
        await until(async () => { const said = (await ben.look()).toasts.map((one) => one.text).find((text) => /call/i.test(text)); if (said) seen.said = said; return said }, 55_000, 100); await end()
        const vik = (await c.add('vik', ['desktop'])).gadgets[0], other = (await ask(vik, 'rooms.start_chat', { user: ben.owner.user })).room; await until(async () => (await ben.rooms()).some((one) => one.id === other), 15_000); await ask(ben, 'rooms.accept', { room: other }); await wait(1500)
        await vik.enter(other); await vik.button('Voice call').first().click(); await until(async () => (await ben.look()).incoming, 25_000); await wait(900); await ben.button('Answer').click(); await until(async () => (await ben.look()).call === 'on', 20_000)
        await ann.enter(room); await ann.button('Voice call').first().click(); await until(async () => (await cleo.look()).incoming && (await ben.look()).incoming, 25_000); await cleo.button('Answer').click(); await until(async () => (await cleo.look()).call === 'on', 20_000); await wait(1500)
        await ann.button('Leave the call').first().click(); await wait(3000); await ben.button('Answer').click(); await wait(2500); seen.toasts = (await ben.look()).toasts.map((one) => one.text); await wait(3000); seen.with = await ben.page.locator('.call-head b').first().textContent({ timeout: 2000 }).catch(() => null)
        await vik.button('Leave the call').first().click().catch(() => {})
        return { there: !/goes on/.test(seen.said || '') || !/^Goes on/.test(seen.with || ''), seen }
      } finally { await end() }
    },
  },
  B714: {
    words: 'In a call the small pictures lie over a shared screen, and the small window shows a face instead of the screen',
    async run({ ann, cleo }, c) {
      const seen = {}, room = await c.together(ann.owner, [cleo.owner], 'One screen'); await cleo.app.evaluate(({ session, desktopCapturer }) => session.defaultSession.setDisplayMediaRequestHandler((_, done) => desktopCapturer.getSources({ types: ['screen'] }).then(([screen]) => done({ video: screen }))))
      try {
        await ann.enter(room); await cleo.enter(room); await ann.button('Voice call').first().click(); if (!await until(async () => (await cleo.look()).incoming, 20_000)) return { there: null, seen: 'it didn’t ring' }
        await wait(900); await cleo.button('Answer').click(); await until(async () => (await cleo.look()).call === 'on', 20_000); await cleo.button('Share your screen').click(); if (!await until(() => ann.page.evaluate(() => document.querySelector('.tile.large video.contain')?.videoWidth), 25_000)) return { there: null, seen: 'the screen didn’t come' }
        await wait(800); seen.over = await ann.page.evaluate(() => { const large = document.querySelector('.tile.large').getBoundingClientRect(); return [...document.querySelectorAll('.call-strip .tile')].filter((one) => { const box = one.getBoundingClientRect(); return box.width && box.top < large.bottom - 1 && box.left < large.right && box.right > large.left }).length })
        seen.high = await ann.page.evaluate(() => document.querySelector('.tile.large').getBoundingClientRect().height / innerHeight)
        await ann.button('Make the call small').click(); await wait(1200); seen.small = await ann.page.evaluate(() => { const video = document.querySelector('.small-call video'); return video ? [video.videoWidth, video.className.trim()] : null })
        return { there: seen.over > 0 || seen.high < 0.4 || seen.small?.[1] !== 'contain', seen }
      } finally { for (const g of [ann, cleo]) if ((await g.look()).call) await g.button('Leave the call').first().click().catch(() => {}) }
    },
  },
  B715: {
    words: 'Somebody comes into a group while the others write: one of the first messages isn’t there at all, and nothing says so',
    async run({ ann, ben, cleo }, c) {
      const seen = { groups: 0, lost: [] }
      for (let turn = 0; turn < Number(process.env.TURNS ?? 8); turn++) {
        const { room } = await ask(ann, 'rooms.start_group', { name: `Lively ${turn} ${Date.now() % 1000}`, people: [ben.owner.user, cleo.owner.user] }); if (!room) continue
        await until(async () => (await cleo.rooms()).some((one) => one.id === room) && (await ben.rooms()).some((one) => one.id === room), 15_000); await ask(cleo, 'rooms.accept', { room }); await wait(1500)
        let writes = true
        const write = async (g) => { for (let n = 0; writes; n++) { await ask(g, 'timeline.send', { room, text: `${g.name} ${n}`, mentions: [] }); await wait(120) } }, both = [write(ann), write(cleo)]
        await wait(700); await ask(ben, 'rooms.accept', { room }); if (turn % 2) await ben.enter(room).catch(() => {}); await wait(3000); writes = false; await Promise.all(both); await wait(4000)
        const all = async (g) => { await ask(g, 'timeline.open', { room }); for (let time = 0; time < 12; time++) if ((await ask(g, 'timeline.older', { room })).at_start) break; await wait(1500); return (await ask(g, 'timeline.open', { room })).items ?? [] }, theirs = await all(ann), his = await all(ben)
        const joined = theirs.findLast((one) => one.kind === 'membership' && one.person === ben.owner.user && ['Joined', 'InvitationAccepted'].includes(one.change)); if (!joined) continue
        seen.groups++; const known = new Set(his.map((one) => one.event)); for (const one of theirs) if (one.event && one.kind === 'message' && one.at > joined.at && !known.has(one.event)) seen.lost.push([turn, one.at - joined.at, one.text])
        if (seen.lost.length) { seen.room = room; seen.his = his.map((one) => [one.kind, one.change ?? one.text, one.at - joined.at]); await wait(20_000); const later = new Set((await all(ben)).map((one) => one.event)); seen.still = theirs.filter((one) => one.event && one.kind === 'message' && one.at > joined.at && !later.has(one.event)).length; break }
        await ben.home()
      }
      return { there: seen.groups < 4 ? null : seen.lost.length > 0, seen }
    },
  },
  B716: {
    words: 'A message disappears while its writer changes it: the box empties without a word, and what they type on goes out as a new message',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Gone in hand ${Date.now() % 1000}`), seen = {}; await ann.enter(room); await ask(ann, 'rooms.change', { room, disappearing: 30 }); if (!await until(async () => ann.page.locator('.disappears').count(), 15_000)) return { there: null, seen: 'no timer' }
      await ask(ann, 'timeline.send', { room, text: 'We meet at the old place', mentions: [] }); await wait(2500); await ann.menu((await ann.messages()).find((one) => /old place/.test(one.text)).event, 'Edit'); await ann.page.locator('.editing').waitFor(); await ann.page.keyboard.press('End')
      let typed = 0; while (await ann.page.locator('.editing').count() && typed < 400) { await ann.page.keyboard.type(' x'); typed++; await wait(90) }
      await ann.page.keyboard.type('station', { delay: 60 }); await ann.page.keyboard.press('Enter'); await wait(1500)
      seen.said = (await ann.look()).toasts.map((one) => one.text); seen.sent = (await ann.messages()).map((one) => one.text); seen.box = await ann.page.getByRole('textbox', { name: 'Message' }).inputValue(); seen.typed = typed
      await wait(1500); await ann.page.getByRole('textbox', { name: 'Message' }).fill('A new one'); await ann.page.keyboard.press('Enter'); await wait(1500); seen.goes = (await ann.messages()).some((one) => one.text === 'A new one')
      return { there: typed > 390 ? null : seen.sent.some((one) => /station/.test(one)) || !seen.said.some((one) => /changing isn’t here/.test(one)) || !seen.goes, seen }
    },
  },
  B717: {
    words: 'The message that somebody answers disappears while they write, and their answer goes out as if it answered nothing, without a word',
    async run({ ann, ben }, c) {
      const room = await c.together(ben.owner, [ann.owner], `Asked twice ${Date.now() % 1000}`), seen = {}; await ann.enter(room); await ask(ben, 'timeline.open', { room }); await ask(ben, 'rooms.change', { room, disappearing: 30 }); if (!await until(async () => ann.page.locator('.disappears').count(), 15_000)) return { there: null, seen: 'no timer' }
      await ask(ben, 'timeline.send', { room, text: 'Shall I sell the car?', mentions: [] }); await until(async () => (await ann.messages()).some((one) => /sell the car/.test(one.text)), 15_000); await ann.menu((await ann.messages()).find((one) => /sell the car/.test(one.text)).event, 'Reply'); await ann.page.locator('.editing').waitFor(); await ann.page.keyboard.type('Yes, do it')
      if (!await until(async () => !await ann.page.locator('.editing').count(), 45_000, 100)) return { there: null, seen: 'it stayed' }
      seen.said = (await ann.look()).toasts.map((one) => one.text); seen.box = await ann.page.getByRole('textbox', { name: 'Message' }).inputValue(); await ann.page.getByRole('textbox', { name: 'Message' }).fill('')
      return { there: seen.box !== 'Yes, do it' || !seen.said.some((one) => /you answer isn’t here/.test(one)), seen }
    },
  },
  B718: {
    words: 'Every voice message is found by “message”, and with many of them the words that somebody wrote aren’t shown any more',
    async run({ ann, ben, pair }) {
      const seen = {}, word = `messa${Date.now() % 100_000}`; await ask(ann, 'timeline.open', { room: pair }); await ask(ann, 'timeline.send', { room: pair, text: `The message about the ${word}`, mentions: [] })
      for (let n = 0; n < 3; n++) await ask(ann, 'timeline.send_file', { room: pair, name: 'Voice message.m4a', mime: 'audio/mp4', data: Buffer.alloc(3000, n).toString('base64'), duration: 4000, waveform: [0.1, 0.5, 0.9] })
      await until(async () => (await ask(ann, 'account.unsent')).unsent === 0, 20_000); await wait(2500); const { results } = await ask(ann, 'timeline.search', { query: 'mess' })
      seen.kinds = results.map((one) => one.content.type); return { there: !results.some((one) => one.content.text.includes(word)) ? null : seen.kinds.includes('voice'), seen }
    },
  },
  B719: {
    words: 'A chat is found by its name only if the words are typed in the same order',
    async run({ ann, ben }, c) {
      const seen = {}, name = `Lake Weekend ${Date.now() % 1000}`; await c.together(ann.owner, [ben.owner], name); await ann.home()
      const finds = async (words) => { await ann.page.getByRole('searchbox').fill(words); await wait(1200); return ann.page.locator('.chat-list, .pane').first().getByText(name).count() }
      seen.same = await finds('lake week'); seen.other = await finds('weekend  lake'); seen.wrong = await finds('weekend sea'); await ann.page.getByRole('searchbox').fill('')
      return { there: !seen.same ? null : !seen.other || seen.wrong > 0, seen }
    },
  },
  B720: {
    words: 'The server ends the sign-in while the app is behind another one, and nothing says that no message and no call comes any more',
    async run({ ann, ben, pair }) {
      const seen = {}, page = await tamper(ann, {}); await settings(ann, 'Notifications'); await listens(ann); await ann.home(); await ann.page.evaluate(() => { document.hasFocus = () => false; document.dispatchEvent(new Event('visibilitychange')) })
      try {
        await ask(ben, 'timeline.open', { room: pair }); await ask(ben, 'timeline.send', { room: pair, text: 'Before the end', mentions: [] }); await until(() => ann.page.evaluate(() => window.notes.length), 15_000); await wait(500); seen.title = await ann.page.title()
        await page.say('app.state', { ...await ann.page.evaluate(() => window.ear.run('app.state')), phase: 'needs_password' }); await wait(3000)
        seen.notes = await ann.page.evaluate(() => window.notes.filter((one) => !one.closed).map((one) => one.body)); seen.after = await ann.page.title()
      } finally { await ann.page.evaluate(() => { document.hasFocus = () => true }); await ann.reload() }
      return { there: !/^\(/.test(seen.title) ? null : !seen.notes.some((one) => /Sign in again/.test(one)) || seen.notes.length > 1 || /^\(/.test(seen.after), seen }
    },
  },
  B721: {
    words: 'Notifications are switched off, or the names in them, and those with names stay on the screen',
    async run({ ann, ben, pair }) {
      const seen = {}; await settings(ann, 'Notifications'); await listens(ann); const names = ann.page.getByRole('switch', { name: /names/i }).first(), was = await names.getAttribute('aria-checked'); if (was !== 'true') await names.click(); await wait(500); seen.steps = [was, await names.getAttribute('aria-checked')]
      try {
        await ann.page.evaluate(() => { document.hasFocus = () => false; document.dispatchEvent(new Event('visibilitychange')) }); await ask(ben, 'timeline.open', { room: pair }); await ask(ben, 'timeline.send', { room: pair, text: 'See you at the clinic', mentions: [] })
        if (!await until(() => ann.page.evaluate(() => window.notes.some((one) => /clinic/.test(one.body))), 15_000)) return { there: null, seen: 'it wasn’t shown' }
        await ann.page.evaluate(() => { document.hasFocus = () => true }); await names.click(); await wait(800); seen.names = await names.getAttribute('aria-checked'); seen.open = await ann.page.evaluate(() => window.notes.filter((one) => !one.closed).map((one) => one.body))
      } finally { await ann.page.evaluate(() => { document.hasFocus = () => true }); if (await names.getAttribute('aria-checked') !== was) await names.click().catch(() => {}) }
      return { there: seen.open.some((one) => /clinic/.test(one)), seen }
    },
  },
  B722: {
    words: 'The app locks while somebody looks for files in the system’s own window, and those that they choose are gone without a word',
    async run({ ann, pair }) {
      const seen = {}, code = '271828'; await ask(ann, 'app.set_passcode', { passcode: code })
      try {
        await ann.enter(pair); const chooser = ann.page.waitForEvent('filechooser', { timeout: 8000 }); await ann.button('Attach files').click(); await chooser
        await ask(ann, 'app.lock'); await until(async () => (await ann.look()).heading === 'Locked.', 10_000); await wait(500); await unlock(ann, code)
        seen.said = Boolean(await until(async () => (await ann.look()).toasts.some((one) => /weren’t taken over/.test(one.text)), 8000))
      } finally { if ((await ann.look()).heading === 'Locked.') await unlock(ann, code); await ask(ann, 'app.set_passcode', { passcode: null, current: code }); await ann.reload() }
      return { there: !seen.said, seen }
    },
  },
  B723: {
    words: 'On a phone the details lie over the chat, and the keyboard goes on in the chat below, which nobody sees',
    async run({ ben, group }) {
      const seen = {}; await ben.enter(group); await ben.page.locator('.conversation-title').click(); await ben.page.locator('.details').waitFor(); await wait(600)
      await ben.page.keyboard.press('Shift+Tab'); await ben.page.keyboard.press('Shift+Tab'); seen.below = await ben.page.evaluate(() => Boolean(document.activeElement.closest('.conversation')))
      await ben.button('Close details').click(); await wait(500); seen.back = await ben.page.evaluate(() => { document.querySelector('.composer textarea').focus(); return document.activeElement.matches('textarea') }); await ben.home()
      return { there: seen.below || !seen.back, seen }
    },
  },
  B724: {
    words: 'Somebody has an Arabic name, and the list of chats turns English lines around: “Hello” stands before who wrote it',
    async run({ ann, ben }, c) {
      const seen = {}, room = await c.together(ben.owner, [ann.owner], `Two alphabets ${Date.now() % 1000}`), was = (await ask(ben, 'account.profile')).name; await ask(ben, 'account.set_profile', { name: 'محمد' })
      try {
        await ann.home(); await wait(1500); await ask(ben, 'timeline.open', { room }); await ask(ben, 'timeline.send', { room, text: 'Hello there', mentions: [] })
        const line = ann.page.locator(`.chat-list [data-room="${room}"] .preview`); await until(async () => /محمد.*Hello/.test(await line.innerText()), 25_000)
        Object.assign(seen, await line.evaluate((line) => { const at = (word) => { const walk = document.createTreeWalker(line, NodeFilter.SHOW_TEXT); for (let node = walk.nextNode(); node; node = walk.nextNode()) { const from = node.data.indexOf(word); if (from >= 0) { const range = document.createRange(); range.setStart(node, from); range.setEnd(node, from + word.length); return range.getBoundingClientRect().left } } return null }; return { words: line.innerText, name: at('محمد'), hello: at('Hello') } }))
      } finally { await ask(ben, 'account.set_profile', { name: was ?? 'Ben' }) }
      return { there: seen.name == null || seen.hello == null ? null : seen.name > seen.hello, seen }
    },
  },
  B725: {
    words: 'Somebody deletes a message by the keyboard, and the next Tab begins at the top of the page',
    async run({ ann, ben, pair }) {
      const seen = {}; await ask(ann, 'timeline.open', { room: pair }); await ask(ann, 'timeline.send', { room: pair, text: 'Not for long', mentions: [] }); await ann.enter(pair); await wait(1500)
      const event = (await ann.messages()).findLast((one) => one.text === 'Not for long').event; await ann.page.locator(`.message[data-event="${event}"] .message-tools button`).first().focus(); await ann.page.keyboard.press('Enter'); await ann.page.getByRole('menuitem', { name: 'Delete for everyone' }).waitFor()
      await ann.page.getByRole('menuitem', { name: 'Delete for everyone' }).press('Enter'); await ann.page.getByRole('button', { name: 'Delete', exact: true }).press('Enter'); await until(async () => !await ann.page.locator(`.message[data-event="${event}"] .message-tools`).count(), 10_000); await wait(700)
      await ann.page.keyboard.press('Tab'); seen.at = await ann.page.evaluate(() => { const at = document.activeElement; return [at.className, Boolean(at.closest('.conversation')), Boolean(at.closest('.chat-list'))] })
      return { there: !seen.at[1], seen }
    },
  },
  B726: {
    words: 'A call comes while somebody goes through the list of chats by the keyboard, and “Answer” is a hundred presses away',
    async run({ ann, ben, pair }) {
      const seen = {}; await ann.home(); await ann.page.getByRole('searchbox').focus()
      try {
        await ben.enter(pair); await ben.button('Voice call').click(); if (!await until(async () => (await ann.look()).incoming, 20_000)) return { there: null, seen: 'it doesn’t ring' }
        await wait(900); await ann.page.keyboard.press('F6'); seen.at = await ann.page.evaluate(() => document.activeElement.getAttribute('aria-label')); await ann.page.keyboard.press('Enter'); seen.on = Boolean(await until(async () => (await ann.look()).call === 'on', 15_000))
      } finally { for (const g of [ann, ben]) await g.button('Leave the call').first().click({ timeout: 2000 }).catch(() => {}); await until(async () => !(await ann.look()).incoming, 10_000) }
      return { there: seen.at !== 'Answer' || !seen.on, seen }
    },
  },
  B727: {
    words: 'Whoever can’t see the wave can’t go back ten seconds in a voice message',
    async run({ ann, ben, pair }) {
      const seen = {}, rate = 8000, long = 20, data = Buffer.alloc(44 + rate * long, 128); data.write('RIFF'); data.writeUInt32LE(36 + rate * long, 4); data.write('WAVEfmt ', 8); data.writeUInt32LE(16, 16); data.writeUInt16LE(1, 20); data.writeUInt16LE(1, 22); data.writeUInt32LE(rate, 24); data.writeUInt32LE(rate, 28); data.writeUInt16LE(1, 32); data.writeUInt16LE(8, 34); data.write('data', 36); data.writeUInt32LE(rate * long, 40)
      await ask(ben, 'timeline.open', { room: pair }); await ask(ben, 'timeline.send_file', { room: pair, name: 'Voice message.wav', mime: 'audio/wav', data: data.toString('base64'), duration: long * 1000, waveform: [0.1, 0.5, 0.9] }); await ann.enter(pair)
      const play = ann.page.locator('.message .sound-play').last(), at = async () => { const [m, s] = (await ann.page.locator('.message .sound small').last().innerText()).split(':').map(Number); return m * 60 + s }; await until(async () => (await at()) === long, 20_000)
      await play.focus(); await ann.page.keyboard.press('Enter'); await wait(1200); for (let n = 0; n < 2; n++) { await ann.page.keyboard.press('ArrowRight'); await wait(300) } seen.on = await at(); await ann.page.keyboard.press('ArrowLeft'); await wait(300); seen.back = await at(); await ann.page.keyboard.press('Enter')
      return { there: !(seen.on >= 10 && seen.back < seen.on && seen.back >= 5), seen }
    },
  },
  B728: {
    words: 'The connection goes while somebody writes who can’t see the screen, and nothing tells them',
    async run({ ann, pair }) {
      const seen = {}, said = () => ann.page.evaluate(() => [...document.querySelectorAll('.home > [role=status]')].map((one) => one.textContent).join('')); await ann.enter(pair); seen.before = await said()
      try { ann.engine.line.set('cut'); seen.said = await until(said, 60_000) } finally { ann.engine.line.set('good') } seen.after = await until(async () => (await said()) === '', 40_000)
      return { there: seen.before !== '' || !seen.said || !seen.after, seen }
    },
  },
  B729: {
    words: 'Somebody gets new keys during a call that is a small window: it lies over “Create recovery key”, and the button can’t be pressed',
    async run({ ann, ben, pair }) {
      const seen = {}, page = await tamper(ann, {}), size = (...to) => ann.app.evaluate(({ BrowserWindow }, to) => { const [one] = BrowserWindow.getAllWindows(), was = one.getContentSize(); one.setContentSize(...to); return was }, to).then(async (was) => { if (ann.page.viewportSize()) await ann.page.setViewportSize({ width: to[0], height: to[1] }); return was })
      await ann.enter(pair); const was = await size(760, 560)
      try {
        await ann.button('Video call').first().click(); await ben.button('Answer').first().click({ timeout: 30_000 }); await until(async () => (await ann.look()).call === 'on', 30_000); await ann.button('Make the call small').click(); await wait(500)
        await page.say('app.state', { ...await ann.page.evaluate(() => window.ear.run('app.state')), phase: 'needs_recovery' }); const make = ann.button('Create recovery key'); await make.waitFor({ timeout: 8000 }); await wait(600)
        for (const [name, wide, high] of [['usual', 760, 560], ['low', 760, 480], ['wide', 1200, 700], ['narrow', 420, 640]]) { await size(wide, high); await wait(500); await ann.page.locator('.start-panel').evaluate((one) => one.scrollTo(0, one.scrollHeight)); await wait(200); seen[name] = await make.evaluate((one) => { const box = one.getBoundingClientRect(); return [0.1, 0.5, 0.9].every((part) => one.contains(document.elementFromPoint(box.left + part * box.width, box.top + box.height / 2))) }) }
      } finally { await size(...was); await ann.page.evaluate(() => window.ear.run('calls.leave')).catch(() => {}); await ann.reload(); if ((await ben.look()).call) await ben.button('Leave the call').first().click().catch(() => {}) }
      return { there: Object.values(seen).some((one) => !one), seen }
    },
  },
  B730: {
    words: 'Somebody blocks a person whom they’re in a call with: the call goes on, with the microphone on, and the chat offers “Join” for a call that the app refuses',
    async run({ ann, ben, pair }) {
      const seen = {}; await ann.enter(pair); await ann.button('Voice call').first().click(); await ben.button('Answer').first().click({ timeout: 30_000 })
      if (!await until(async () => (await ann.look()).call === 'on', 30_000)) return { there: null, seen: await ann.look() }
      try {
        await ask(ann, 'people.block', { user: ben.owner.user, on: true }); seen.over = Boolean(await until(async () => !(await ann.look()).call, 8000)); await ann.enter(pair); await wait(800); seen.join = await ann.page.locator('.conversation').getByRole('button', { name: /^Join/ }).count()
      } finally { await ask(ann, 'calls.leave'); await ask(ann, 'people.block', { user: ben.owner.user, on: false }); if ((await ben.look()).call) await ben.button('Leave the call').first().click().catch(() => {}); await wait(1500) }
      return { there: !seen.over || seen.join > 0, seen }
    },
  },
  B731: {
    words: 'Somebody leaves the group that they’re in a call with, and the server takes its time: the others hear them until it has answered',
    async run({ ann, ben }, c) {
      const room = await c.together(ben.owner, [ann.owner], `Overheard ${Date.now() % 1000}`), seen = {}; await ann.enter(room); await ann.button('Voice call').first().click()
      if (!await until(async () => (await ann.look()).call, 20_000)) return { there: null, seen: 'no call' }
      await wait(3000); await ann.button('Make the call small').click(); await wait(400); const page = await tamper(ann, { 'rooms.leave': { hold: true, ok: {} } })
      try {
        await ann.button('Chat details').click(); await ann.page.locator('.details .row', { hasText: 'Leave group' }).click(); seen.before = (await ann.look()).call; await ann.page.locator('.dialog').getByRole('button', { name: 'Leave', exact: true }).click()
        seen.over = Boolean(await until(async () => !(await ann.look()).call, 4000))
      } finally { await page.honest() }
      return { there: seen.before ? !seen.over : null, seen }
    },
  },
  B732: {
    words: 'Somebody gets new keys during a call: nobody hears anybody any more, and the call goes on with the microphone on',
    async run({ ben }, c) {
      const uma = (await c.add('uma', ['desktop'])).gadgets[0], room = await c.together(ben.owner, [uma.owner], `New keys ${Date.now() % 1000}`), seen = {}; await uma.enter(room); await uma.button('Voice call').first().click()
      if (!await until(async () => (await uma.look()).call === 'on' || (await uma.look()).call === 'alone', 20_000)) seen.call = (await uma.look()).call
      await wait(2000); if (!(await uma.look()).call) return { there: null, seen }
      const said = await ask(uma, 'trust.start_over', { password: PASSWORD }); if (said?.error) return { there: null, seen: said }
      seen.over = Boolean(await until(async () => !(await uma.look()).call, 8000)); await ask(uma, 'calls.leave')
      return { there: !seen.over, seen }
    },
  },
  B733: {
    words: 'On a line where the server takes more than two seconds, the settings show the old name for good after it was changed on another device',
    async run(_, c) {
      const { gadgets: [desk, phone] } = await c.add('rhea', ['desktop', 'phone']), seen = {}, name = `Rhea ${Date.now() % 1000}`, { page } = desk
      await page.getByRole('button', { name: 'Chats, open settings' }).click(); await wait(1500); await desk.tidy(); await ask(phone, 'account.set_profile', { name }); await wait(500); desk.engine.line.far = 3500
      try {
        await page.getByRole('button', { name: 'Chats, open settings' }).click(); await wait(2600); seen.first = await page.locator('.profile-row b').innerText(); seen.then = Boolean(await until(async () => (await page.locator('.profile-row b').innerText()) === name, 12_000))
      } finally { desk.engine.line.far = 0; await desk.tidy() }
      return { there: !seen.then, seen }
    },
  },
  B734: {
    words: 'Another microphone is chosen while the call is still being made: the list jumps back to the first one, and the call begins with that',
    async run({ ann, pair }) {
      const { page } = ann, seen = {}; await ann.enter(pair); const engine = await tamper(ann, { 'calls.join': { hold: true } })
      try {
        await ann.button('Voice call').first().click(); if (!await until(async () => (await engine.held()) > 0, 10_000)) return { there: null, seen: 'nothing asked' }
        await ann.button('Microphone, camera and speaker').click(); const list = page.locator('.dialog select').first(); await list.waitFor({ timeout: 8000 }); await wait(500); const last = await list.locator('option').last().getAttribute('value')
        await list.selectOption(last); await wait(500); seen.shows = (await list.inputValue()) === last; await ann.button('Done').click(); await engine.honest(); await until(async () => ['alone', 'on', 'ringing', 'calling'].includes((await ann.look()).call), 20_000); await wait(2500)
        await ann.button('Microphone, camera and speaker').click(); await list.waitFor({ timeout: 8000 }); await wait(500); seen.has = (await list.inputValue()) === last; await list.selectOption({ index: 0 }); await ann.button('Done').click()
      } finally { await engine.honest(); await ann.button('Leave the call').first().click().catch(() => {}) }
      return { there: !seen.shows || !seen.has, seen }
    },
  },
  B735: {
    words: 'Somebody opens “Account” from the question about a new device, and their session ends: the window opens by itself for whoever signs in next',
    async run({ ann }) {
      const { page } = ann, seen = {}, tell = (more) => page.evaluate((more) => window.ear.say('app.state', { ...window.ear.state, ...more }), more), devices = [{ id: 'Phone C', mark: 'Phone C', name: 'Phone C', at: Date.now() - 4_000_000 }], asks = page.locator('dialog[open]', { hasText: 'Did you add th' })
      try {
        await ann.home(); if (!(await until(async () => { if (await asks.isVisible()) return true; await tell({ new_devices: devices }); return false }, 15_000, 500))) return { there: null, seen: 'the question didn’t come' }
        await asks.getByRole('button', { name: /^No/ }).first().click(); await wait(500); seen.opened = await page.locator('dialog[open]').count(); await tell({ new_devices: [], phase: 'needs_recovery' }); await wait(700); await tell({ new_devices: [], phase: 'ready' }); await wait(900); seen.after = await page.locator('dialog[open]').count()
      } finally { await tell({ new_devices: [], phase: 'ready' }); await ann.reload() }
      return { there: seen.opened ? seen.after > 0 : null, seen }
    },
  },
  B736: {
    words: '“Sign out” shows nothing for seconds while the app looks whether something would be lost',
    async run({ ann }) {
      const { page } = ann, seen = {}; await ann.home(); const engine = await tamper(ann, { 'account.unsent': { hold: true, ok: { unsent: 2, keys_behind: false } } }), window_ = page.getByRole('dialog', { name: 'Sign out?' })
      try {
        await page.getByRole('button', { name: 'Chats, open settings' }).click(); await page.locator('.dialog .row', { hasText: 'Sign out' }).click(); await wait(700); seen.opens = await window_.count()
        if (seen.opens) { await window_.getByRole('button', { name: 'Sign out' }).click(); await wait(400); await engine.honest(); await wait(700); seen.warns = await window_.getByText('Something you wrote hasn’t been sent yet').count(); await window_.getByRole('button', { name: 'Cancel' }).click() }
      } finally { await engine.honest(); await wait(500); await ann.tidy() }
      return { there: !seen.opens || !seen.warns, seen }
    },
  },
  B737: {
    words: 'Ctrl and a comma in the middle of making a group opens the settings, and the people who were picked are gone',
    async run({ ann }) {
      const { page } = ann, seen = {}; await ann.home(); await ann.button('New chat').first().click(); await page.getByRole('dialog').getByText('New group').click(); await page.getByRole('dialog', { name: 'New group' }).waitFor({ timeout: 5000 })
      await page.keyboard.press('Control+,'); await wait(500); seen.stays = await page.getByRole('dialog', { name: 'New group' }).count(); await ann.tidy(); await ann.home(); await page.keyboard.press('Control+,'); await wait(500); seen.opens = await page.getByRole('dialog', { name: 'Settings' }).count(); await ann.tidy()
      return { there: !seen.stays || !seen.opens, seen }
    },
  },
  B738: {
    words: 'The server takes the password at a sign-in, and its answer gets lost: each further press leaves one more unknown device on the account',
    async run({ cleo }, c) {
      const g = (await c.blank('mei')).gadgets[0], seen = { said: [] }, args = { server: g.engine.line.url, username: cleo.owner.user.slice(1).split(':')[0], password: cleo.owner.password ?? PASSWORD }, sign = async () => seen.said.push((await ask(g, 'account.login', args)).error ?? 'in')
      const devices = async () => (await ask(cleo, 'trust.devices')).devices.length; seen.before = await devices()
      try { for (let n = 0; n < 2; n++) { g.engine.line.set('deaf'); await sign(); g.engine.line.set('good') } if (!seen.said.includes('in')) await sign(); await wait(2500); seen.now = await devices() } finally { g.engine.line.set('good'); await ask(g, 'account.logout') }
      return { there: seen.said[0] !== 'in' && seen.said.includes('in') ? seen.now !== seen.before + 1 : null, seen }
    },
  },
  B739: {
    words: 'A change is refused because the other person is blocked, and after that the message is changed once more: a minute later everybody sees the older words',
    async run({ ann, ben }, c) {
      const room = (await ask(ann, 'rooms.start_chat', { user: ben.owner.user })).room, seen = {}, at = (n) => `we meet at ${n} ${Date.now() % 10_000}`, [five, six, seven] = [at('five'), at('six'), at('seven')], last = async () => (await ask(ben, 'timeline.open', { room })).items?.map((one) => one.text).filter((text) => [five, six, seven].includes(text)).at(-1)
      await ask(ann, 'timeline.send', { room, text: five, mentions: [] }); if (!await until(async () => (await last()) === five, 20_000)) return { there: null, seen: 'the message didn’t come' }
      const event = (await ask(ann, 'timeline.open', { room })).items.find((one) => one.text === five)?.event, change = (text) => ask(ann, 'timeline.edit', { room, event, text, mentions: [] })
      try {
        ann.engine.line.set('cut'); seen.six = (await change(six)).error; await wait(500); await ask(ann, 'people.block', { user: ben.owner.user, on: true }); ann.engine.line.set('good'); await wait(9000); seen.blocked = await last()
        await Promise.all([ask(ann, 'people.block', { user: ben.owner.user, on: false }), change(seven).then((said) => (seen.seven = said.error))]); seen.came = Boolean(await until(async () => (await last()) === seven, 20_000)); await wait(64_000); seen.then = await last()
      } finally { ann.engine.line.set('good'); await ask(ann, 'people.block', { user: ben.owner.user, on: false }) }
      return { there: seen.six || seen.seven ? null : seen.then !== seven, seen }
    },
  },
  B740: {
    words: '“Send it to them too?” is answered with yes without a connection, and the app is closed before the line is back: the change is thrown away, as if nobody had been asked',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Yes, them too ${Date.now() % 1000}`), seen = {}, first = `the first words ${Date.now()}`, then = `the better words ${Date.now()}`; await ask(ann, 'timeline.open', { room }); await ask(ann, 'timeline.send', { room, text: first, mentions: [] })
      const find = async (g, text) => (await ask(g, 'timeline.open', { room })).items?.find((one) => one.text === text)?.event, event = await until(() => find(ben, first), 20_000); if (!event) return { there: null, seen: 'the message didn’t come' }
      await ask(ann, 'rooms.invite', { room, user: cleo.owner.user }); await until(async () => (await cleo.rooms())?.find((one) => one.id === room), 20_000); await ask(cleo, 'rooms.accept', { room }); await until(async () => (await ask(ann, 'rooms.info', { room })).people?.some((one) => one.user_id === cleo.owner.user && !one.invited), 20_000); await wait(2000)
      seen.asks = (await ask(ann, 'timeline.edit', { room, event, text: then, mentions: [] })).newcomers?.length; ann.engine.line.set('cut'); seen.error = (await ask(ann, 'timeline.edit', { room, event, text: then, mentions: [], also_to: [cleo.owner.user] })).error
      await wait(1000); await ann.crash(); await wait(3000); ann.engine.line.set('good'); seen.came = Boolean(await until(() => find(ben, then), 45_000))
      return { there: seen.asks === 1 && !seen.error ? !seen.came : null, seen }
    },
  },
  B741: {
    words: 'A message is changed without a connection, and somebody joins meanwhile: the change isn’t sent, and the words that were written stand nowhere any more',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ben.owner, [ann.owner], `Written twice ${Date.now() % 1000}`), seen = {}, first = `short ${Date.now()}`, then = `a long and careful answer ${Date.now()}`; await ann.enter(room); await ask(ann, 'timeline.send', { room, text: first, mentions: [] })
      const event = await until(async () => (await ask(ben, 'timeline.open', { room })).items?.find((one) => one.text === first)?.event, 20_000); if (!event) return { there: null, seen: 'the message didn’t come' }
      try { ann.engine.line.set('cut'); await wait(300); seen.error = (await ask(ann, 'timeline.edit', { room, event, text: then, mentions: [] })).error; await ask(ben, 'rooms.invite', { room, user: cleo.owner.user }); await until(async () => (await cleo.rooms())?.find((one) => one.id === room), 20_000); await ask(cleo, 'rooms.accept', { room }); await wait(2500) } finally { ann.engine.line.set('good') }
      seen.said = await until(async () => (await ann.look()).toasts.map((one) => one.text).find((text) => /wasn’t sent/.test(text)), 90_000); await wait(700); await ann.menu(event, 'Edit'); await wait(400); seen.box = await ann.field.inputValue(); await ann.page.keyboard.press('Escape'); await wait(300)
      return { there: seen.said && !seen.error ? seen.box !== then : null, seen }
    },
  },
  B742: {
    words: 'Somebody presses “Save” on a long change, the line hangs, and they sign out: nothing says that it would be lost',
    async run({ ann, pair }) {
      const { page } = ann, seen = {}, text = `to change ${Date.now()}`; await ann.enter(pair); await ask(ann, 'timeline.send', { room: pair, text, mentions: [] }); const event = await until(async () => (await ann.messages()).find((one) => one.text === text)?.event, 15_000), engine = await tamper(ann, { 'timeline.edit': { hold: true, ok: {} } })
      try {
        await ann.menu(event, 'Edit'); await wait(300); await ann.field.fill('and now it is much longer'); await ann.field.press('Enter'); await until(() => engine.held(), 4000); await page.getByRole('button', { name: 'Chats, open settings' }).click(); await page.locator('.dialog .row', { hasText: 'Sign out' }).click(); const asks = page.getByRole('dialog', { name: 'Sign out?' }); await asks.waitFor({ timeout: 8000 }); await wait(500)
        seen.warns = await asks.getByText('Something you wrote hasn’t been sent yet').count(); await asks.getByRole('button', { name: 'Cancel' }).click()
      } finally { await engine.honest(); await wait(300); await ann.tidy() }
      return { there: !seen.warns, seen }
    },
  },
  B743: {
    words: '“Mute”, and the server’s answer gets lost: the chat stands there as not muted, and whoever names the person in it isn’t noticed any more',
    async run({ ann, ben }, c) {
      const room = await c.together(ben.owner, [ann.owner], `Half muted ${Date.now() % 1000}`), seen = {}, muted = async () => (await ann.rooms()).find((one) => one.id === room)?.muted; ann.engine.line.set('deaf')
      try { seen.error = (await ask(ann, 'rooms.mute', { room, on: true })).error } finally { ann.engine.line.set('moved') }
      seen.shows = Boolean(await until(muted, 30_000)); await ask(ann, 'rooms.mute', { room, on: false }); await until(async () => !await muted(), 15_000); await wait(1000); seen.after = await muted()
      return { there: !seen.shows || seen.after, seen }
    },
  },
  B744: {
    words: 'Somebody makes an account, closes the app at “Make a recovery key”, and opens it without a connection: when that’s back nobody asks them for the key',
    async run(_, c) {
      const [g] = (await c.blank('tom')).gadgets, { line } = g.engine, seen = {}, page = async () => (await g.page.locator('main, #root').first().innerText()).slice(0, 200); const said = await ask(g, 'account.register', { server: line.url, username: `early${Date.now() % 100_000}`, password: PASSWORD }); if (said?.error) return { there: null, seen: said }
      if (!await until(async () => /Make a recovery key/.test(await page()), 20_000)) return { there: null, seen: await page() }
      try { await g.engine.kill(); line.set('cut'); await g.engine.up(); await g.reload(); await wait(14_000); seen.without = await page() } finally { line.set('good') }
      seen.later = Boolean(await until(async () => /Make a recovery key/.test(await page()), 60_000)); await ask(g, 'account.logout')
      return { there: /Make a recovery key/.test(seen.without) ? null : !seen.later, seen }
    },
  },
  B745: {
    words: 'Two ways to approve a device at once, and the recovery key is faster: the new device warns of itself, “A device that just signed in asks to be approved. If that wasn’t you, change your password”',
    async run({ ann }) {
      const { page } = ann, seen = {}, tell = (event, data) => page.evaluate(([event, data]) => window.ear.say(event, data), [event, data]), state = () => page.evaluate(() => window.ear.state), honest = await state()
      try {
        await ann.home(); await tell('app.state', { ...honest, protection: { ...honest.protection, device_approved: false } }); await tell('trust.verification', { flow: 'one', step: 'asked', user: ann.owner.user, own_device: true, incoming: true }); await page.getByRole('dialog').first().waitFor({ timeout: 15_000 }); seen.first = await page.getByRole('dialog').first().getAttribute('aria-label') ?? (await page.getByRole('dialog').first().innerText()).slice(0, 80)
        await tell('app.state', honest); await wait(500); seen.then = (await page.getByRole('dialog').first().innerText()).slice(0, 200)
      } finally { await tell('trust.verification', { flow: 'one', step: 'cancelled', user: ann.owner.user, own_device: true, incoming: true }); await ann.reload() }
      return { there: /Approve this device/.test(`${seen.first} ${seen.then}`) || /just signed in/.test(seen.then) ? /just signed in/.test(seen.then) : null, seen }
    },
  },
  B746: {
    words: '“Don’t send” for a message that the server had already, and the other person is blocked before the line is back: they keep the message, and nobody says so',
    async run({ ann, ben }) {
      const room = (await ask(ann, 'rooms.start_chat', { user: ben.owner.user })).room, seen = {}, text = `sent by mistake ${Date.now()}`, there = async () => (await ask(ben, 'timeline.open', { room })).items?.some((one) => one.text === text)
      try {
        // With the keys shared already, the next one needs only its own request.
        await ask(ann, 'timeline.open', { room }); await ask(ann, 'timeline.send', { room, text: `${text} before`, mentions: [] }); await until(async () => (await ask(ben, 'timeline.open', { room })).items?.some((one) => one.text === `${text} before`), 20_000); await wait(1500); ann.engine.line.set('deaf'); await ask(ann, 'timeline.send', { room, text, mentions: [] }); seen.came = Boolean(await until(there, 15_000, 100)); ann.engine.line.set('cut')
        const mine = (await ask(ann, 'timeline.open', { room })).items.find((one) => one.text === text); seen.cancel = (await ask(ann, 'timeline.cancel', { room, transaction: mine?.transaction, event: mine?.event })).error; await ask(ann, 'people.block', { user: ben.owner.user, on: true }); ann.engine.line.set('good'); await wait(8000); seen.blocked = await there()
      } finally { ann.engine.line.set('good'); await ask(ann, 'people.block', { user: ben.owner.user, on: false }) }
      seen.gone = Boolean(await until(async () => !(await there()), 30_000)); return { there: seen.came && !seen.cancel ? !seen.gone : null, seen }
    },
  },
  B747: {
    words: 'A hundred and thirty people are invited to a group at once: that one line is all that is left of the chat, and nothing can be scrolled',
    async run({ ann, pair, second }) {
      await ann.enter(pair); await ask(ann, 'timeline.send', { room: pair, text: 'a pattern for the others', mentions: [] }); const like = await until(async () => (await ask(ann, 'timeline.open', { room: pair })).items.find((one) => one.text === 'a pattern for the others' && one.event), 10_000), seen = {}, from = Date.now() - 3_000_000
      const words = Array.from({ length: 60 }, (_, n) => ({ ...like, id: `w${n}`, event: `$w${n}`, text: `before them ${n}`, at: from + n * 1000 })), came = Array.from({ length: 130 }, (_, n) => ({ ...like, id: `m${n}`, event: `$m${n}`, kind: 'membership', change: 'Invited', person: `@guest${n}:pqc.localhost`, person_name: `Guest ${n}`, text: undefined, at: from + 100_000 + n }))
      await ann.enter(second); const page = await tamper(ann, { 'timeline.open': { with: { items: [...words, ...came] } } })
      try {
        await ann.page.locator(`.chat-row[data-room="${pair}"]`).click(); await until(async () => await ann.page.locator('.message').count() >= 50, 10_000); await wait(700); seen.drawn = await ann.page.locator('.message').count(); seen.says = (await ann.page.locator('.timeline .note').last().innerText()).slice(-20)
        const view = await ann.page.locator('.timeline').boundingBox(); await ann.page.mouse.move(view.x + 200, view.y + 200); for (let n = 0; n < 40 && !(n > 11 && (await texts(ann)).includes('before them 0')); n++) { await ann.page.mouse.wheel(0, -900); await wait(100) } seen.up = (await texts(ann)).includes('before them 0')
      } finally { await page.honest(); await ann.enter(second); await ann.reload() }
      return { there: seen.drawn < 50 || !seen.up, seen }
    },
  },
  B748: {
    words: 'Somebody reads further up in a chat where messages disappear, and when the time of one is over that they don’t even see, they are thrown hundreds of messages down',
    async run({ ann, pair, second }) {
      await ann.enter(pair); await ask(ann, 'timeline.send', { room: pair, text: 'one more pattern', mentions: [] }); const like = await until(async () => (await ask(ann, 'timeline.open', { room: pair })).items.find((one) => one.text === 'one more pattern' && one.event), 10_000), seen = {}, from = Date.now() - 3_000_000, over = Date.now() + 16_000
      const words = Array.from({ length: 400 }, (_, n) => ({ ...like, id: `w${n}`, event: `$w${n}`, text: `a while ago ${n}`, at: from + n * 1000, ...(n < 380 && n % 30 > 3 && n % 30 < 15 && { expires_at: over }) }))
      await ann.enter(second); const page = await tamper(ann, { 'timeline.open': { with: { items: words } } }), place = () => ann.page.evaluate(() => { const view = document.querySelector('.timeline').getBoundingClientRect(); return Number([...document.querySelectorAll('.message')].find((one) => one.getBoundingClientRect().top >= view.top)?.innerText.match(/a while ago (\d+)/)?.[1]) })
      try {
        await ann.page.locator(`.chat-row[data-room="${pair}"]`).click(); await wait(800); const view = await ann.page.locator('.timeline').boundingBox(); await ann.page.mouse.move(view.x + 200, view.y + 200); seen.at = await place()
        for (let n = 0; n < 60 && seen.at > 200; n++) { await ann.page.mouse.wheel(0, -700); await wait(60); seen.at = await place() }
        await wait(600); seen.at = await place(); await wait(Math.max(0, over - Date.now()) + 2500); seen.then = await place()
      } finally { await page.honest(); await ann.enter(second); await ann.reload() }
      return { there: seen.at < 260 ? Math.abs(seen.then - seen.at) > 20 : null, seen }
    },
  },
  B749: {
    words: 'A hit of the search is far back in a chat with new messages, and somebody stops looking for it: all the new ones count as read, and nobody has seen them',
    async run({ ann, ben, second }, c) {
      const word = `zeppelin${Date.now() % 10_000}`, room = await longChat(c, ann, ben, 'Stopped looking', 200, word), seen = {}, { page } = ann, unread = async () => (await ann.rooms()).find((one) => one.id === room)?.unread; await ann.enter(second); await ann.crash(); await until(async () => (await ann.look()).heading === 'home'); await ann.enter(second); await sayMany(ben, room, 'Quite new', 30, 'and not short either, so that they don’t all fit on one screen of this size')
      if (!await until(async () => (await unread()) >= 30, 30_000)) return { there: null, seen: await unread() }
      const engine = await tamper(ann, { 'timeline.older': { hold: true, ok: { at_start: false } } })
      try {
        await page.getByLabel('Search chats and messages').fill(word); const hit = page.locator('.list-scroll ul button.chat-row', { hasText: word }).last(); await hit.waitFor({ timeout: 10_000 }); await hit.click(); seen.looks = await until(() => engine.held(), 15_000); await wait(300)
        const view = await page.locator('.timeline').boundingBox(); await page.mouse.move(view.x + 200, view.y + 200); await page.mouse.wheel(0, 30); await wait(2500); seen.unread = await unread(); seen.line = await page.locator('.new-line').count(); seen.button = await page.locator('.to-end').getAttribute('aria-label', { timeout: 1000 }).catch(() => null)
      } finally { await engine.honest(); await ann.tidy(); await ann.home() }
      return { there: seen.looks ? !seen.unread : null, seen }
    },
  },
  B750: {
    words: 'Messages come while the menu of an older one is open: closing it takes the reader back up, and the chat doesn’t follow its end any more',
    async run({ ann, ben, pair }) {
      const { page } = ann, seen = {}, mark = `menu ${Date.now() % 10_000}`, text = `${mark} first`; await ann.enter(pair); await ask(ben, 'timeline.send', { room: pair, text, mentions: [] }); const event = await until(async () => (await ann.messages()).find((one) => one.text === text)?.event, 15_000); await ben.home()
      const row = page.locator(`[data-event="${event}"]`); await row.hover(); await row.getByRole('button', { name: /React/ }).first().click(); await page.locator('.menu').waitFor({ timeout: 4000 }); for (let n = 0; n < 8; n++) await ask(ben, 'timeline.send', { room: pair, text: `${mark} ${n} ${'and some more words to fill the window '.repeat(8)}`, mentions: [] })
      if (!await until(async () => (await ann.messages()).some((one) => one.text.startsWith(`${mark} 7`)), 20_000)) return { there: null, seen: 'they didn’t come' }
      await wait(800); const gap = () => page.locator('.timeline').evaluate((one) => Math.round(one.scrollHeight - one.scrollTop - one.clientHeight)); seen.before = await gap(); await page.keyboard.press('Escape'); await wait(800); seen.after = await gap()
      return { there: seen.before < 60 ? seen.after > 60 : null, seen }
    },
  },
  B751: {
    words: 'A tap on a quote of a long message leads to the middle of it, and its beginning is above the window',
    async run({ ann, ben, pair }) {
      const { page } = ann, seen = {}, mark = `long ${Date.now() % 10_000}`; await ann.enter(pair); await ask(ben, 'timeline.send', { room: pair, text: `${mark} begins\n${'a line of it\n'.repeat(70)}`, mentions: [] }); const event = await until(async () => (await ann.messages()).find((one) => one.text.startsWith(`${mark} begins`))?.event, 15_000)
      await sayMany(ben, pair, mark, 15); await ask(ben, 'timeline.send', { room: pair, text: `${mark} answer`, reply_to: event, mentions: [] }); const answer = page.locator('.message', { hasText: `${mark} answer` }); await answer.waitFor({ timeout: 15_000 }); await wait(800); await answer.locator('.quoted').click(); const top = () => page.locator(`[data-event="${event}"]`).evaluate((one) => Math.round(one.getBoundingClientRect().top - document.querySelector('.timeline').getBoundingClientRect().top)).catch(() => -1); await until(async () => await top() >= 0, 15_000); await wait(700); seen.top = await top()
      return { there: seen.top < 0, seen }
    },
  },
  B752: {
    words: 'A message is deleted while its menu is open: an empty box stays over the chat and swallows the next click',
    async run({ ann, ben, pair }) {
      const { page } = ann, seen = {}, text = `gone at once ${Date.now() % 10_000}`; await ann.enter(pair); await ask(ben, 'timeline.send', { room: pair, text, mentions: [] }); const event = await until(async () => (await ann.messages()).find((one) => one.text === text)?.event, 15_000); await wait(500)
      await ann.bubble(event).click({ button: 'right', position: { x: 12, y: 12 } }); await page.locator('.menu').waitFor({ timeout: 4000 }); await ask(ben, 'timeline.delete', { room: pair, event }); await until(async () => !(await ann.messages()).some((one) => one.text === text), 15_000); await wait(500); seen.menus = await page.locator('.menu').count(); await page.keyboard.press('Escape')
      return { there: seen.menus > 0, seen }
    },
  },
  B753: {
    words: 'Somebody is taken out of a group without a connection: it says that it didn’t work, the person’s own app takes them for out from then on, and at the server they’re in it for good',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], `Out later ${Date.now() % 1000}`), seen = {}; ann.engine.line.set('cut'); await wait(300)
      try { seen.says = (await ask(ann, 'rooms.remove', { room, user: ben.owner.user })).error ?? 'nothing' } finally { ann.engine.line.set('good') }
      const inside = async () => (await ask(cleo, 'rooms.info', { room })).people?.some((one) => one.user_id === ben.owner.user); seen.out = Boolean(await until(async () => (await inside()) === false, 75_000))
      await ask(cleo, 'timeline.open', { room }); await ask(cleo, 'timeline.send', { room, text: 'after that', mentions: [] }); await wait(3000); seen.strangers = (await ask(ann, 'rooms.strangers', { room })).people?.length ?? 0
      return { there: !seen.out || seen.strangers > 0, seen }
    },
  },
  B754: {
    words: 'Somebody who is blocked writes on in a group, and it counts as unread for ever',
    async run({ ann }, c) {
      const pest = (c.people.pia ?? (await c.add('pia', ['desktop']))).gadgets[0], friend = (c.people.finn ?? (await c.add('finn', ['desktop']))).gadgets[0], seen = {}
      const room = await c.together(ann.owner, [pest.owner, friend.owner], `Pest stays ${Date.now() % 1000}`), other = await c.together(ann.owner, [friend.owner], 'Without')
      const unread = async () => (await ann.rooms())?.find((one) => one.id === room)?.unread
      const say = async (who, text) => { await ask(who, 'timeline.open', { room }); await ask(who, 'timeline.send', { room, text, mentions: [] }) }
      try {
        await ann.enter(room); await say(friend, 'hello there'); await until(async () => (await ann.messages()).some((one) => one.text === 'hello there'), 15_000); await ann.enter(other)
        await ask(ann, 'people.block', { user: pest.owner.user, on: true }); await wait(1000)
        await say(pest, 'one'); await say(pest, 'two'); await wait(4000); seen.after = await unread()
        await ann.enter(room); await wait(1500); await ann.enter(other); await until(async () => !await unread(), 15_000); seen.read = await unread()
        await say(pest, 'three'); await wait(3000); seen.more = await unread()
        await ann.crash(3000); await say(pest, 'four'); await until(async () => (await ann.look()).heading === 'home', 30_000); await wait(5000); seen.again = await unread()
        await say(friend, 'bye'); await until(async () => (await unread()) === 1, 10_000); seen.friend = await unread(); await ann.enter(room); await wait(1500); await ann.enter(other); await until(async () => !await unread(), 15_000); seen.end = await unread()
        await ask(ann, 'people.block', { user: pest.owner.user, on: false }); await wait(3000); seen.unblocked = await unread(); await ann.enter(room); await wait(2500); seen.shows = (await ann.messages()).map((one) => one.text); await ann.enter(other); await until(async () => !await unread(), 15_000); seen.last = await unread()
        return { there: Boolean(seen.after || seen.read || seen.more || seen.again || seen.end || seen.last || seen.friend !== 1), seen }
      } finally { await ask(ann, 'people.block', { user: pest.owner.user, on: false }) }
    },
  },
  B755: {
    words: 'Somebody changes a message and chooses “Edit” on it once more: the new words are gone',
    async run({ ann, pair }) {
      const mark = `again ${Date.now() % 100_000}`, seen = {}; await ann.enter(pair); await post(ann, pair, mark); await settled(ann); const { event } = (await ann.messages()).findLast((one) => one.text === mark)
      await ann.menu(event, 'Edit'); await wait(300); await ann.field.fill(`${mark} and much more`); await wait(300); await ann.menu(event, 'Edit'); await wait(600); seen.box = await box(ann)
      await ann.button('Save').click(); const says = async () => (seen.says = (await ann.messages()).find((one) => one.event === event)?.text); await until(async () => /much more/.test(await says() ?? ''), 15_000); seen.now = [(await ann.look()).toasts, (await ann.look()).dialogs, await box(ann)]
      return { there: seen.box !== `${mark} and much more` || seen.says !== `${mark} and much more`, seen }
    },
  },
  B756: {
    words: 'Somebody begins to change a message while it’s on its way, and looks into another chat after it has arrived: the change is gone, though the app says that it waits',
    async run({ ann, pair, second }) {
      const mark = `going ${Date.now() % 100_000}`, seen = {}; await ann.enter(pair); await wait(600); ann.engine.line.far = 2500
      const mine = async () => (await ann.messages()).findLast((one) => one.text === mark)
      try {
        await ann.field.fill(mark); await ann.page.keyboard.press('Enter'); await ann.page.locator('.message', { hasText: mark }).last().waitFor({ timeout: 5000 }); await wait(200)
        await ann.page.locator('.message', { hasText: mark }).last().locator('.bubble').click({ button: 'right' }); await ann.page.getByRole('menuitem', { name: 'Edit' }).click(); seen.before = !(await mine())?.event
        await ann.field.fill(`${mark} at nine`)
      } finally { ann.engine.line.far = 0 }
      seen.arrived = Boolean(await until(async () => (await mine())?.event, 20_000)); await wait(800); await ann.enter(second); await ann.enter(pair); await wait(600)
      await ann.menu((await mine()).event, 'Edit'); await wait(500); seen.box = await box(ann); await ann.page.keyboard.press('Escape'); await ann.field.fill('')
      return { there: seen.before && seen.arrived ? seen.box !== `${mark} at nine` : null, seen }
    },
  },
  B757: {
    words: 'Of two people with one name somebody picks one from the list, and looks into another chat or closes the app before sending: nobody is told that they’re mentioned',
    async run({ ann, ben, cleo, second }, c) {
      const seen = {}, all = [ben, cleo], before = await Promise.all(all.map((g) => ask(g, 'account.profile'))), room = await c.together(ann.owner, [ben.owner, cleo.owner], `Twins ${Date.now() % 1000}`)
      const options = () => ann.page.locator('.suggestions button').allInnerTexts(), marks = async (text) => { const row = ann.page.locator('.message', { hasText: text }).last(); await row.waitFor({ timeout: 10_000 }); await wait(800); return row.locator('.mention').count() }
      const pick = async () => { await ann.field.fill(''); await ann.field.pressSequentially('@Marl'); await ann.page.locator('.suggestions button').first().click({ timeout: 5000 }) }
      try {
        for (const g of all) await ask(g, 'account.set_profile', { name: 'Marlow' })
        await ann.enter(room); if (!await until(async () => { await ann.field.fill(''); await ann.field.pressSequentially('@Marl'); await wait(700); return (await options()).length === 2 }, 40_000, 2000)) return { there: null, seen: { options: await options() } }
        await pick(); await ann.field.pressSequentially('one'); await ann.enter(second); await wait(600); await ann.enter(room); await wait(500); await ann.page.keyboard.press('End'); await ann.button('Send').click(); seen.chat = await marks('@Marlow one')
        await pick(); await ann.field.pressSequentially('two'); await wait(1500); await ann.crash(); await until(async () => (await ann.look()).heading === 'home', 30_000); await ann.enter(room); await wait(800); seen.draft = await box(ann); await ann.button('Send').click(); seen.start = await marks('@Marlow two')
        return { there: !seen.chat || !seen.start, seen }
      } finally { for (const [index, g] of all.entries()) await ask(g, 'account.set_profile', { name: before[index]?.name ?? '' }) }
    },
  },
  B758: {
    words: 'A voice message wasn’t sent and stands there while somebody writes: the text box goes away under their fingers',
    async run({ ann, pair }) {
      const seen = {}, { page } = ann; await ann.enter(pair); const engine = await tamper(ann, { 'timeline.send_file': { hold: true, error: { code: 'unknown', message: 'The disk is full.' } } })
      try {
        await ann.button('Record a voice message').click(); await page.getByText('Recording', { exact: true }).waitFor(); await wait(1500); await ann.button('Send voice message').click(); await until(async () => await engine.held() > 0, 8000)
        await ann.field.click(); await page.keyboard.type('See you at'); await engine.honest(); await page.getByText('Not sent', { exact: true }).waitFor({ timeout: 8000 }); await page.keyboard.type(' eight'); await wait(300)
        seen.fields = await ann.field.count(); seen.box = seen.fields ? await box(ann) : null
      } finally { await engine.honest() }
      await ann.button('Throw away').click(); await wait(300); seen.left = await box(ann); await ann.field.fill(''); await wait(1200)
      return { there: seen.box !== 'See you at eight' || seen.left !== 'See you at eight', seen }
    },
  },
  B759: {
    words: 'On a phone somebody puts an emoji in, then the cursor elsewhere, and the next emoji goes to where the first one is',
    async run({ ben, pair }) {
      const seen = {}, { page } = ben; await ben.enter(pair); await ben.field.fill('Hello world')
      await page.evaluate(() => { const real = window.matchMedia.bind(window); window.matchMedia = (query) => query === '(pointer: coarse)' ? { matches: true, addEventListener() {}, removeEventListener() {} } : real(query) })
      const grid = page.locator('.emoji-grid button').first(), pick = async (at) => { await ben.field.click(); await ben.field.evaluate((field, at) => { field.setSelectionRange(at, at); field.blur() }, at); for (let n = 0; n < 3 && !await grid.count(); n++) { await page.getByRole('button', { name: 'Emoji', exact: true }).click(); await wait(400) } await grid.click({ timeout: 5000 }); await wait(300) }
      try { await pick(11); seen.one = await box(ben); await pick(5); seen.two = await box(ben) } finally { await page.keyboard.press('Escape'); await ben.field.fill(''); await wait(800); await ben.reload() }
      return { there: /^Hello world\S/.test(seen.one) ? !/^Hello\S+ world/.test(seen.two) : null, seen }
    },
  },
  B760: {
    words: 'Files are chosen in the system’s window after the text box has gone, because of a warning or another chat: they’re gone without a word',
    async run({ ann, pair, second }, c) {
      const seen = {}; await ann.enter(pair); const opens = ann.page.waitForEvent('filechooser', { timeout: 8000 }); await ann.button('Attach files').click(); const chooser = await opens
      const input = await chooser.element(); await ann.page.evaluate((room) => document.querySelector(`[data-room="${room}"]`).click(), second); await wait(600)
      // The browser takes them as the person’s choice, also when the field isn’t on the page any more.
      await input.evaluate((input) => { const all = new DataTransfer(); all.items.add(new File(['hello'], 'pier.txt', { type: 'text/plain' })); input.files = all.files; input.dispatchEvent(new Event('change', { bubbles: true })) }); await wait(500)
      seen.toasts = (await ann.look()).toasts; await ann.page.locator(`[data-room="${pair}"]`).click(); await wait(800); seen.waits = await ann.page.getByLabel('Caption').count()
      if (seen.waits) await ann.page.getByRole('dialog').getByRole('button', { name: 'Cancel' }).click()
      return { there: !seen.waits, seen }
    },
  },
  B761: {
    words: 'On a slow disk somebody types on and locks the app: the last words aren’t in the draft',
    async run({ ann, pair }) {
      const seen = {}, code = '314159'; await ask(ann, 'app.set_passcode', { passcode: code }); const engine = await tamper(ann, { 'timeline.save_draft': { hold: true } })
      try {
        await ann.enter(pair); await ann.field.fill(''); await ann.field.click(); await ann.page.keyboard.type('We meet'); await until(async () => await engine.held() > 0, 8000); await ann.page.keyboard.type(' at the old mill'); await wait(1500)
        await settings(ann, 'App lock'); await ann.button('Lock now').click({ timeout: 4000 }); await until(async () => (await ann.look()).heading === 'Locked.', 10_000); await engine.honest(); await wait(500)
        await unlock(ann, code); await ann.enter(pair); await wait(600); seen.box = await box(ann); await ann.field.fill(''); await wait(1000)
        return { there: seen.box !== 'We meet at the old mill', seen }
      } finally { await engine.honest().catch(() => {}); if ((await ann.look()).heading === 'Locked.') await unlock(ann, code); await ask(ann, 'app.set_passcode', { passcode: null, current: code }) }
    },
  },
  B762: {
    words: 'A call fills the screen, and somebody writes in the chat that is open behind it: nothing says so',
    async run({ ann, cleo, pair, second }) {
      const seen = {}, mark = `behind ${Date.now() % 10_000}`; await settings(ann, 'Notifications'); await listens(ann); await ann.home()
      try {
        await ann.enter(pair); await ann.button('Voice call').first().click(); await ann.page.locator('section.call').waitFor({ timeout: 20_000 }); await wait(1500); await ann.button('Make the call small').click(); await ann.page.getByTestId('small-call').waitFor({ timeout: 5000 })
        await ann.page.locator(`[data-room="${second}"]`).click(); await wait(1000); await ann.page.getByTestId('small-call').getByRole('button', { name: /Open the call|Show the call|Back to the call|full/i }).first().click({ timeout: 5000 }); await wait(5000)
        await ask(cleo, 'timeline.send', { room: second, text: mark, mentions: [] }); seen.unread = Boolean(await until(async () => (await ann.rooms()).find((one) => one.id === second)?.unread, 15_000)); await wait(1500); seen.notes = await ann.page.evaluate((mark) => window.notes.filter((one) => one.body.includes(mark) || /message/i.test(one.body)).length, mark)
        return { there: seen.unread ? !seen.notes : null, seen }
      } finally { await ann.button('Leave the call').first().click().catch(() => {}); await ann.reload(); await ann.home() }
    },
  },
  B763: {
    words: 'Somebody looks for something in the list, or has scrolled it down, and presses the notification of an invitation: it shows nowhere',
    async run({ ann, cleo, pair }, c) {
      await ann.enter(pair); await settings(ann, 'Notifications'); await listens(ann); await ann.home(); const name = `Asked ${Date.now() % 10_000}`, seen = {}, { page } = ann
      try {
        await page.getByLabel('Search chats and messages').fill('holiday'); await wait(600); await page.evaluate(() => { document.hasFocus = () => false }); await c.move(cleo, 'newgroup', { name, who: [ann.owner.user] })
        seen.came = Boolean(await until(() => page.evaluate(() => window.notes.some((one) => one.body === 'New invitation')), 20_000)); await page.evaluate(() => { document.hasFocus = () => true; window.notes.findLast((one) => one.body === 'New invitation')?.onclick() }); await wait(1000)
        const row = page.getByTestId('invite').filter({ hasText: name }); const view = async () => await row.count() > 0 && row.first().evaluate((one) => { const box = one.getBoundingClientRect(), list = one.closest('.list-scroll').getBoundingClientRect(); return box.top >= list.top - 2 && box.bottom <= list.bottom + 2 })
        seen.searched = await view(); await page.getByLabel('Search chats and messages').fill('')
        await page.setViewportSize({ width: 900, height: 420 }); await wait(300); await page.locator('.list-scroll').evaluate((list) => { list.scrollTop = list.scrollHeight }); seen.hidden = !(await view()); await page.evaluate(() => window.notes.findLast((one) => one.body === 'New invitation')?.onclick()); await wait(800); seen.scrolled = await view()
        return { there: seen.came ? !seen.searched || !seen.scrolled : null, seen }
      } finally { await page.setViewportSize({ width: 1280, height: 800 }); await ann.reload(); await ann.home(); await c.move(ann, 'accept').catch(() => {}) }
    },
  },
  B764: {
    words: 'Two people have two chats, one where the other never came in: “New chat” opens that one, and what is written there doesn’t reach them',
    async run({ ann }, c) {
      const moss = (await c.add(`moss${Date.now() % 1000}`, ['desktop'])).gadgets[0], seen = {}
      // Both begin one while the other is out of reach, and say something there.
      const mine = (await ask(ann, 'rooms.start_chat', { user: moss.owner.user })).room; await ask(ann, 'timeline.open', { room: mine }); await ask(ann, 'timeline.send', { room: mine, text: 'from me', mentions: [] }); await wait(1500)
      await ask(moss, 'rooms.leave', { room: mine }); await wait(1000)
      const theirs = await c.together(ann.owner, [moss.owner]); seen.same = theirs === mine; seen.opens = (await ask(ann, 'rooms.start_chat', { user: moss.owner.user })).room === theirs
      return { there: seen.same ? null : !seen.opens, seen }
    },
  },
  B765: {
    words: 'The menu of a chat in the list is open when somebody presses the notification of another chat: it stays, and “Archive” there means the chat that nobody sees',
    async run({ ann, ben, pair, second }) {
      const seen = {}, mark = `pressed ${Date.now() % 10_000}`; await settings(ann, 'Notifications'); await listens(ann); await ann.home(); await ann.enter(second); await ann.home()
      try {
        await ann.page.evaluate(() => { document.hasFocus = () => false }); await ask(ben, 'timeline.send', { room: pair, text: mark, mentions: [] }); seen.came = Boolean(await until(() => ann.page.evaluate(() => window.notes?.length), 15_000)); if (!seen.came) return { there: null, seen: { ...seen, notes: await ann.page.evaluate(() => typeof window.notes) } }
        await ann.page.locator(`[data-room="${second}"]`).click({ button: 'right' }); await ann.page.getByRole('menuitem', { name: 'Archive' }).waitFor({ timeout: 4000 })
        await ann.page.evaluate(() => { document.hasFocus = () => true; window.notes.at(-1).onclick() }); await wait(800); seen.menus = await ann.page.getByRole('menuitem').count()
        return { there: seen.came ? seen.menus > 0 : null, seen }
      } finally { await ann.page.keyboard.press('Escape'); await ann.reload(); await ann.home() }
    },
  },
  B766: {
    words: 'Somebody mutes a chat on a line where nothing comes back: for a minute and a half nothing shows that it’s muted',
    async run({ ann, second }) {
      const seen = {}, row = ann.page.locator(`[data-room="${second}"]`), bell = () => row.getByLabel('Muted').count(); await ann.home(); ann.engine.line.set('hang')
      try {
        await row.click({ button: 'right' }); await ann.page.getByRole('menuitem', { name: 'Mute' }).click(); seen.on = Boolean(await until(bell, 4000))
      } finally { ann.engine.line.set('good') }
      await wait(2000); await ask(ann, 'rooms.mute', { room: second, on: false }); seen.off = Boolean(await until(async () => !(await bell()), 10_000))
      return { there: !seen.on, seen }
    },
  },
  B767: {
    // A row that is scrolled out of sight isn’t laid out, and has no inner text then.
    words: 'Somebody is mentioned in a group, and then a call starts there: the list doesn’t say any more that they’re mentioned',
    async run({ ann, ben, cleo, second }, c) {
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], `Named, then called ${Date.now() % 1000}`), seen = {}, row = () => ann.page.locator(`[data-room="${room}"] .badge`).textContent({ timeout: 1000 }).catch(() => ''); await ann.enter(second); await wait(4500)
      await ask(cleo, 'timeline.open', { room }); seen.sent = await ask(cleo, 'timeline.send', { room, text: `@${(await ask(ann, 'account.profile')).name ?? 'ann'} please`, mentions: [ann.owner.user] }); seen.row = await until(async () => (await ann.rooms()).find((one) => one.id === room)?.unread, 15_000); seen.entry = (await ann.rooms()).find((one) => one.id === room); await until(async () => (await row()).includes('@'), 15_000); seen.named = await row()
      await cleo.enter(room); await cleo.button('Voice call').first().click(); await cleo.page.locator('section.call').waitFor({ timeout: 20_000 }); await wait(3000); await cleo.button('Leave the call').first().click(); await ann.button('Decline').click({ timeout: 2000 }).catch(() => {}); await wait(2500)
      seen.kind = (await ann.rooms()).find((one) => one.id === room)?.preview?.content.kind; seen.then = await row(); await ann.enter(room); await wait(800); await ann.home()
      return { there: seen.named.includes('@') && seen.kind === 'call' ? !seen.then.includes('@') : null, seen }
    },
  },
  B768: {
    words: 'Two groups with one name and as many people stand in the list, and nothing tells them apart',
    async run({ ann, ben, cleo }, c) {
      const name = `Family ${Date.now() % 1000}`, [one, other] = [await c.together(ann.owner, [ben.owner], name), await c.together(ann.owner, [cleo.owner], `${name} x`)]; await ask(ann, 'rooms.change', { room: other, name }); await ann.home()
      const words = () => Promise.all([one, other].map((room) => ann.page.locator(`[data-room="${room}"] .address`).textContent({ timeout: 800 }).catch(() => ''))), seen = {}; await until(async () => (await words()).every(Boolean), 15_000); seen.words = await words()
      return { there: seen.words.every(Boolean) ? seen.words[0] === seen.words[1] : null, seen }
    },
  },
  B769: {
    words: '“Read” stands under messages that nobody has read, because the other one forwarded something into the chat, or wrote before they came',
    async run({ ann, ben, pair }) {
      const mark = `seen ${Date.now() % 100_000}`, seen = {}, ticks = () => ann.page.locator('.message', { hasText: mark }).last().locator('.read').count(); await ben.home(); await ann.enter(pair); await post(ann, pair, mark); await wait(1000); seen.before = await ticks()
      await ask(ben, 'timeline.open', { room: pair }); await ask(ben, 'timeline.send', { room: pair, text: 'from elsewhere', mentions: [], forwarded: true }); await until(async () => (await ann.messages()).some((one) => one.text.includes('from elsewhere')), 15_000); await wait(1500); seen.passed = await ticks()
      await ben.enter(pair); seen.then = Boolean(await until(ticks, 15_000)); await ben.home()
      return { there: seen.before || !seen.then ? null : seen.passed > 0, seen }
    },
  },
  B770: {
    words: 'Somebody comes into a group and reads it: “Read” stands under what was written before they came, and nobody else has read it',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Came later ${Date.now() % 1000}`), mark = 'before Cleo', seen = {}, ticks = (text) => ann.page.locator('.message', { hasText: text }).last().locator('.read').count(); await ben.home(); await ann.enter(room); await post(ann, room, mark)
      await ask(ann, 'rooms.invite', { room, user: cleo.owner.user }); await until(async () => (await cleo.rooms())?.find((one) => one.id === room)?.invited, 15_000); await ask(cleo, 'rooms.accept', { room }); await wait(2500); await post(ann, room, 'after Cleo'); await cleo.enter(room); seen.after = Boolean(await until(() => ticks('after Cleo'), 15_000)); seen.before = await ticks(mark); await cleo.home()
      await ben.enter(room); seen.ben = Boolean(await until(() => ticks(mark), 15_000)); await ben.home()
      return { there: seen.after && seen.ben ? seen.before > 0 : null, seen }
    },
  },
  B771: {
    words: 'Somebody clicks twice on a button that opens a window, as on everything: it opens and closes again at once',
    async run({ ann, second }) {
      const seen = {}; await ann.enter(second); await ann.button('Chat details').click(); await wait(600); await ann.page.locator('.details .row', { hasText: 'Disappearing messages' }).dblclick({ delay: 30 }); await wait(800); seen.stands = await ann.page.getByRole('dialog').count()
      const box = await ann.page.locator('dialog[open]').last().boundingBox().catch(() => null); if (box) { await ann.page.mouse.click(5, 5); await wait(500) } seen.after = await ann.page.locator('dialog[open]').count()
      return { there: !seen.stands || seen.after > 0, seen }
    },
  },
  B772: {
    words: 'The app locks in the middle of a film that somebody watches without its sound',
    async run({ ann, ben, pair }, c) {
      const code = '161803', seen = {}, { page } = ann; await ask(ann, 'app.set_passcode', { passcode: code }); const skip = (ms) => page.evaluate((ms) => { const now = Date.now; Date.now = () => now() + ms }, ms)
      try {
        await ben.enter(pair); await ben.page.getByTestId('files').setInputFiles(file(c, 'video', `m${Date.now() % 10_000}`)); await ben.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click(); await until(async () => !(await ben.look()).dialogs.length, 20_000); await settled(ben)
        await settings(ann, 'App lock'); await page.getByLabel('Lock after').selectOption('1'); await ann.home(); await ann.enter(pair); await page.locator('.picture-button .play').last().click(); await page.locator('.viewer video').waitFor({ timeout: 15_000 })
        await page.locator('.viewer video').evaluate((film) => { film.muted = true; film.loop = true; return film.play() }); for (let n = 0; n < 5; n++) { await skip(25_000); await wait(1500) } seen.during = (await ann.look()).heading
        if (seen.during !== 'Locked.') { await page.locator('.viewer video').evaluate((film) => film.pause()); await skip(125_000); seen.then = Boolean(await until(async () => (await ann.look()).heading === 'Locked.', 8000)) }
        return { there: seen.during === 'Locked.' ? true : seen.then ? false : null, seen }
      } finally { await ann.reload(); await wait(500); if ((await ann.look()).heading === 'Locked.') await unlock(ann, code); await ask(ann, 'app.set_passcode', { passcode: null, current: code }) }
    },
  },
  B773: {
    words: 'In the question “Open this link?” the right button, a long press or a double click means the message behind it: its menu stands there afterwards, or an answer is begun',
    async run({ ann, ben, pair }) {
      const seen = {}, { page } = ann; await ann.enter(pair); await ask(ben, 'timeline.open', { room: pair }); await ask(ben, 'timeline.send', { room: pair, text: `https://m\u00fcller${Date.now() % 1000}.example/`, mentions: [] }); const link = page.locator('.unclear-link').last(); await until(async () => (await link.count()) > 0, 10_000); await wait(500); await link.click()
      const place = page.locator('dialog[open] b.mono').last(); await place.waitFor({ timeout: 5000 }); await place.click({ button: 'right' }); await place.dblclick(); await wait(400); await page.locator('dialog[open]').getByRole('button', { name: 'Cancel' }).click(); await wait(500)
      seen.menu = await page.getByRole('menuitem').count(); seen.answers = await page.locator('.composer .editing').count(); await page.keyboard.press('Escape'); await ann.home()
      return { there: seen.menu > 0 || seen.answers > 0, seen }
    },
  },
  B774: {
    words: 'Somebody looks for a picture of themselves in the system’s own window, the app locks meanwhile, and the one that they choose is gone without a word',
    async run({ ann }) {
      const seen = {}, code = '271828'; await ask(ann, 'app.set_passcode', { passcode: code })
      try {
        await ann.home(); await ann.button('Settings').last().click(); await wait(500); if (!await ann.button('Change your picture').count()) await ann.page.locator('.settings button').first().click(); const chooser = ann.page.waitForEvent('filechooser', { timeout: 8000 }); await ann.button('Change your picture').click({ timeout: 5000 }); await chooser
        await ask(ann, 'app.lock'); await until(async () => (await ann.look()).heading === 'Locked.', 10_000); await wait(500); await unlock(ann, code); await wait(700); seen.toasts = (await ann.look()).toasts
        return { there: !seen.toasts.some((one) => /weren’t taken over/.test(one.text ?? one)), seen }
      } finally { if ((await ann.look()).heading === 'Locked.') await unlock(ann, code); await ask(ann, 'app.set_passcode', { passcode: null, current: code }); await ann.home() }
    },
  },
  B775: {
    words: 'Enter in the box for one’s own name does nothing, and says nothing',
    async run({ cleo }) {
      const seen = {}, was = (await ask(cleo, 'account.profile')).name ?? ''; await cleo.home(); await cleo.button('Settings').last().click(); await wait(500); if (!await cleo.page.getByLabel('Name', { exact: true }).count()) await cleo.page.locator('.settings button').first().click()
      try {
        const name = cleo.page.getByLabel('Name', { exact: true }); await name.waitFor({ timeout: 5000 }); await wait(1000); await name.fill('Cleo Enters'); await name.press('Enter'); seen.saved = Boolean(await until(async () => (await ask(cleo, 'account.profile')).name === 'Cleo Enters', 8000))
        return { there: !seen.saved, seen }
      } finally { await ask(cleo, 'account.set_profile', { name: was }); await cleo.home() }
    },
  },
  B776: {
    words: 'Somebody looks for a person in the details of a group of 61, and one goes: the box to look in goes away, and what was looked for stays',
    async run({ ann, group }) {
      const seen = {}, { people } = await ask(ann, 'rooms.info', { room: group }), many = [...people, ...Array.from({ length: 61 - people.length }, (_, n) => ({ ...people.find((one) => !one.me), user_id: `@guest${n}:pqc.localhost`, name: `Guest ${n}` }))]; await ann.enter(group)
      const engine = await tamper(ann, { 'rooms.info': { with: { people: many } } })
      try {
        await ann.button('Chat details').click(); const box = ann.page.getByLabel('Find somebody in this group'); await box.waitFor({ timeout: 8000 }); await box.fill('Nobody at all'); await wait(400); await engine.honest(); await ask(ann, 'rooms.change', { room: group, topic: `t${Date.now() % 1000}` }); await wait(2500)
        seen.box = await box.count(); seen.nobody = await ann.page.getByText('Nobody here is called that.').count()
        return { there: seen.nobody ? !seen.box : null, seen }
      } finally { await engine.honest(); await ann.home() }
    },
  },
  B777: {
    words: 'A voice message has played to its end, and “five seconds forward” plays its last moment instead of beginning there',
    async run({ ann, pair }) {
      const seen = {}, { page } = ann; await ann.enter(pair); await ann.button('Record a voice message').click(); await page.getByText('Recording', { exact: true }).waitFor(); await wait(2500); await ann.button('Send voice message').click(); await settled(ann); await wait(1000)
      const sound = page.locator('.sound').last(), play = sound.locator('.sound-play'), shows = () => sound.locator('small').innerText(); await play.click(); await until(async () => (await play.getAttribute('aria-label')) === 'Pause', 5000); await until(async () => /^Play/.test(await play.getAttribute('aria-label')), 10_000, 100); await wait(300)
      await page.evaluate(() => { window.spots = []; const { set, get } = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'currentTime'); Object.defineProperty(HTMLMediaElement.prototype, 'currentTime', { configurable: true, get, set(at) { window.spots.push(at); set.call(this, at) } }) })
      await play.focus(); await page.keyboard.press('ArrowLeft'); await wait(300); seen.spots = await page.evaluate(() => window.spots); seen.shows = await shows(); await ann.reload()
      return { there: seen.spots.length ? seen.spots[0] > 0.5 : null, seen }
    },
  },
  B778: {
    words: 'The only admin leaves a group while the line is bad, and is gone once it’s back: nobody in the group has the rights of an admin any more',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], `Nobody in charge ${Date.now() % 1000}`), seen = {}, people = async () => (await ask(cleo, 'rooms.info', { room })).people ?? []
      if (!await until(async () => (await people()).length === 3, 20_000)) return { there: null, seen: 'not three' }
      await wait(1500); ann.engine.line.refuse = /m\.room\.power_levels|\/leave(\?|$)/
      try { const leaves = ask(ann, 'rooms.leave', { room }); await wait(14_000); ann.engine.line.refuse = undefined; seen.left = (await leaves).error ?? true } finally { ann.engine.line.refuse = undefined }
      seen.gone = Boolean(await until(async () => (await people()).length === 2, 45_000, 1000)); await wait(1500); seen.admins = (await people()).filter((one) => one.admin).length
      return { there: seen.gone ? !seen.admins : null, seen }
    },
  },
  B779: {
    words: 'The date of somebody’s device is three days off: nobody else is in a call there, no call rings, and messages go on disappearing after an admin has switched that off',
    async run({ ann }, c) {
      const mia = (await c.add('mia', ['phone'])).gadgets[0], room = await c.together(ann.owner, [mia.owner]), seen = {}; await wait(9000)
      // By then the device knows from before what time it is at the server. If its date was wrong from the first start on, it doesn’t.
      for (const days of [-3, 3]) {
        const one = seen[days] = {}; await ask(ann, 'rooms.change', { room, disappearing: 300 }); await wait(2500); await mia.engine.kill(); mia.engine.clock(days * 86_400)
        // The app and its engine go by the same wrong clock.
        await mia.page.addInitScript((off) => { const Real = window.RealDate ??= Date; window.Date = class extends Real { constructor(...rest) { rest.length ? super(...rest) : super(Real.now() + off) } static now() { return Real.now() + off } } }, days * 86_400_000)
        await mia.engine.up(); await mia.reload(); await until(async () => (await mia.look()).heading === 'home', 60_000); await wait(1500)
        await ask(ann, 'rooms.change', { room, disappearing: 0 }); await until(async () => !(await ask(mia, 'rooms.info', { room })).disappearing, 20_000); one.seconds = (await ask(mia, 'rooms.info', { room })).disappearing ?? null
        await ann.enter(room); await ann.button('Voice call').first().click(); one.rang = Boolean(await until(() => mia.page.getByTestId('incoming').isVisible(), 12_000))
        one.others = ((await ask(mia, 'calls.members', { room })).members ?? []).length; if (one.rang) { await mia.button('Answer').first().click(); one.talks = Boolean(await until(async () => (await ann.look()).call === 'on' && (await mia.look()).call === 'on', 20_000)) }
        for (const g of [ann, mia]) await g.button('Leave the call').first().click({ timeout: 3000 }).catch(() => {}); await ann.home(); await wait(2000)
      }
      mia.engine.clock(0); return { there: Object.values(seen).some((one) => one.seconds || !one.rang || !one.others || !one.talks), seen }
    },
  },
  B780: {
    words: 'The server is there but fails each time somebody’s app asks for news: the app asks again every moment, and says “offline” and “online” in turn',
    async run({ ann }) {
      const seen = {}; await ann.home(); await ann.page.evaluate(() => { const ear = window.ear; let online = ear.online; window.turns = []; Object.defineProperty(ear, 'online', { configurable: true, get: () => online, set: (now) => { if (now !== online) window.turns.push(now); online = now } }) })
      try {
        ann.engine.line.set('nolist'); await until(async () => ann.engine.line.counts.nolist, 40_000); await wait(25_000); const before = ann.engine.line.counts.nolist ?? 0; await wait(30_000); seen.asked = (ann.engine.line.counts.nolist ?? 0) - before; seen.turns = await ann.page.evaluate(() => window.turns); seen.says = await ann.page.evaluate(() => window.ear.online)
      } finally { ann.engine.line.set('good') }
      seen.back = Boolean(await until(() => ann.page.evaluate(() => window.ear.online === 'online'), 40_000))
      return { there: !seen.back || seen.asked > 24 || seen.turns.filter((one) => one === 'online').length > 2 || seen.says === 'online', seen }
    },
  },
  B781: {
    words: 'It rings, and the person blocks the caller on another device: this one rings on, and then speaks of a missed call',
    async run({ ann }, c) {
      const una = (await c.add('una', ['desktop', 'phone'])).gadgets, room = await c.together(ann.owner, [una[0].owner]), seen = {}; await una[0].home(); await ann.enter(room); await ann.button('Voice call').first().click()
      try {
        seen.rang = Boolean(await until(() => una[0].page.getByTestId('incoming').isVisible(), 15_000)); if (!seen.rang) return { there: null, seen }
        await ask(una[1], 'people.block', { user: ann.owner.user, on: true }); const from = Date.now(); seen.stops = await until(async () => !(await una[0].page.getByTestId('incoming').count()), 15_000) ? Date.now() - from : null; await wait(500); seen.says = (await una[0].look()).toasts.map((one) => one.text ?? one)
        return { there: seen.stops === null || seen.stops > 8000 || seen.says.some((one) => /Missed call/.test(one)), seen }
      } finally { await ann.button('Leave the call').first().click({ timeout: 3000 }).catch(() => {}); await ask(una[1], 'people.block', { user: ann.owner.user, on: false }); await ann.home() }
    },
  },
  B782: {
    words: 'An admin switches the disappearing off and isn’t an admin any more: on a device that was away, messages go on disappearing',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], `Stays now ${Date.now() % 1000}`), seen = {}, seconds = async () => (await ask(cleo, 'rooms.info', { room })).disappearing ?? null
      await ask(ann, 'rooms.set_role', { room, user: ben.owner.user, admin: true }); await ask(ann, 'rooms.change', { room, disappearing: 300 }); if (!await until(async () => (await seconds()) === 300, 20_000)) return { there: null, seen: 'never set' }
      await until(async () => ((await ask(ben, 'rooms.info', { room })).people ?? []).filter((one) => one.admin).length === 2, 20_000); await cleo.engine.kill()
      try { seen.off = (await ask(ben, 'rooms.change', { room, disappearing: 0 })).error ?? true; await wait(1500); seen.role = (await ask(ann, 'rooms.set_role', { room, user: ben.owner.user, admin: false })).error ?? true; await wait(1000) } finally { await cleo.engine.up(); await cleo.reload() }
      await until(async () => (await cleo.look()).heading === 'home', 60_000); await until(async () => !(await seconds()), 15_000); seen.seconds = await seconds()
      return { there: Boolean(seen.seconds), seen }
    },
  },
  B783: {
    words: 'Two admins rename a group at the same moment: in the group it has the one name, and whoever is asked into it reads the other one',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Two names ${Date.now() % 1000}`), seen = {}, called = async (g) => (await ask(g, 'rooms.list')).rooms?.find((one) => one.id === room)?.name
      await ask(ann, 'rooms.set_role', { room, user: ben.owner.user, admin: true }); if (!await until(async () => ((await ask(ben, 'rooms.info', { room })).people ?? []).filter((one) => one.admin).length === 2, 20_000)) return { there: null, seen: 'one admin' }
      // The server has Ann's first, and its answer takes longer.
      ann.engine.line.late = { path: /m\.room\.name/, ms: 4000 }
      try { const first = ask(ann, 'rooms.change', { room, name: 'The first name' }); await wait(1200); await ask(ben, 'rooms.change', { room, name: 'The second name' }); await first } finally { ann.engine.line.late = undefined }
      await wait(13_000); seen.ann = await called(ann); seen.ben = await called(ben); await ask(ann, 'rooms.invite', { room, user: cleo.owner.user }); await until(() => called(cleo), 20_000); seen.asked = await called(cleo); await ask(cleo, 'rooms.leave', { room })
      return { there: seen.ann !== seen.ben || seen.asked !== seen.ann, seen }
    },
  },
  B784: {
    words: 'Somebody calls, and their own line breaks for a moment while it rings: the call ends, and the other one reads of a missed call',
    async run({ ann, ben, pair }, c) {
      const seen = {}; await ben.home(); await ann.enter(pair); await ann.button('Voice call').first().click()
      try {
        seen.rang = Boolean(await until(() => ben.page.getByTestId('incoming').isVisible(), 15_000)); if (!seen.rang) return { there: null, seen }
        await wait(1500); await c.world.restartMedia(); await wait(12_000); seen.call = (await ann.look()).call; seen.says = (await ann.look()).toasts.map((one) => one.text ?? one); seen.rings = await ben.page.getByTestId('incoming').isVisible()
        if (seen.rings) { await ben.button('Answer').first().click(); seen.talks = Boolean(await until(async () => (await ann.look()).call === 'on' && (await ben.look()).call === 'on', 25_000)) }
        return { there: !seen.rings || !seen.talks, seen }
      } finally { for (const g of [ann, ben]) await g.button('Leave the call').first().click({ timeout: 3000 }).catch(() => {}); await ann.home() }
    },
  },
  B785: {
    words: 'One gives up calling, the other one calls back within ten seconds and nobody answers: the chat hides the first call, and says of neither that it was missed',
    async run({ ann, ben, pair }) {
      const seen = {}; for (const g of [ann, ben]) await g.enter(pair); const calls = async (g) => (await g.page.locator('.call-note').allInnerTexts()).slice(-2); await wait(3000); const before = await ann.page.locator('.call-note').count()
      await ann.button('Voice call').first().click(); await wait(3000); await ann.button('Leave the call').first().click(); await until(async () => !(await ben.page.getByTestId('incoming').count()), 10_000); await wait(600)
      await ben.button('Voice call').first().click(); await wait(4000); await ben.button('Leave the call').first().click(); for (const g of [ann, ben]) await until(async () => (await g.page.locator('.call-note').count()) >= before + 2, 20_000); await wait(1000)
      seen.more = (await ann.page.locator('.call-note').count()) - before; seen.ann = await calls(ann); seen.ben = await calls(ben); return { there: seen.more !== 2 || !/missed/i.test(seen.ann.at(-1)) || !/no answer/i.test(seen.ben.at(-1)) || !/no answer/i.test(seen.ann[0]), seen }
    },
  },
  B786: {
    words: 'The server gives no list of devices once: the page turns its wheel for good, and nothing can be pressed',
    async run({ ann }) {
      const seen = {}; await settings(ann, 'Notifications'); await ann.button('Back to settings').click(); const engine = await tamper(ann, { 'trust.devices': { error: { code: 'server', message: 'The server is in trouble.' } } })
      try { await ann.page.locator('.settings button', { hasText: 'Devices' }).first().click(); await wait(1500); seen.again = await ann.button('Try again').count(); await engine.honest(); if (seen.again) await ann.button('Try again').click(); seen.list = Boolean(await until(() => ann.page.locator('.settings .card').count(), 6000)) } finally { await engine.honest(); await ann.home() }
      return { there: !seen.list, seen }
    },
  },
  B787: {
    words: 'The line breaks while somebody makes a new recovery key: “Look at your chats until there’s a connection” does nothing',
    async run({ ann }) {
      const seen = {}; await ann.home(); const engine = await tamper(ann, { 'trust.create_recovery': { error: { code: 'recovery', message: 'The recovery key couldn’t be set up.' } } })
      try {
        await ann.button('Settings').last().click(); await wait(400); await ann.page.locator('.settings button', { hasText: 'Account' }).first().click(); await ann.page.locator('.settings button', { hasText: 'Make a new recovery key' }).click(); await wait(300)
        const password = ann.page.getByLabel('Your password'); if (await password.count()) { await password.fill(PASSWORD); await ann.button('Go on').click() }
        await ann.button('Create recovery key').click(); await wait(1000); ann.engine.line.set('cut'); await until(() => ann.page.evaluate(() => window.ear.online === 'offline'), 40_000); await wait(500)
        const link = ann.button('Look at your chats until there’s a connection'); seen.link = await link.count(); if (seen.link) await link.first().click(); await wait(1000); seen.chats = await ann.page.locator('.chat-list').count(); seen.key = await ann.page.getByText('Make a recovery key.').count()
      } finally { ann.engine.line.set('good'); await engine.honest(); await ann.reload(); await until(async () => (await ann.look()).heading === 'home', 30_000) }
      return { there: seen.link ? !seen.chats || seen.key > 0 : null, seen }
    },
  },
  B788: {
    words: 'Somebody presses the wrong chat in “Forward to” and closes the window while the photo is still being fetched: it’s forwarded all the same',
    async run({ ann, ben }, c) {
      const seen = {}, room = await c.together(ann.owner, [ben.owner], `Not there ${Date.now() % 1000}`), from = await c.together(ann.owner, [ben.owner], `From here ${Date.now() % 1000}`); await ann.enter(from)
      await ann.page.getByTestId('files').setInputFiles(file(c, 'photo', 'fwd')); await ann.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click(); const event = await until(async () => (await ann.messages()).findLast((one) => one.file && one.event)?.event, 20_000); if (!event) return { there: null, seen: 'not sent' }
      // The photo is there only after they have closed the window.
      await ann.page.evaluate(() => { const real = window.fetch; window.slow = 0; window.fetch = (...all) => String(all[0]?.url ?? all[0]).startsWith('blob:') ? (window.slow++, new Promise((then) => setTimeout(then, 2500)).then(() => real(...all))) : real(...all); window.fastAgain = () => { window.fetch = real } })
      try {
        await ann.menu(event, 'Forward'); const dialog = ann.page.getByRole('dialog', { name: 'Forward to' }); await dialog.locator('.person', { hasText: 'Not there' }).first().click(); await wait(600); await ann.page.keyboard.press('Escape'); await wait(5000); seen.slow = await ann.page.evaluate(() => window.slow)
        seen.there = ((await ask(ben, 'timeline.open', { room })).items ?? []).filter((one) => one.kind === 'message').length; seen.says = (await ann.look()).toasts.map((one) => one.text ?? one)
      } finally { await ann.page.evaluate(() => window.fastAgain()); await ann.home() }
      return { there: seen.slow ? seen.there > 0 || seen.says.some((one) => /On its way/.test(one)) : null, seen }
    },
  },
  B789: {
    words: 'An answer that begins with “> <” loses its first lines for everybody, the writer included',
    async run({ ann, ben, pair }) {
      const seen = {}; await ann.enter(pair); await ask(ann, 'timeline.open', { room: pair }); await ask(ann, 'timeline.send', { room: pair, text: `look ${Date.now()}`, mentions: [] }); const event = await until(async () => (await ann.messages()).at(-1)?.event, 15_000)
      const text = `> <b>Hi</b> ${Date.now()}\nWhy is this bold?`; await ask(ann, 'timeline.send', { room: pair, text, reply_to: event, mentions: [] }); const last = async (g) => (await ask(g, 'timeline.open', { room: pair })).items?.findLast((one) => one.kind === 'message')?.text
      await wait(1500); await until(async () => /^Why|Why is/.test(await last(ben)), 20_000); seen.ann = await last(ann); seen.ben = await last(ben); return { there: seen.ann !== text || seen.ben !== text, seen }
    },
  },
  B790: {
    words: 'Without a connection, somebody corrects an answer that still waits: the one who is answered doesn’t hear that it was for them',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], `Meant for you ${Date.now() % 1000}`), seen = {}; await ask(ben, 'timeline.open', { room }); await ask(ben, 'timeline.send', { room, text: 'who comes along?', mentions: [] }); await ann.enter(room)
      const event = await until(async () => (await ann.messages()).find((one) => one.text === 'who comes along?')?.event, 15_000); await ben.home(); ann.engine.line.set('cut')
      try {
        await ann.menu(event, 'Reply'); await ann.field.fill('I doo'); await ann.field.press('Enter'); await wait(800); const waits = ann.page.locator('.bubble', { hasText: 'I doo' }).last(); await waits.click({ button: 'right' }); await ann.page.locator('.menu').getByText('Edit', { exact: true }).click(); await ann.field.fill('I do'); await ann.field.press('Enter'); await wait(800)
      } finally { ann.engine.line.set('good') }
      seen.came = Boolean(await until(async () => (await ben.rooms())?.find((one) => one.id === room)?.preview?.content.text === 'I do', 45_000)); await wait(1000); seen.mentions = (await ask(ben, 'timeline.open', { room })).items?.findLast((one) => one.text === 'I do')?.mentions?.length ?? 0
      return { there: seen.came ? !seen.mentions : null, seen }
    },
  },
  B791: {
    words: 'Without a connection, a message is forwarded: until it’s sent it stands there as one’s own words',
    async run({ ann, pair }) {
      const seen = {}; await ann.enter(pair); ann.engine.line.set('cut'); const text = `passed on ${Date.now()}`
      try { await wait(500); await ask(ann, 'timeline.send', { room: pair, text, forwarded: true, mentions: [] }); await wait(1500); const bubble = ann.page.locator('.message', { hasText: text }).last(); seen.stands = await bubble.count(); seen.says = /Forwarded/.test(await bubble.innerText()) } finally { ann.engine.line.set('good') }
      await until(async () => (await ann.messages()).at(-1)?.event, 40_000); return { there: seen.stands ? !seen.says : null, seen }
    },
  },
  B792: {
    words: 'Somebody corrects one letter in a long message that is still waiting: “This is too long for one message”',
    async run({ ann, pair }) {
      const seen = {}, text = 'అ'.repeat(9000), failed = () => ask(ann, 'timeline.open', { room: pair }).then(({ items }) => items.findLast((one) => one.own && one.kind === 'message')); await ann.enter(pair); ann.engine.line.set('cut')
      try { await wait(500); await ask(ann, 'timeline.send', { room: pair, text, mentions: [] }); await wait(1000); const one = await failed(); seen.waits = Boolean(one?.transaction && !one.event); seen.edit = (await ask(ann, 'timeline.edit', { room: pair, event: null, transaction: one.transaction, text: `${text}!`, mentions: [], began: text })).error ?? true; await wait(800); seen.now = (await failed())?.text?.length } finally { ann.engine.line.set('good') }
      await until(async () => (await failed())?.event, 40_000); return { there: seen.waits ? seen.edit !== true || seen.now !== 9001 : null, seen }
    },
  },
  B793: {
    words: 'An admin without a connection takes somebody out of a group: it counts at once, and the app says that the server can’t be reached. And looking for a person on another server says that the search didn’t work',
    async run({ ann, ben, cleo }, c) {
      const seen = {}, { page } = ann, room = await c.together(ann.owner, [ben.owner, cleo.owner], `Out at once ${Date.now() % 1000}`); await ann.enter(room); await wait(1500)
      if (!(await ann.look()).details) await ann.button('Chat details').click(); const row = page.locator('.details .person', { hasText: 'Ben' }); await row.waitFor({ timeout: 10_000 })
      try {
        ann.engine.line.set('cut'); await wait(500); await row.click(); await page.getByRole('menuitem', { name: 'Remove from group' }).click(); await page.getByRole('dialog').getByRole('button', { name: 'Remove', exact: true }).click()
        seen.said = await until(async () => (await ann.look()).toasts.map((one) => one.text).find((one) => /reached|connection/.test(one)), 60_000)
      } finally { ann.engine.line.set('good') }
      await page.keyboard.press('Escape'); await ann.home(); await page.keyboard.press('Control+n'); await page.getByRole('dialog').locator('input').first().fill('@mia:elsewhere.example')
      seen.title = await until(async () => (await page.getByRole('dialog').innerText()).match(/The search didn’t work|You can’t write to this person/)?.[0], 15_000); await page.keyboard.press('Escape')
      return { there: !seen.said || !seen.title ? null : !/ is out of /.test(seen.said) || /didn’t work/.test(seen.title), seen }
    },
  },
  B794: {
    words: 'Someone deletes their account: the question only speaks of this device, and afterwards nothing says that it’s deleted',
    async run(_, c) {
      const g = (await c.add(`del${Date.now() % 100_000}`, ['desktop'])).gadgets[0], { page } = g, seen = {}
      await settings(g, 'Account'); await page.getByText('Delete account').first().click(); const box = page.getByRole('dialog').last(); seen.asks = (await box.innerText()).slice(0, 200)
      await box.getByLabel('Your password').fill(PASSWORD); await g.button('Delete for good').click()
      seen.said = await until(async () => (await page.locator('.toast').allInnerTexts()).find((one) => /is deleted/.test(one)), 20_000)
      return { there: !/other devices/.test(seen.asks) || !seen.said, seen }
    },
  },
  B795: {
    words: 'Someone reads further up and has the menu of a message open when the connection comes back after a while: the menu closes under their finger',
    async run({ ann, ben }, c) {
      const room = await longChat(c, ann, ben, 'Held menu', 120), seen = {}; await ann.enter(room); await until(async () => (await ann.messages()).length > 20, 10_000); await wait(1000)
      for (let n = 0; n < 5; n++) { await ann.page.locator('.timeline').hover(); await ann.page.mouse.wheel(0, -900); await wait(250) }
      const before = await reading(ann); await ann.page.locator('.bubble', { hasText: before.text }).first().click({ button: 'right' }); const menu = ann.page.locator('.menu'); await menu.waitFor()
      ann.engine.line.set('cut'); await wait(1500); await sayMany(ben, room, 'Meanwhile', 160); ann.engine.line.set('good')
      if (!await until(async () => /^Meanwhile/.test((await ann.rooms())?.find((one) => one.id === room)?.preview?.content.text ?? ''), 45_000)) return { there: null, seen: 'no news' }
      await wait(3000); seen.stands = await menu.count()
      // What is picked there still goes to that message.
      if (seen.stands) { await menu.getByRole('menuitem', { name: 'React with 👍' }).click(); seen.came = Boolean(await until(async () => (await wholeChat(ben, room)).some((one) => one.text === before.text && JSON.stringify(one.reactions ?? '').includes('👍')), 15_000)) }
      return { there: !seen.stands || !seen.came, seen }
    },
  },
  B796: {
    words: 'The answer to “Create group” gets lost, and the group is there all the same. Somebody makes another one with other people right after that: the first one disappears',
    async run({ ann, ben, cleo }) {
      const n = Date.now() % 10000, [first, second] = [`Family ${n}`, `Work ${n}`], seen = {}, has = async (g, name) => (await g.rooms())?.some((one) => one.name === name)
      const { line } = ann.engine; line.set('unheard'); const lost = line.counts.unheard ?? 0
      const made = ask(ann, 'rooms.start_group', { name: first, people: [ben.owner.user] }); await until(async () => (line.counts.unheard ?? 0) > lost, 10_000, 20); line.set('cut'); seen.said = (await made).error ?? null; line.set('good')
      // On a slow machine the news of the group is there before the line is cut, and then nothing got lost.
      if (!await until(() => has(ann, first), 30_000)) return { there: null, seen }
      seen.second = (await ask(ann, 'rooms.start_group', { name: second, people: [cleo.owner.user] })).room ?? null; await until(() => has(ann, second), 10_000); await wait(3000)
      Object.assign(seen, { stays: await has(ann, first), asked: await has(ben, first) }); return { there: !seen.second ? null : !seen.stays || !seen.asked, seen }
    },
  },
  B797: {
    words: 'Someone taps a quote and presses the arrow to the end right after that: a second later they’re taken up to the quoted message again',
    async run({ ann, ben }, c) {
      const room = await longChat(c, ann, ben, 'Up and down', 60), seen = {}; await wait(800)
      const event = (await ask(ben, 'timeline.open', { room })).items.find((one) => one.text === 'Idea 25')?.event; await ask(ben, 'timeline.send', { room, text: 'about that one', reply_to: event, mentions: [] })
      const quote = ann.page.locator('.message').last().locator('.quoted'); if (!event || !await until(async () => quote.count(), 15_000)) return { there: null, seen: { event } }
      const below = () => ann.page.evaluate(() => { const view = document.querySelector('.timeline'); return Math.round(view.scrollHeight - view.scrollTop - view.clientHeight) })
      await wait(600); await quote.click(); await ann.page.locator('.to-end').click({ timeout: 4000 }); seen.pressed = true; await wait(2500); seen.below = await below(); return { there: seen.below > 60, seen }
    },
  },
  B798: {
    words: 'An older message of the chat that is open is changed and names its reader: the “@” stays in the list for as long as they look at it',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Named ${Date.now() % 1000}`), seen = {}, mentions = async () => (await ben.rooms())?.find((one) => one.id === room)?.mentions
      await ask(ann, 'timeline.open', { room }); await ask(ann, 'timeline.send', { room, text: 'who can come', mentions: [] }); await ask(ann, 'timeline.send', { room, text: 'on Sunday', mentions: [] }); await ben.enter(room)
      const event = await until(async () => { const all = await ben.messages(); return all.at(-1)?.text === 'on Sunday' && all.find((one) => one.text === 'who can come')?.event }, 15_000); await wait(1500)
      const named = until(async () => (await mentions()) > 0, 15_000, 30); await ask(ann, 'timeline.edit', { room, event, text: `@${ben.owner.name} can you come`, mentions: [ben.owner.user] })
      await until(async () => (await ben.messages()).some((one) => /can you come/.test(one.text)), 15_000); await wait(4000); seen.mentions = await mentions(); seen.named = Boolean(await named)
      return { there: !seen.named && !seen.mentions ? null : seen.mentions > 0, seen }
    },
  },
  B799: {
    words: 'Someone stands far up in a chat, and presses the notification of its new messages: nothing moves',
    async run({ ann, ben }, c) {
      const room = await longChat(c, ann, ben, 'Far up', 230), seen = {}; await settings(ann, 'Notifications'); await listens(ann); await ann.home(); await ann.enter(room); await wait(1000)
      try {
        // Through a quote: then only what is around the old message is drawn.
        const old = await ask(ben, 'timeline.search', { query: 'Idea 12', room }), event = (old.results ?? []).find((one) => JSON.stringify(one).includes('"Idea 12"'))?.event
        if (!event) return { there: null, seen: { old: JSON.stringify(old).slice(0, 300) } }
        await ask(ben, 'timeline.open', { room }); await ask(ben, 'timeline.send', { room, text: 'about that one', reply_to: event, mentions: [] }); const quote = ann.page.locator('.message').last().locator('.quoted')
        if (!await until(async () => quote.count(), 15_000)) return { there: null, seen: 'no quote' }
        await wait(600); await quote.click(); await until(async () => /^Idea \d\d?$/.test((await reading(ann)).text ?? ''), 30_000); await wait(1500)
        seen.before = await reading(ann); await ann.page.evaluate(() => { document.hasFocus = () => false }); await sayMany(ben, room, 'Fresh', 4)
        if (!await until(() => ann.page.evaluate(() => window.notes.length), 15_000)) return { there: null, seen: { ...seen, no: 'notification' } }
        await wait(2500); seen.notes = await ann.page.evaluate(() => window.notes.map((one) => one.body)); await ann.page.evaluate(() => { delete document.hasFocus; window.notes.at(-1)?.onclick() }); await wait(3000); seen.after = await reading(ann)
        seen.shows = await ann.page.evaluate(() => { const view = document.querySelector('.timeline').getBoundingClientRect(); return [...document.querySelectorAll('.bubble')].some((one) => /^Fresh/.test(one.innerText) && one.getBoundingClientRect().top < view.bottom && one.getBoundingClientRect().bottom > view.top) })
        return { there: !seen.shows, seen }
      } finally { await ann.page.evaluate(() => { delete document.hasFocus }); await ann.home() }
    },
  },
  B800: {
    words: 'Somebody mistypes the password under “Someone saw my recovery key” on a slow line: they hear of it only when the whole backup has come',
    async run(_, c) {
      const g = (c.people.vera ?? await c.add('vera', ['phone'])).gadgets[0], began = Date.now(); g.engine.line.late = { path: /\/room_keys\/keys/, ms: 25_000 }
      try { const answer = await ask(g, 'trust.start_over', { password: 'not that one 12' }), took = Date.now() - began; return { there: !answer?.error ? null : took > 12_000, seen: { code: answer?.code, took } } } finally { g.engine.line.late = null }
    },
  },
  B801: {
    words: 'Somebody signs in on a new device and out again without approving it: it warns of messages that nobody could open again, and there are none',
    async run(_, c) {
      const vera = c.people.vera ?? await c.add('vera', ['phone']), one = await c.another(vera, 'small', `vera-new-${Date.now() % 1000}`, false)
      const now = await ask(one, 'account.unsent'); await one.close(); return { there: now.keys_behind === undefined ? null : now.keys_behind, seen: now }
    },
  },
  B802: {
    words: 'The app was started anew since the sign-in, and then the device is removed on another one: the page that asks for the sign-in has forgotten the server',
    async run(_, c) {
      const wim = c.people.wim ?? await c.add('wim', ['phone', 'desktop']), [first, second] = wim.gadgets, seen = {}; await second.crash(300); await until(async () => (await second.look()).heading === 'home', 40_000)
      const device = (await ask(second, 'trust.devices')).devices.find((one) => one.this).id; seen.gone = (await ask(first, 'trust.remove_device', { device, password: PASSWORD })).error ?? true
      const field = second.page.getByLabel('Server'); if (!await until(async () => field.count(), 40_000)) return { there: null, seen: { ...seen, ...await second.look() } }
      await wait(800); seen.server = await field.inputValue(); await c.signIn(second); return { there: !seen.server, seen }
    },
  },
  B803: {
    words: 'A reaction waits for the connection, and its reader signs out of their only device meanwhile: the app tries to send it without a pause',
    async run({ ann }, c) {
      const xavi = c.people.xavi ?? await c.add('xavi', ['phone']), [his] = xavi.gadgets, room = await c.together(ann.owner, [xavi]), seen = {}, { line } = ann.engine
      await ask(his, 'timeline.open', { room }); await ask(his, 'timeline.send', { room, text: 'see you', mentions: [] }); await ask(ann, 'timeline.open', { room })
      const event = await until(async () => (await ask(ann, 'timeline.open', { room })).items?.find((one) => one.text === 'see you')?.event, 20_000); if (!event) return { there: null, seen: 'nothing came' }
      line.set('cut'); await wait(1500); seen.reacted = (await ask(ann, 'timeline.react', { room, event, key: '👍' })).error ?? true; seen.out = (await ask(his, 'account.logout', {})).error ?? true; await wait(1500)
      line.set('good'); await wait(8000); const before = line.counts.asked; await wait(10_000); seen.asked = line.counts.asked - before; return { there: seen.asked > 60, seen }
    },
  },
  B804: {
    words: 'Somebody changes their password without a connection: the app says that the server didn’t say whether it’s changed, and nothing ever went there',
    async run({ ann }) {
      const { page } = ann, seen = {}; ann.engine.line.set('cut')
      try {
        if (!await until(() => page.evaluate(() => window.ear.online === 'offline'), 40_000)) return { there: null, seen: 'not offline' }
        await settings(ann, 'Account'); await page.getByLabel('Password now').fill(PASSWORD); await page.getByLabel('New password').fill('the words of day 1'); await page.getByLabel('Again').fill('the words of day 1'); await ann.button('Change password').click()
        seen.said = await until(async () => (await page.locator('.settings .field-error, .settings [role=alert]').allTextContents()).join(' ') || null, 30_000); return { there: !seen.said ? null : /didn’t say/.test(seen.said), seen }
      } finally { ann.engine.line.set('good'); await ann.home() }
    },
  },
  B805: {
    words: 'Somebody looks for the chat to forward a message to, and its time is over: the window goes without a word',
    async run({ ann, ben }, c) {
      const room = await c.together(ben.owner, [ann.owner], `Short time ${Date.now() % 1000}`), seen = {}, text = `soon over ${Date.now()}`, dialog = ann.page.getByRole('dialog', { name: 'Forward to' }); await ask(ben, 'rooms.change', { room, disappearing: 30 }); await ann.enter(room); await wait(1500)
      await ask(ben, 'timeline.send', { room, text, mentions: [], disappearing: 30 }); const event = await until(async () => (await ann.messages()).find((one) => one.text === text)?.event, 15_000); if (!event) return { there: null, seen: 'it didn’t come' }
      await ann.menu(event, 'Forward'); seen.opened = Boolean(await until(async () => await dialog.count(), 5000)); let said = ''; seen.went = Boolean(await until(async () => { said ||= (await ann.look()).toasts.map((one) => one.text).find((one) => /isn’t here any more/.test(one)) ?? ''; return !await dialog.count() }, 60_000, 200))
      said ||= await until(async () => (await ann.look()).toasts.map((one) => one.text).find((one) => /isn’t here any more/.test(one)), 2000, 200) || ''; seen.said = said; await ann.home()
      return { there: seen.opened && seen.went ? !said : null, seen }
    },
  },
  B806: {
    words: 'A voice message waits as an answer, and what it answers is deleted meanwhile: the line “Reply to” goes, but it’s sent as an answer to it all the same',
    async run({ ann, ben, second }, c) {
      const room = await c.together(ben.owner, [ann.owner], `Nothing to answer ${Date.now() % 1000}`), seen = {}, text = `a question ${Date.now()}`, { page } = ann; await ann.enter(room); await ask(ben, 'timeline.open', { room }); await ask(ben, 'timeline.send', { room, text, mentions: [] })
      const event = await until(async () => (await ann.messages()).find((one) => one.text === text)?.event, 15_000); if (!event) return { there: null, seen: 'it didn’t come' }
      await ann.menu(event, 'Reply'); await ann.button('Record a voice message').click(); await page.locator('.recording').waitFor({ timeout: 20_000 }); await wait(2200); await page.locator(`[data-room="${second}"]`).click(); await wait(1500); await page.locator(`[data-room="${room}"]`).click()
      const send = ann.button('Send voice message'); seen.waits = Boolean(await until(async () => await send.count(), 10_000)); await wait(800); await ask(ben, 'timeline.delete', { room, event }); await until(async () => !(await ann.messages()).some((one) => one.text === text), 15_000); await wait(1500)
      await send.click({ timeout: 5000 }).catch(() => {}); const voice = await until(async () => (await ask(ben, 'timeline.open', { room })).items?.find((one) => one.file), 20_000); seen.answers = voice ? voice.reply_to ?? voice.reply ?? null : 'nothing came'; await ann.home()
      return { there: seen.waits && voice ? Boolean(seen.answers) : null, seen }
    },
  },
  B807: {
    words: 'Somebody is taken out of a group where a voice message of theirs waits: nobody says what became of it, and closing the app asks about it for good',
    async run({ ann, ben, second }, c) {
      const room = await c.together(ben.owner, [ann.owner], `Out of it ${Date.now() % 1000}`), seen = {}, { page } = ann; await ann.enter(room); await ann.button('Record a voice message').click(); await page.locator('.recording').waitFor({ timeout: 20_000 }); await wait(2200); await page.locator(`[data-room="${second}"]`).click()
      seen.waits = Boolean(await until(async () => (await ann.look()).toasts.some((one) => /waits in its chat/.test(one.text)), 10_000)); await ask(ben, 'rooms.remove', { room, user: ann.owner.user }); seen.out = Boolean(await until(async () => (await ann.rooms()).find((one) => one.id === room)?.over, 20_000))
      seen.said = await until(async () => (await ann.look()).toasts.map((one) => one.text).find((one) => /isn’t sent: a voice message/.test(one)), 4000, 200) || null; await ann.home()
      return { there: seen.waits && seen.out ? !seen.said : null, seen }
    },
  },
  B808: {
    words: 'The app asks whether a changed message goes to somebody who joined since, a call comes in that group, and “Answer” takes the question away: nobody says that the change wasn’t sent',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Asked, then called ${Date.now() % 1000}`), seen = {}, text = `as it was ${Date.now()}`; await ann.enter(room); await ask(ann, 'timeline.send', { room, text, mentions: [] }); const event = await until(async () => (await ann.messages()).find((one) => one.text === text && one.event)?.event, 15_000)
      await ask(ann, 'rooms.invite', { room, user: cleo.owner.user }); await until(async () => (await cleo.rooms())?.find((one) => one.id === room), 20_000); await ask(cleo, 'rooms.accept', { room }); await until(async () => (await ask(ann, 'rooms.info', { room })).people?.some((one) => one.user_id === cleo.owner.user && !one.invited), 20_000); await wait(2500)
      await ann.menu(event, 'Edit'); await wait(400); await ann.field.fill('better words'); await ann.page.keyboard.press('Enter'); const asks = ann.page.getByRole('alertdialog', { name: /^Send it to / }).or(ann.page.getByRole('dialog', { name: /^Send it to / })); seen.asks = Boolean(await until(async () => await asks.count(), 15_000))
      await ben.enter(room); await ben.button('Voice call').first().click(); await ann.button('Answer').first().click({ timeout: 30_000 }); let said = ''; await until(async () => (said = (await ann.look()).toasts.map((one) => one.text).find((one) => /change wasn’t sent/.test(one)) ?? ''), 5000, 200); seen.said = said
      for (const g of [ann, ben]) { await g.button('Leave the call').first().click({ timeout: 5000 }).catch(() => {}) } await wait(1000); await ann.home()
      return { there: seen.asks ? !said : null, seen }
    },
  },
  B809: {
    words: 'A group gets a new name during a call: everything shows it but the call',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Old name ${Date.now() % 1000}`), seen = {}, name = `New name ${Date.now() % 1000}`; await ann.enter(room); await ann.button('Voice call').first().click(); await ann.page.locator('section.call').waitFor({ timeout: 20_000 }); await wait(1500)
      await ask(ann, 'rooms.change', { room, name }); seen.list = Boolean(await until(async () => (await ann.rooms()).find((one) => one.id === room)?.name === name, 15_000)); await wait(1500); seen.call = await ann.page.locator('section.call').getAttribute('aria-label'); await ann.button('Leave the call').first().click(); await wait(800); await ann.home()
      return { there: seen.list ? !seen.call?.includes(name) : null, seen }
    },
  },
  B810: {
    words: 'Somebody writes while a Wi-Fi answers everything with its own sign-in page: the message is “Not sent” for good, although the next moment everything goes again',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Welcome page ${Date.now() % 1000}`), seen = {}, text = `through the page ${Date.now()}`; await ann.enter(room); await ask(ben, 'timeline.open', { room }); await ask(ann, 'timeline.send', { room, text: 'before', mentions: [] }); await until(async () => (await ann.messages()).some((one) => one.text === 'before' && one.event), 15_000); await wait(1000)
      try { ann.engine.line.set('portal'); void ask(ann, 'timeline.send', { room, text, mentions: [] }); await wait(4000); seen.meanwhile = (await ann.messages()).find((one) => one.text === text)?.state } finally { ann.engine.line.set('good') }
      seen.came = Boolean(await until(async () => (await ask(ben, 'timeline.open', { room })).items?.some((one) => one.text === text), 45_000)); seen.state = (await ann.messages()).find((one) => one.text === text)?.state; await ann.home()
      return { there: !seen.came, seen }
    },
  },
  B811: {
    words: 'With large text and the chat’s details open, the box for writing gets so narrow on a laptop that nobody sees what they type',
    async run({ ann, pair }) {
      const seen = {}, { page } = ann; await ann.enter(pair); const width = async () => Math.round((await ann.field.boundingBox())?.width ?? 0), size = (to) => page.evaluate((to) => { document.documentElement.style.fontSize = to }, to), before = await page.evaluate(() => ({ width: innerWidth, height: innerHeight }))
      try { await page.setViewportSize({ width: 1180, height: 820 }); await ann.button('Chat details').click(); await wait(600); seen.usual = await width(); await size('22.4px'); await wait(400); seen.large = await width(); await page.screenshot({ path: '/tmp/b811.png' }).catch(() => {}) }
      finally { await size(''); await ann.button('Chat details').click().catch(() => {}); await page.setViewportSize(before); await wait(300); await ann.home() }
      return { there: seen.usual > 150 ? seen.large < 120 : null, seen }
    },
  },
  B812: {
    words: 'A chat where a voice message waits is deleted on another device: it goes along, and nobody says so',
    async run(_, c) {
      const vera = await c.add('vera', ['desktop', 'tablet']), walt = await c.add('walt', ['phone']), [desk, tablet] = vera.gadgets, seen = {}, room = await c.together(vera, [walt]), other = await c.together(vera, [walt], 'Elsewhere'), { page } = desk
      await desk.enter(room); await desk.button('Record a voice message').click(); await page.locator('.recording').waitFor({ timeout: 20_000 }); await wait(2200); await page.locator(`[data-room="${other}"]`).click(); seen.waits = Boolean(await until(async () => (await desk.look()).toasts.some((one) => /waits in its chat/.test(one.text)), 10_000))
      await until(async () => (await tablet.rooms())?.some((one) => one.id === room), 15_000); seen.deleted = (await ask(tablet, 'rooms.leave', { room })).error ?? true; const said = []; seen.gone = Boolean(await until(async () => { said.push(...(await desk.look()).toasts.map((one) => one.text)); return !(await desk.rooms()).some((one) => one.id === room) }, 30_000, 200))
      await until(async () => { said.push(...(await desk.look()).toasts.map((one) => one.text)); return said.some((one) => /isn’t sent: a voice message/.test(one)) }, 4000, 200); seen.said = [...new Set(said)]
      return { there: seen.waits && seen.gone ? !seen.said.some((one) => /isn’t sent: a voice message/.test(one)) : null, seen }
    },
  },
  B813: {
    words: 'Without a connection “Archive” only says that the server can’t be reached, and on a bad line nothing happens for a minute, while “Mute” works at once',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Put away ${Date.now() % 1000}`), seen = {}, row = async () => (await ann.rooms()).find((one) => one.id === room); await ann.home()
      try { ann.engine.line.set('hang'); await wait(300); const from = Date.now(); const asks = ask(ann, 'rooms.archive', { room, on: true }); seen.archived = Boolean(await until(async () => (await row())?.archived, 6000, 100)); seen.after = Date.now() - from; void asks } finally { ann.engine.line.set('good') }
      return { there: !seen.archived, seen }
    },
  },
  B814: {
    words: 'The app was closed with a half-written message, and after the next start somebody only presses “Reply”: the words are deleted on the disk, and gone after the next close',
    async run({ ann, ben }, c) {
      const room = await c.together(ben.owner, [ann.owner], `Half written ${Date.now() % 1000}`), seen = {}, text = `to answer ${Date.now()}`; await ann.enter(room); await ask(ben, 'timeline.send', { room, text, mentions: [] }); const event = await until(async () => (await ann.messages()).find((one) => one.text === text)?.event, 15_000); if (!event) return { there: null, seen: 'it didn’t come' }
      const again = async () => { await ann.crash(); await until(async () => (await ann.look()).heading === 'home'); await ann.enter(room); await until(async () => (await ann.messages()).some((one) => one.event === event), 15_000); await wait(800); return ann.field.inputValue() }
      await ann.field.fill('half of it'); await wait(1500); seen.first = await again(); await ann.menu(event, 'Reply'); await wait(1500); seen.then = await again(); await ann.field.fill(''); await wait(800); await ann.home()
      return { there: seen.first === 'half of it' ? seen.then !== 'half of it' : null, seen }
    },
  },
  B815: {
    words: 'Two messages are changed in a group that somebody joined since: the question about the second one takes the place of the first one, and that change is gone without a word',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Twice asked ${Date.now() % 1000}`), seen = {}; await ann.enter(room); for (const text of ['first as it was', 'second as it was']) await ask(ann, 'timeline.send', { room, text, mentions: [] })
      const find = (text) => until(async () => (await ann.messages()).find((one) => one.text === text && one.event)?.event, 15_000), one = await find('first as it was'), two = await find('second as it was'); if (!one || !two) return { there: null, seen: 'not sent' }
      await ask(ann, 'rooms.invite', { room, user: cleo.owner.user }); await until(async () => (await cleo.rooms())?.find((one) => one.id === room), 20_000); await ask(cleo, 'rooms.accept', { room }); await until(async () => (await ask(ann, 'rooms.info', { room })).people?.some((one) => one.user_id === cleo.owner.user && !one.invited), 20_000); await wait(2500)
      const change = async (event, text) => { await ann.menu(event, 'Edit'); await ann.field.fill(text); await ann.page.keyboard.press('Enter') }
      // The question waits as long as somebody writes.
      const engine = await tamper(ann, { 'timeline.edit': { hold: true } }); await change(one, 'first, better'); await ann.menu(two, 'Edit'); await wait(300); await ann.field.fill('second, bette'); await ann.field.press('r'); await engine.honest(); await ann.field.press('!'); await wait(300); seen.early = await ann.page.getByRole('dialog').count(); await ann.field.press('Enter'); let said = ''; await until(async () => (said ||= (await ann.look()).toasts.map((one) => one.text).find((one) => /change wasn’t sent/.test(one)) ?? ''), 4000, 150); seen.said = said
      seen.asks = Boolean(await until(async () => await ann.page.getByRole('dialog', { name: /^Send it to / }).or(ann.page.getByRole('alertdialog', { name: /^Send it to / })).count(), 12_000)); await ann.page.keyboard.press('Escape'); await wait(500); await ann.field.fill(''); await ann.home()
      return { there: !seen.early && seen.asks ? !said : null, seen }
    },
  },
  B816: {
    words: 'The disk gets full while a photo goes out: it’s uploaded over and over, without a pause',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], `No space ${Date.now() % 1000}`), seen = {}, { line } = ann.engine, before = line.counts.uploads ?? 0; await ann.enter(room)
      await ann.page.getByTestId('files').setInputFiles(file(c, 'photo', 'space1')); await ann.page.getByRole('dialog').getByLabel('Caption').fill('no space')
      try { line.late = { path: /\/media\/.*\/upload(\?|$)/, ms: 3000 }; await ann.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click(); await until(async () => (line.counts.uploads ?? 0) > before, 10_000, 50); await wait(500); ann.engine.fullDisk(true); await wait(12_000); line.late = null; await wait(3000); seen.uploads = (line.counts.uploads ?? 0) - before } finally { line.late = null; ann.engine.fullDisk(false) }
      seen.came = Boolean(await until(async () => (await ask(ben, 'timeline.open', { room })).items?.some((one) => one.file), 60_000)); await ann.home()
      return { there: seen.uploads ? seen.uploads > 4 || !seen.came : null, seen }
    },
  },
  B817: {
    words: 'Somebody presses “Answer” and then “Decline”, while the app still looks for the caller: they’re in the call a moment later, and the one before is over',
    async run({ ann, ben, cleo, pair }, c) {
      const seen = {}, other = await c.together(cleo.owner, [ann.owner], `Calls too ${Date.now() % 1000}`); await ann.enter(pair); await ann.button('Voice call').first().click(); await ben.button('Answer').first().click({ timeout: 30_000 }); await wait(2500)
      await cleo.enter(other); const engine = await tamper(ann, { 'calls.members': { hold: true } }); await cleo.button('Voice call').first().click()
      await ann.button('Answer').first().click({ timeout: 30_000 }); await until(() => engine.held(), 5000, 100); await wait(300); seen.held = await engine.held(); await ann.button('Decline').first().click({ timeout: 5000 }); await wait(300); await engine.honest(); await wait(3000); seen.call = await ann.page.locator('section.call').getAttribute('aria-label', { timeout: 2000 }).catch(() => null)
      for (const g of [ann, ben, cleo]) await g.button('Leave the call').first().click({ timeout: 4000 }).catch(() => {}); await wait(1000); await ann.home()
      return { there: seen.held ? !/Ben/.test(seen.call ?? '') : null, seen }
    },
  },
  B818: {
    words: 'The backup of older messages comes slowly: a new device stands on “Approve this device” for two minutes, and then asks for all of it again',
    async run({ ben }, c) {
      const { gadgets: [first], key, user } = await c.add('vlad', ['desktop'])
      const room = await c.together(ben.owner, [first.owner], 'Long ago'); await many(ben, room, 1, 'before'); await wait(6000)
      const other = await c.another(first.owner, 'phone', `vlad-slowly-${Date.now() % 1000}`, false), line = other.engine.line
      const field = other.page.getByLabel('Recovery key', { exact: true })
      if (!key || !(await until(async () => field.count(), 20_000))) return { there: null, seen: { user, key: Boolean(key), look: (await other.look()).heading } }
      let asked = 0; line.late = { path: /\/room_keys\/keys(\?|$)/, ms: 45_000 }; line.heard = (request) => { if (/\/room_keys\/keys(\?|$)/.test(request.url) && request.method === 'GET') asked++ }
      try {
        const began = Date.now(); await field.fill(key); await other.button('Approve with the key').click()
        const home = await until(async () => (await other.look()).heading === 'home', 60_000), took = Date.now() - began
        const opened = await until(async () => (await ask(other, 'timeline.open', { room })).items?.at(-1)?.text === 'before 1', 60_000, 1000)
        await wait(Math.max(0, 75_000 - (Date.now() - began)))
        return { there: !home || took > 25_000 || !opened || asked > 1, seen: { home: Boolean(home), took, opened: Boolean(opened), asked } }
      } finally { line.late = null; line.heard = null }
    },
  },
  B819: {
    words: 'Somebody presses an old notification while the app is locked, and that chat was deleted on another device: after unlocking, the search in the list says “Searching your messages…” for ever',
    async run({ ben }, c) {
      const { gadgets: [phone, desk] } = await c.add('wilma', ['phone', 'desktop']), code = '271828', seen = {}
      const room = await c.together(ben.owner, [phone.owner], 'Gone by then'); await until(async () => (await phone.rooms())?.some((one) => one.id === room) && (await desk.rooms())?.some((one) => one.id === room), 30_000); await phone.home()
      await phone.page.evaluate(() => {
        window.notes = []
        window.Notification = class { static permission = 'granted'; static requestPermission = async () => 'granted'; constructor(title, { body }) { Object.assign(this, { body }); window.notes.push(this) } close() {} }
        document.hasFocus = () => false
      })
      await ask(ben, 'timeline.open', { room }); await ask(ben, 'timeline.send', { room, text: 'for the notification', mentions: [] })
      const came = await until(async () => phone.page.evaluate(() => window.notes.length), 45_000); await phone.page.evaluate(() => { document.hasFocus = () => true })
      if (!came) return { there: null, seen: 'no notification' }
      await ask(desk, 'rooms.leave', { room }); seen.still = !await until(async () => { const all = await phone.rooms(); return all && !all.some((one) => one.id === room) }, 60_000)
      await ask(phone, 'app.set_passcode', { passcode: code }); await ask(phone, 'app.lock'); await phone.page.getByRole('heading', { name: 'Locked.' }).waitFor()
      await phone.page.evaluate(() => window.notes.at(-1).onclick()); await wait(500); await unlock(phone, code)
      await until(async () => (await phone.look()).heading === 'home', 15_000)
      await phone.page.getByLabel('Search chats and messages').fill('zebra crossing'); await wait(8000)
      seen.waits = await phone.page.getByText('Searching your messages…').count(); seen.look = (await phone.look()).title
      return { there: seen.still ? null : seen.waits > 0, seen }
    },
  },
  B820: {
    words: 'Somebody presses “Save” on a large file, and the app locks before it’s here: after unlocking there is no file, and nothing says so',
    async run({ ben }, c) {
      const { gadgets: [g] } = await c.add('xaver', ['desktop']), code = '271828', name = `plan${Date.now() % 10_000}.bin`, seen = {}
      const room = await c.together(ben.owner, [g.owner], 'Large files'); await until(async () => (await g.rooms())?.some((one) => one.id === room), 30_000)
      await ask(g, 'app.set_passcode', { passcode: code }); g.engine.line.late = { path: /\/media\/.*download/, ms: 20_000 }
      try {
        await ask(ben, 'timeline.open', { room }); await ask(ben, 'timeline.send_file', { room, name, mime: 'application/octet-stream', data: Buffer.alloc(3000, 7).toString('base64') })
        await g.enter(room); const row = g.page.locator('.file', { hasText: name }); if (!await until(async () => row.count(), 20_000)) return { there: null, seen: 'it didn’t come' }
        await row.click(); await wait(2500); seen.first = (await g.look()).toasts.map((one) => one.text)
        await ask(g, 'app.lock'); await g.page.getByRole('heading', { name: 'Locked.' }).waitFor(); await wait(20_000); g.engine.line.late = null
        const said = new Set(), opens = unlock(g, code)
        await until(async () => { for (const one of (await g.look()).toasts) said.add(one.text); return [...said].some((one) => /wasn’t saved/.test(one)) }, 15_000, 100); await opens; seen.said = [...said]
        return { there: seen.first.some((one) => /^Loading/.test(one)) ? !seen.said.some((one) => /wasn’t saved/.test(one)) : null, seen }
      } finally { g.engine.line.late = null }
    },
  },
  B821: {
    words: 'The first of the new messages disappears while the others are still there: the line “New” goes with it, and nothing shows any more where the new ones begin',
    async run({ ann, ben, pair }, c) {
      const room = await c.together(ben.owner, [ann.owner], `New line ${Date.now() % 1000}`), seen = {}
      await ann.enter(room); await ask(ben, 'rooms.change', { room, disappearing: 30 }); await until(async () => (await ann.page.locator('.disappears').count()) > 0, 15_000); await ann.enter(pair)
      const post = (text) => ask(ben, 'timeline.send', { room, text, mentions: [] }); await ask(ben, 'timeline.open', { room })
      await post('first new'); await wait(14_000); await post('second new'); await post('third new'); await until(async () => (await ann.rooms())?.find((one) => one.id === room)?.preview?.content.text === 'third new', 8000); seen.unread = (await ann.rooms())?.find((one) => one.id === room)?.unread
      await ann.enter(room); const line = async () => ann.page.evaluate(() => { const one = document.querySelector('.new-line'); return one ? one.getBoundingClientRect().top : null })
      const before = await until(async () => (await line()) !== null, 5000), gone = await until(async () => { const shown = await texts(ann); return !shown.includes('first new') && shown.includes('second new') }, 30_000, 200)
      await wait(300); seen.after = await line(); seen.shown = await texts(ann); seen.before = Boolean(before); seen.gone = Boolean(gone)
      return { there: before && gone ? seen.after === null : null, seen }
    },
  },
  B822: {
    words: 'In a lively group somebody presses a quote of a message from before they joined: the app looks for it for ever',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ben.owner, [ann.owner], `Lively ${Date.now() % 1000}`), seen = {}
      await ask(ben, 'timeline.open', { room }); await ask(ben, 'timeline.send', { room, text: 'long before', mentions: [] }); const old = await until(async () => (await ask(ben, 'timeline.open', { room })).items?.find((one) => one.text === 'long before' && one.event)?.event, 10_000)
      await ask(ben, 'rooms.invite', { room, users: [cleo.owner.user], user: cleo.owner.user }); await until(async () => (await cleo.rooms())?.some((one) => one.id === room), 20_000); if ((await cleo.rooms()).find((one) => one.id === room)?.invited) await ask(cleo, 'rooms.accept', { room })
      await wait(4000); await ask(ben, 'timeline.send', { room, text: 'the answer', reply_to: old, mentions: [] }); await cleo.enter(room); const quoted = cleo.page.locator('.message', { hasText: 'the answer' }).locator('.quoted')
      if (!old || !await until(async () => quoted.count(), 20_000)) return { there: null, seen: { old, shown: await texts(cleo) } }
      let on = true; const talk = (async () => { for (let n = 1; on; n++) { await ask(ben, 'timeline.send', { room, text: `and ${n}`, mentions: [] }); await wait(1500) } })(); await wait(2000)
      const said = new Set(), began = Date.now(); await quoted.click()
      const ended = await until(async () => { for (const one of (await cleo.look()).toasts) said.add(one.text); return [...said].some((one) => /isn’t on this device|can’t be loaded|isn’t shown/.test(one)) }, 22_000, 300); on = false; await talk; seen.took = Date.now() - began; seen.said = [...said]
      return { there: !ended || seen.took > 16_000, seen }
    },
  },
  B823: {
    words: '“Mark as unread” in a chat that was read a moment before without a connection: nothing shows it, and after the next start the mark is gone on all devices',
    async run({ ann, ben }, c) {
      const room = await c.together(ben.owner, [ann.owner], `Read later ${Date.now() % 1000}`), seen = {}, row = async () => (await ann.rooms())?.find((one) => one.id === room)
      await ask(ben, 'timeline.open', { room }); await ask(ben, 'timeline.send', { room, text: 'for later', mentions: [] }); await until(async () => (await row())?.unread, 20_000)
      await ann.enter(room); await wait(2500); await ann.button('Chats').click().catch(() => {}); await ann.home(); await ask(ann, 'rooms.mark_unread', { room, on: true }); if (!await until(async () => (await row())?.marked_unread, 10_000)) return { there: null, seen: 'no mark' }
      ann.engine.line.set('cut')
      try {
        await ask(ann, 'timeline.read', { room, quietly: false }).catch(() => {}); seen.read = Boolean(await until(async () => !(await row())?.marked_unread, 8000))
        seen.said = (await ask(ann, 'rooms.mark_unread', { room, on: true })).error ?? 'done'; seen.shows = Boolean(await until(async () => (await row())?.marked_unread, 3000)); await ann.crash(300)
      } finally { ann.engine.line.set('good') }
      await until(async () => (await ann.look()).heading === 'home', 40_000); await wait(9000); seen.after = (await row())?.marked_unread ?? null
      return { there: seen.read ? !seen.shows || !seen.after : null, seen }
    },
  },
  B824: {
    words: 'A group is renamed without a connection, and the app is closed before there’s one again: whoever is asked into it later reads the old name',
    async run({ ann, ben, cleo }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Old name ${Date.now() % 1000}`), name = `New name ${Date.now() % 1000}`, seen = {}; await ann.home(); await wait(1500); ann.engine.line.set('cut')
      try { seen.said = (await ask(ann, 'rooms.change', { room, name })).error ?? 'done'; seen.list = (await ann.rooms())?.find((one) => one.id === room)?.name; await ann.crash(300) } finally { ann.engine.line.set('good') }
      await until(async () => (await ann.look()).heading === 'home', 40_000); await until(async () => (await ben.rooms())?.find((one) => one.id === room)?.name === name, 30_000); await wait(35_000)
      await ask(ann, 'rooms.invite', { room, user: cleo.owner.user }); await until(async () => (await cleo.rooms())?.some((one) => one.id === room), 20_000); seen.asked = (await cleo.rooms())?.find((one) => one.id === room)?.name
      return { there: seen.said === 'done' ? seen.asked !== name || seen.list !== name : null, seen: { ...seen, name } }
    },
  },
  B825: {
    words: 'Somebody finds an archived chat through “New chat” on a line where nothing comes back: it opens only after half a minute, and no other chat can be started meanwhile',
    async run({ ann, ben, pair }) {
      const seen = {}; await ask(ann, 'rooms.archive', { room: pair, on: true }); await until(async () => (await ann.rooms())?.find((one) => one.id === pair)?.archived, 10_000); await wait(1500); ann.engine.line.set('hang')
      try { const began = Date.now(); seen.said = (await ask(ann, 'rooms.start_chat', { user: ben.owner.user })).error ?? 'done'; seen.took = Date.now() - began; seen.archived = (await ann.rooms())?.find((one) => one.id === pair)?.archived } finally { ann.engine.line.set('good') }
      await wait(1000); await ask(ann, 'rooms.archive', { room: pair, on: false })
      return { there: seen.took > 12_000 || seen.archived !== false, seen }
    },
  },
  B826: {
    words: 'Somebody takes a new name while messages don’t get out, and closes the app: in a quiet chat the others read the old name for months',
    async run({ ben }, c) {
      const { gadgets: [g], ...owner } = await c.add('wanja', ['desktop']), room = await c.together(ben.owner, [g.owner], `Quiet ${Date.now() % 1000}`), seen = {}; await ask(g, 'timeline.open', { room }); await ask(g, 'timeline.send', { room, text: 'hello', mentions: [] }); await wait(3000)
      const reads = async () => (await ask(ben, 'rooms.info', { room })).people?.find((one) => one.user_id === owner.user)?.name; seen.before = await reads(); await g.home(); g.engine.line.set('unsent')
      try { seen.said = (await ask(g, 'account.set_profile', { name: 'Wanja Anew' })).error ?? 'done'; await wait(6000); await g.crash(300) } finally { g.engine.line.set('good') }
      await until(async () => (await g.look()).heading === 'home', 40_000); await until(async () => (await reads()) === 'Wanja Anew', 25_000); seen.after = await reads()
      return { there: seen.said === 'done' ? seen.after !== 'Wanja Anew' : null, seen }
    },
  },
  B827: {
    words: 'In a call the line is gone for some seconds, and comes back: half a minute later the others hear nothing of this person for up to ten seconds, or the call ends',
    async run({ ann, ben, pair }) {
      const seen = { gone: 0 }, listed = async (g, who) => (await ask(g, 'calls.members', { room: pair })).members?.some((one) => one.user === who.owner.user)
      const mine = await ask(ann, 'calls.join', { room: pair, video: false }); await until(() => listed(ben, ann), 15_000); await ask(ben, 'calls.join', { room: pair, video: false, call: mine.call, rings: false })
      try {
        await until(() => listed(ann, ben), 15_000); const { line } = ann.engine; let asked = false
        // The answer gets lost in the moment in which this device puts its goodbye off. It makes a new one then.
        line.late = { path: /delayed_events/, ms: 1500 }; line.heard = (request) => { if (/delayed_events/.test(request.url)) asked = true }
        await until(async () => asked, 15_000, 20); line.set('cut'); line.late = null; line.heard = null; await wait(5500); line.set('good'); const back = Date.now(); if (!asked) return { there: null, seen: 'nothing was put off' }
        // The one of before is said half a minute after it was last put off.
        while (Date.now() - back < 38_000) { if (!await listed(ben, ann)) { seen.at ??= Date.now() - back; seen.gone++ } await wait(400) }
      } finally { Object.assign(ann.engine.line, { late: null, heard: null }); ann.engine.line.set('good'); await ask(ann, 'calls.leave'); await ask(ben, 'calls.leave') }
      return { there: !mine.call ? null : seen.gone > 4, seen }
    },
  },
  B828: {
    words: 'Somebody calls, and the other one opens the app and presses “Voice call” before it has heard of that: both ring, and nobody hears the other one',
    async run({ ann, ben, pair }) {
      const seen = {}; await ann.home(); await ben.home(); await ben.engine.kill()
      try {
        const first = await ask(ann, 'calls.join', { room: pair, video: false }); if (!first.call) return { there: null, seen: first }
        await wait(1000); await ben.engine.up(); ben.engine.line.late = { path: /\/sync(\?|$)/, ms: 2500 }; await ben.reload(); await until(async () => (await ben.rooms())?.length, 20_000, 100)
        const second = await ask(ben, 'calls.join', { room: pair, video: false }); Object.assign(seen, { same: second.call === first.call, started: second.started, error: second.error })
      } finally { ben.engine.line.late = null; await ask(ann, 'calls.leave'); await ask(ben, 'calls.leave') }
      await wait(1500); return { there: seen.error ? null : !seen.same, seen }
    },
  },
  B829: {
    words: 'Somebody leaves a group’s call while the others stay: the chat says “You’re in this call on another device”, and the button joins without a microphone',
    async run({ ann, cleo, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], `Stays on ${Date.now() % 1000}`), seen = { said: [] }; await until(async () => (await cleo.rooms())?.find((one) => one.id === room && !one.invited), 20_000)
      const there = await ask(cleo, 'calls.join', { room, video: false }); if (!there.call) return { there: null, seen: there }
      try {
        await ann.enter(room); const bar = ann.page.locator('.ongoing'); await bar.getByRole('button', { name: 'Join' }).click({ timeout: 15_000 }); await ann.button('Leave the call').first().waitFor({ timeout: 20_000 }); await wait(3000)
        await ann.button('Leave the call').first().click()
        for (let n = 0; n < 25; n++) { const words = await bar.innerText({ timeout: 100 }).catch(() => ''); if (words && seen.said.at(-1) !== words) seen.said.push(words); await wait(100) }
      } finally { await ask(cleo, 'calls.leave'); await wait(1500) }
      return { there: seen.said.length ? seen.said.some((one) => /another device/.test(one)) : null, seen }
    },
  },
  B830: {
    words: 'Somebody hangs up while the server still thinks about the call: the next call waits behind the one that nobody wants any more',
    async run({ ann, pair, group }) {
      const seen = {}, { line } = ann.engine; line.late = { path: /\/_nacre\/call\/ticket/, ms: 12_000 }
      try {
        const first = ask(ann, 'calls.join', { room: pair, video: false }); await wait(1500); const from = Date.now(); await ask(ann, 'calls.leave'); seen.left = Date.now() - from; seen.said = (await first).error ?? 'in it'
        line.late = null; const next = await ask(ann, 'calls.join', { room: group, video: false }); seen.next = Date.now() - from; seen.works = Boolean(next.call)
      } finally { line.late = null; await ask(ann, 'calls.leave') }
      return { there: seen.works ? seen.left > 3000 : null, seen }
    },
  },
  B831: {
    words: 'Somebody presses “Join” in a group where a call goes on, just as the others hang up: everybody’s phone rings, though the person only wanted to take part',
    async run({ ann, cleo, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner, cleo.owner], `Just over ${Date.now() % 1000}`), seen = {}; await until(async () => (await cleo.rooms())?.find((one) => one.id === room && !one.invited), 20_000)
      await until(async () => (await ben.rooms())?.find((one) => one.id === room && !one.invited), 20_000); const rang = async () => (await ben.page.locator('.incoming').count()) > 0
      const there = await ask(cleo, 'calls.join', { room, video: false }); if (!there.call) return { there: null, seen: there }
      if (await until(rang, 10_000)) { await ben.page.locator('.incoming').getByRole('button', { name: 'Decline' }).click().catch(() => {}); await until(async () => !(await rang()), 8000) }
      try {
        await ann.enter(room); const join = ann.page.locator('.ongoing').getByRole('button', { name: 'Join' }); await join.waitFor({ timeout: 15_000 }); ann.engine.line.set('nonews'); await wait(700); await ask(cleo, 'calls.leave'); await wait(1200)
        await join.click(); await wait(2500); ann.engine.line.set('good'); seen.rang = Boolean(await until(rang, 18_000, 100))
      } finally { ann.engine.line.set('good') }
      seen.over = Boolean(await until(async () => !(await ann.look()).call, 40_000)); await ann.button('Leave the call').first().click({ timeout: 500 }).catch(() => {}); await ask(ann, 'calls.leave'); return { there: seen.rang, seen }
    },
  },
  B832: {
    words: 'Somebody is in a call on one device and presses the phone above the same chat on another one: it joins with its microphone on, and the two howl',
    async run({ ann, ben, pair }, c) {
      const other = await c.another(ann.owner, 'tablet', `beside${Date.now() % 1000}`, true), seen = {}; await until(async () => (await other.rooms())?.some((one) => one.id === pair), 30_000)
      const mine = await ask(other, 'calls.join', { room: pair, video: false }); if (!mine.call) return { there: null, seen: mine }
      try {
        await ben.page.locator('.incoming').getByRole('button', { name: 'Decline' }).waitFor({ timeout: 8000 }).catch(() => {}); await ann.enter(pair); await ann.page.locator('.ongoing').waitFor({ timeout: 15_000 }); await wait(500)
        await ann.button('Voice call').first().click(); await ann.button('Leave the call').first().waitFor({ timeout: 15_000 }); await wait(2500)
        Object.assign(seen, { muted: await ann.button('Unmute').count(), loud: await ann.button('Mute').count() }); await ann.button('Leave the call').first().click()
      } finally { await ask(other, 'calls.leave'); await wait(1000) }
      return { there: seen.muted || seen.loud ? !seen.muted : null, seen }
    },
  },
  B833: {
    words: '“Pin” and “Mark as unread” without a connection: nothing moves, and later it’s as if nobody had pressed',
    async run({ ann, ben }, c) {
      const room = await c.together(ben.owner, [ann.owner], `Pinned away ${Date.now() % 1000}`), seen = {}, row = async (g = ann) => (await g.rooms())?.find((one) => one.id === room); await until(async () => (await row()) && !(await row()).invited, 20_000)
      const other = await c.another(ann.owner, 'tablet', `pins${Date.now() % 1000}`, true); await ann.home(); await wait(1000); ann.engine.line.set('cut')
      try {
        const from = Date.now(); seen.pin = (await ask(ann, 'rooms.pin', { room, on: true })).error ?? 'done'; seen.mark = (await ask(ann, 'rooms.mark_unread', { room, on: true })).error ?? 'done'; seen.took = Date.now() - from
        const now = await until(async () => { const one = await row(); return one?.pinned && one.marked_unread }, 2000); seen.shows = Boolean(now); await ann.crash(300); await until(async () => (await ann.rooms())?.length, 20_000); seen.still = Boolean((await row())?.pinned)
      } finally { ann.engine.line.set('good') }
      seen.other = Boolean(await until(async () => { const one = await row(other); return one?.pinned && one.marked_unread }, 40_000)); await wait(12_000); const last = await row(); seen.last = [last?.pinned, last?.marked_unread]
      await ask(ann, 'timeline.open', { room }); await ask(ann, 'timeline.read', { room, quietly: false }); await ask(ann, 'rooms.pin', { room, on: false }); seen.off = Boolean(await until(async () => { const one = await row(other); return one && !one.pinned && !one.marked_unread }, 20_000))
      return { there: !seen.shows || !seen.still || !seen.other || !last?.pinned || !last.marked_unread || !seen.off, seen }
    },
  },
  B834: {
    words: 'A group gets a new picture, and the server’s answer gets lost: everybody goes on seeing the old one, though the chat says that it was changed',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Looks ${Date.now() % 1000}`), { line } = ann.engine, seen = {}, of = async (g) => (await g.rooms())?.find((one) => one.id === room)?.avatar
      const one = (colour) => ann.page.evaluate((colour) => { const canvas = Object.assign(document.createElement('canvas'), { width: 64, height: 64 }), on = canvas.getContext('2d'); on.fillStyle = colour; on.fillRect(0, 0, 64, 64); return canvas.toDataURL('image/png').split(',')[1] }, colour)
      await ask(ann, 'rooms.change', { room, picture: await one('red'), mime: 'image/png' }); if (!await until(() => of(ben), 20_000)) return { there: null, seen: 'no first picture' }
      const before = [await of(ann), await of(ben)]; let there = 0; line.heard = (request, from) => { if (/m\.room\.avatar/.test(request.url) && request.method === 'PUT' && from.statusCode === 200) there++ }; line.late = { path: /\/state\/m\.room\.avatar/, ms: 2500 }
      try { const change = ask(ann, 'rooms.change', { room, picture: await one('blue'), mime: 'image/png' }); await wait(1800); line.set('cut'); seen.said = (await change).error ?? 'done' } finally { line.late = null; line.heard = null; line.set('good') }
      seen.both = Boolean(await until(async () => { const now = [await of(ann), await of(ben)]; return now[0] && now[0] !== before[0] && now[1] && now[1] !== before[1] }, 30_000)); return { there: !seen.both, seen: { ...seen, there, before, now: [await of(ann), await of(ben)] } }
    },
  },
  B835: {
    words: 'Somebody looks at “Disappearing messages” and presses the time that’s marked already: everybody in the chat reads that it was changed',
    async run({ ann, ben }, c) {
      const room = await c.together(ann.owner, [ben.owner], `Never off ${Date.now() % 1000}`), seen = {}; await ann.enter(room); await ann.button('Chat details').click(); await ann.page.locator('.details .row', { hasText: 'Disappearing messages' }).click({ timeout: 8000 })
      const window = ann.page.getByRole('dialog'); await window.getByRole('radio', { name: 'Off' }).click({ timeout: 5000 }); seen.closes = Boolean(await until(async () => !await window.count(), 8000)); await wait(2500)
      const items = (await ask(ben, 'timeline.open', { room })).items ?? []; seen.notes = items.filter((one) => /disappear/i.test(JSON.stringify(one))).length; return { there: !seen.closes || seen.notes > 0, seen }
    },
  },
  B836: {
    words: 'Somebody looks for two words of a photo’s name, in another order: the hits all read “Photo”',
    async run({ ann, ben, pair }, c) {
      const word = `isle${Date.now() % 100000}`; await ben.enter(pair); await ben.page.getByTestId('files').setInputFiles({ name: `holiday in ${word}.jpg`, mimeType: 'image/jpeg', buffer: readFileSync(file(c, 'photo', word)) }); await ben.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click()
      await until(async () => (await ask(ann, 'timeline.open', { room: pair })).items?.some((one) => JSON.stringify(one).includes(word)), 20_000); await ann.home(); const look = ann.page.getByLabel('Search chats and messages'), seen = {}
      await look.fill(`${word} holiday`); const hit = ann.page.locator('.found, .hit, .result', { hasText: word }); seen.named = Boolean(await until(async () => (await ann.page.locator('main, nav, aside, body').first().innerText()).includes(`holiday in ${word}`), 15_000)); seen.hits = await hit.count()
      seen.found = (await ask(ann, 'timeline.search', { query: `${word} holiday` })).hits?.length ?? (await ask(ann, 'timeline.search', { query: `${word} holiday` })); await look.fill(''); return { there: !seen.named, seen }
    },
  },
  B837: {
    words: 'A program whose name ends with “.ts” is sent from a Mac or from Windows: it goes as a video that nobody can play',
    async run({ ann, ben, pair }) {
      const word = `index${Date.now() % 100000}.ts`; await ann.enter(pair); await ann.page.getByTestId('files').setInputFiles({ name: word, mimeType: 'video/mp2t', buffer: Buffer.from('export const one = 1\n') })
      await ann.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click(); await wait(1500); const asked = await ann.page.getByRole('button', { name: 'Send anyway' }).count(); if (asked) await ann.page.getByRole('button', { name: 'Send anyway' }).click()
      const came = await until(async () => (await ask(ben, 'timeline.open', { room: pair })).items?.find((one) => JSON.stringify(one).includes(word)), 20_000); return { there: came ? Boolean(asked) || came.type === 'video' || came.content?.type === 'video' : null, seen: { asked, type: came?.type ?? came?.content?.type } }
    },
  },
  B838: {
    words: 'While somebody’s large file goes out, the list of chats doesn’t show what the others write in that chat meanwhile, and the chat stays where it was',
    async run({ ann, ben }) {
      const room = await c.together(ann.owner, [ben.owner], `Large one ${Date.now() % 1000}`), seen = {}, large = join(mkdtempSync(join(tmpdir(), 'large-')), 'large.bin'); writeFileSync(large, Buffer.alloc(24_000_000, 7)); await ann.enter(room); await ask(ben, 'timeline.open', { room })
      const list = async () => (await ann.rooms()).find((one) => one.id === room)?.preview
      try {
        ann.engine.line.uploads = 1_000_000; await ann.page.getByTestId('files').setInputFiles(large); await ann.page.getByRole('dialog').getByRole('button', { name: 'Send', exact: true }).click(); seen.goes = Boolean(await until(async () => (await list())?.state === 'sending', 10_000)); await wait(2500)
        await ask(ben, 'timeline.send', { room, text: 'are you there', mentions: [] }); seen.shows = Boolean(await until(async () => (await list())?.content?.text === 'are you there', 8000)); seen.meanwhile = (await ann.messages()).some((one) => one.state === 'sending')
        ann.engine.line.uploads = 0; seen.then = Boolean(await until(async () => { const one = await list(); return one?.own && one.content?.file }, 60_000)); return { there: seen.goes && seen.meanwhile && seen.then ? !seen.shows : null, seen }
      } finally { ann.engine.line.uploads = 0; rmSync(dirname(large), { recursive: true }) }
    },
  },
  B839: {
    words: 'Somebody corrects their last message from long ago, and the chat jumps to the top of everybody’s list as if something new had been said',
    async run({ ann, ben }) {
      const old = await c.together(ben.owner, [ann.owner], `Old words ${Date.now() % 1000}`), seen = {}; await ask(ben, 'timeline.open', { room: old }); await ask(ben, 'timeline.send', { room: old, text: 'see yuo', mentions: [] })
      const find = async (g, room) => (await g.rooms()).find((one) => one.id === room); if (!await until(async () => (await find(ann, old))?.preview?.content?.text === 'see yuo', 15_000)) return { there: null, seen }
      const first = (await find(ann, old)).at; await wait(2000); const said = (await ask(ben, 'timeline.open', { room: old })).items.find((one) => one.text === 'see yuo'); seen.edit = (await ask(ben, 'timeline.edit', { room: old, event: said.event, text: 'see you', mentions: [] })).error ?? true
      if (!await until(async () => (await find(ann, old))?.preview?.content?.text === 'see you', 15_000)) return { there: null, seen }
      await wait(1500); seen.later = (await find(ann, old)).at - first; seen.own = (await find(ben, old)).at - first; return { there: Math.abs(seen.later) > 500 || Math.abs(seen.own) > 500, seen }
    },
  },
  B840: {
    words: 'In an older chat somebody wrote a message that disappears, and once it has, the chat falls back in the list to where it was weeks ago',
    async run({ ann, ben }) {
      const room = await c.together(ben.owner, [ann.owner], `Older chat ${Date.now() % 1000}`), seen = {}; await ask(ben, 'timeline.open', { room }); await ask(ben, 'timeline.send', { room, text: 'from before', mentions: [] }); await ann.enter(room); await wait(4000)
      const find = async () => (await ann.rooms()).find((one) => one.id === room); const first = (await find()).at; await ask(ben, 'timeline.send', { room, text: 'soon gone', mentions: [], disappearing: 10 })
      if (!await until(async () => (await find()).preview?.content?.text === 'soon gone', 10_000)) return { there: null, seen }
      const second = (await find()).at; if (!await until(async () => (await find()).preview?.content?.text !== 'soon gone', 30_000)) return { there: null, seen }
      await wait(3000); const one = await find(); seen.shows = one.preview?.content; seen.by = second - first; seen.fell = second - one.at; return { there: seen.by > 2000 ? seen.fell > 1000 : null, seen }
    },
  },
  B841: {
    words: 'Somebody takes back a message that would have disappeared. When its time would have been over, the chat comes up in the list with “A message disappeared”',
    async run({ ann, ben }) {
      const room = await c.together(ben.owner, [ann.owner], `Taken back ${Date.now() % 1000}`), seen = {}; await ask(ben, 'timeline.open', { room }); await ask(ben, 'timeline.send', { room, text: 'from before', mentions: [] }); await ann.enter(room); await wait(4000)
      const find = async (g) => (await g.rooms()).find((one) => one.id === room); await ask(ben, 'timeline.send', { room, text: 'by mistake', mentions: [], disappearing: 30 })
      const said = await until(async () => (await ask(ben, 'timeline.open', { room })).items?.find((one) => one.text === 'by mistake' && one.event), 10_000); if (!said || !await until(async () => (await find(ann)).preview?.content?.text === 'by mistake', 10_000)) return { there: null, seen }
      seen.gone = (await ask(ben, 'timeline.delete', { room, event: said.event })).error ?? true; if (!await until(async () => (await find(ann)).preview?.content?.text !== 'by mistake', 15_000)) return { there: null, seen }
      await wait(1500); const before = [await find(ann), await find(ben)].map((one) => one.at); await wait(33_000); const after = [await find(ann), await find(ben)]; seen.kinds = after.map((one) => one.preview?.content?.kind); seen.moved = after.map((one, at) => one.at - before[at]); return { there: seen.moved.some((by) => by > 0), seen }
    },
  },
  B842: {
    words: 'Somebody looks at their chats without a connection while their new recovery key isn’t finished, and sends a photo: the wheel turns for ever, and “Cancel” loses the photo without a word',
    async run(_, c) {
      const name = `vic${Date.now() % 1000}`, vic = await c.add(name, ['desktop']), [desk] = vic.gadgets, seen = {}, room = await c.together(vic, [ben.owner])
      await ask(ben, 'timeline.send', { room, text: 'still here', mentions: [] }); await wait(1500); await ask(desk, 'account.prove', { password: PASSWORD }); if (!(await ask(desk, 'trust.create_recovery')).recovery_key) return { there: null, seen: 'no key' }
      await desk.reload(); if (!await until(async () => await desk.button('Create recovery key').count(), 15_000)) return { there: null, seen: 'it doesn’t ask' }
      desk.engine.line.set('cut')
      try {
        const link = desk.page.getByRole('button', { name: /Look at your chats/ }); if (!await until(() => link.count(), 15_000)) return { there: null, seen }
        await link.click(); await desk.enter(room); await wait(800); await desk.page.getByTestId('files').setInputFiles(file(c, 'photo', 'noline')); const dialog = desk.page.getByRole('dialog'); await dialog.getByRole('button', { name: 'Send', exact: true }).click()
        seen.closes = Boolean(await until(async () => !await dialog.count(), 8000)); seen.waits = Boolean(await until(async () => (await desk.messages()).some((one) => one.own && one.file), 5000)); return { there: !seen.closes || !seen.waits, seen }
      } finally { desk.engine.line.set('good') }
    },
  },
  B843: {
    words: 'Without a connection somebody begins to change a message that waits, and goes to another chat. Once the message is out, “Edit” shows the old words and the new ones are gone',
    async run({ ann, pair, second }) {
      const mark = `at eight ${Date.now() % 100_000}`, seen = {}; await ann.enter(pair); await wait(600); ann.engine.line.set('cut'); const mine = async () => (await ann.messages()).findLast((one) => one.text === mark)
      try {
        await ann.field.fill(mark); await ann.page.keyboard.press('Enter'); await ann.page.locator('.message', { hasText: mark }).last().waitFor({ timeout: 5000 }); await wait(300)
        await ann.page.locator('.message', { hasText: mark }).last().locator('.bubble').click({ button: 'right' }); await ann.page.getByRole('menuitem', { name: 'Edit' }).click(); seen.before = !(await mine())?.event
        await ann.field.fill(`${mark} or nine`); await ann.enter(second); await wait(500)
      } finally { ann.engine.line.set('good') }
      await ann.enter(pair); seen.arrived = Boolean(await until(async () => (await mine())?.event && (await mine()).state === 'sent', 40_000)); await wait(1200)
      if (!seen.arrived) return { there: null, seen }
      await ann.menu((await mine()).event, 'Edit'); await wait(500); seen.box = await box(ann); await ann.page.keyboard.press('Escape'); await ann.field.fill('')
      return { there: seen.before ? seen.box !== `${mark} or nine` : null, seen }
    },
  },
  B844: {
    words: 'Half a sentence stands in the box. Somebody corrects an earlier message and holds Enter a moment too long, or presses it twice: the half sentence goes out as well',
    async run({ ann, ben, pair }) {
      const mark = `mistkae ${Date.now() % 100_000}`, seen = {}; await ann.enter(pair); await ann.field.fill(mark); await ann.page.keyboard.press('Enter'); const mine = await until(async () => (await ann.messages()).findLast((one) => one.text === mark && one.event), 10_000); if (!mine) return { there: null, seen }
      for (const how of ['held', 'twice']) {
        const half = `not finished ${how} ${Date.now() % 100_000}`; await ann.field.fill(half); await wait(200); await ann.menu(mine.event, 'Edit'); await wait(400); await ann.field.fill(`${mark} ${how}`)
        await ann.page.keyboard.down('Enter'); await wait(60); if (how === 'twice') { await ann.page.keyboard.up('Enter'); await wait(120) } await ann.page.keyboard.down('Enter'); await ann.page.keyboard.up('Enter')
        await wait(1500); seen[how] = { went: (await ann.messages()).some((one) => one.text === half), box: await box(ann) === half, saved: (await ann.messages()).some((one) => one.text === `${mark} ${how}`) }; await ann.field.fill('')
      }
      return { there: seen.held.saved && seen.twice.saved ? seen.held.went || seen.twice.went || !seen.held.box || !seen.twice.box : null, seen }
    },
  },
  B845: {
    words: 'On a slow line somebody corrects a message, sees the old words still there, and corrects it again: the box shows the old words, and the app says that another device changed it',
    async run({ ann, pair }) {
      const mark = `first ${Date.now() % 100_000}`, seen = {}; await ann.enter(pair); await ann.field.fill(mark); await ann.page.keyboard.press('Enter'); const mine = await until(async () => (await ann.messages()).findLast((one) => one.text === mark && one.event), 10_000); if (!mine) return { there: null, seen }
      const slow = await tamper(ann, { 'timeline.edit': { wait: 2500 } })
      await ann.menu(mine.event, 'Edit'); await wait(300); await ann.field.fill(`${mark} second`); await ann.page.keyboard.press('Enter'); await wait(900); await ann.menu(mine.event, 'Edit'); await wait(400); seen.box = await box(ann)
      await ann.field.fill(`${mark} third`); seen.came = Boolean(await until(async () => (await ann.messages()).some((one) => one.text === `${mark} second`), 10_000)); await wait(300); await slow.honest(); await ann.page.keyboard.press('Enter')
      await wait(700); seen.blamed = (await ann.toasts?.() ?? []).some((one) => /another device/.test(JSON.stringify(one))) || /another device/.test(await ann.page.locator('body').innerText()); seen.third = Boolean(await until(async () => (await ann.messages()).some((one) => one.text === `${mark} third`), 8000)); await ann.page.keyboard.press('Escape'); await ann.field.fill('')
      return { there: seen.came ? seen.box !== `${mark} second` || seen.blamed || !seen.third : null, seen }
    },
  },
  B846: {
    words: 'The caption of a photo gets longer than one line, and only its last few words can be read while it’s written',
    async run({ ann, pair }) {
      const seen = {}; await ann.enter(pair); await ann.page.getByTestId('files').setInputFiles(file(c, 'photo', 'caption')); const field = ann.page.getByRole('dialog').getByRole('textbox', { name: 'Caption' }); await field.waitFor({ timeout: 8000 })
      const high = () => field.evaluate((one) => ({ height: one.clientHeight, all: one.scrollHeight })); seen.one = await high(); await field.fill('This is the harbour in the evening, and if you look closely you can see our boat behind the red one, where we sat for two hours. '.repeat(1)); await wait(200); seen.three = await high()
      await field.fill('word '.repeat(300)); await wait(200); seen.most = await high(); await field.fill(''); await wait(200); seen.again = await high(); await ann.page.getByRole('dialog').getByRole('button', { name: 'Cancel' }).click()
      return { there: seen.three.height + 2 < seen.three.all || seen.three.height <= seen.one.height || seen.most.height > seen.one.height * 5 || Math.abs(seen.again.height - seen.one.height) > 2, seen }
    },
  },
  B847: {
    words: 'Somebody with a phone and a computer signs out on the phone, and signs in there again: older messages carry a warning about their sender, or don’t open any more',
    async run({ ben }, c) {
      const uma = await c.add(`uma${Date.now() % 1000}`, ['desktop', 'phone']), [desk, phone] = uma.gadgets, seen = {}, room = await c.together(uma, [ben.owner], 'Old and new'); await ask(ben, 'timeline.open', { room }); await ask(desk, 'timeline.open', { room })
      for (const text of ['one from ben', 'two from ben']) await ask(ben, 'timeline.send', { room, text, mentions: [] }); await ask(desk, 'timeline.send', { room, text: 'one from uma', mentions: [] })
      await phone.enter(room); if (!await until(async () => (await phone.messages()).filter((one) => /from/.test(one.text)).length === 3, 15_000)) return { there: null, seen: 'nothing came' }
      await wait(8000); await phone.home(); await settings(phone); await phone.page.locator('.settings .row', { hasText: 'Sign out' }).click(); await wait(400); await phone.button('Sign out').last().click(); await phone.button('Create account').waitFor({ timeout: 30_000 }); await c.signIn(phone); await wait(500); await phone.home()
      if (!await until(async () => (await phone.rooms()).some((one) => one.id === room), 30_000)) return { there: null, seen: 'no chat' }
      await phone.enter(room); const look = async () => (await phone.messages()).filter((one) => one.event && !one.quiet || /key/.test(one.text)).map(({ text, warning }) => ({ text: text.slice(0, 60), warning: warning ?? null }))
      await until(async () => (await look()).filter((one) => /from (ben|uma)/.test(one.text)).length === 3, 20_000); seen.soon = await look(); await wait(25_000); await phone.reload(); await wait(3000); await phone.home(); await phone.enter(room); await wait(4000); seen.later = await look()
      return { there: seen.later.some((one) => one.warning) || seen.later.filter((one) => /from (ben|uma)/.test(one.text)).length < 3, seen }
    },
  },
  B848: {
    words: 'Somebody loses their phone in the middle of a call and removes it on their computer: everybody else’s chat says for hours that a call goes on',
    async run({ ben }, c) {
      const ida = await c.add(`ida${Date.now() % 1000}`, ['desktop', 'phone']), [desk, phone] = ida.gadgets, seen = {}, room = await c.together(ida, [ben.owner, cleo.owner], 'Lost in a call'); await ask(ben, 'timeline.open', { room })
      const device = (await ask(phone, 'trust.devices')).devices.find((one) => one.this).id, goesOn = async (g) => Boolean((await g.rooms()).find((one) => one.id === room)?.in_call)
      await phone.enter(room); await phone.button('Voice call').click(); if (!await until(() => goesOn(ben), 20_000)) return { there: null, seen: 'no call' }
      await wait(1500); await phone.engine.kill(); seen.removed = (await ask(desk, 'trust.remove_device', { device, password: PASSWORD })).error ?? true; await wait(40_000); seen.soon = await goesOn(ben)
      if (seen.soon) await until(async () => { await ask(cleo, 'timeline.send', { room, text: 'hello?', mentions: [] }); return !await goesOn(ben) }, 120_000, 10_000); seen.later = await goesOn(ben); ida.gadgets.splice(1, 1)
      return { there: seen.removed === true ? seen.later : null, seen }
    },
  },
  B849: {
    words: 'Somebody removes their phone on the computer, and signs in there again a moment later: older messages carry a warning about their sender, or don’t open any more',
    async run({ ben }, c) {
      const una = await c.add(`una${Date.now() % 1000}`, ['desktop', 'phone']), [desk, phone] = una.gadgets, seen = {}, room = await c.together(una, [ben.owner], 'Removed and back'); await ask(ben, 'timeline.open', { room }); await ask(desk, 'timeline.open', { room })
      for (const text of ['one from ben', 'two from ben']) await ask(ben, 'timeline.send', { room, text, mentions: [] }); await ask(desk, 'timeline.send', { room, text: 'one from una', mentions: [] })
      await phone.enter(room); if (!await until(async () => (await phone.messages()).filter((one) => /from/.test(one.text)).length === 3, 15_000)) return { there: null, seen: 'nothing came' }
      await wait(8000); const device = (await ask(phone, 'trust.devices')).devices.find((one) => one.this).id; seen.removed = (await ask(desk, 'trust.remove_device', { device, password: PASSWORD })).error ?? true
      if (!await until(async () => (await phone.button('I already have an account').or(phone.button('Sign in')).count()) > 0, 60_000)) return { there: null, seen }
      await c.signIn(phone); await wait(500); await phone.home(); if (!await until(async () => (await phone.rooms()).some((one) => one.id === room), 30_000)) return { there: null, seen: 'no chat' }
      await ask(ben, 'timeline.send', { room, text: 'three from ben', mentions: [] }); await phone.enter(room); const look = async () => (await phone.messages()).filter((one) => one.event && (!one.quiet || /key/.test(one.text))).map(({ text, warning }) => ({ text: text.slice(0, 60), warning: warning ?? null }))
      await until(async () => (await look()).filter((one) => /from (ben|una)/.test(one.text)).length === 4, 20_000); seen.soon = await look(); await wait(60_000); await phone.home(); await phone.enter(room); await wait(4000); seen.later = await look(); seen.saved = (await ask(desk, 'trust.protection')).backup ?? null
      return { there: seen.later.some((one) => one.warning) || seen.later.filter((one) => /from (ben|una)/.test(one.text)).length < 4, seen }
    },
  },
  B850: {
    words: 'While somebody writes, a notice takes the place of the text box for a moment. On a computer what they type on stands in front of the words from before, on a phone it goes nowhere',
    async run({ ann, cleo, group }) {
      const seen = {}; await ann.enter(group); await wait(800); await ann.field.click(); await ann.field.fill(''); await ann.page.keyboard.type('one '); const there = () => ann.field.count(), other = await tamper(ann, { 'rooms.strangers': { with: { people: [cleo.owner.user] } } })
      try { await other.say('trust.identities', { people: [] }); seen.went = Boolean(await until(async () => !await there(), 8000, 30)) } finally { await other.honest() }
      await other.say('trust.identities', { people: [] }); seen.back = Boolean(await until(async () => await there(), 8000, 30)); await wait(100); await ann.page.keyboard.type('two'); await wait(300); seen.box = await box(ann)
      // The same for whoever comes back to a draft.
      await ann.enter(pair); await wait(700); await ann.enter(group); await wait(700); await ann.page.keyboard.type(' three'); await wait(300); seen.later = await box(ann); await ann.field.fill('')
      return { there: seen.went && seen.back ? seen.box !== 'one two' || seen.later !== 'one two three' : null, seen }
    },
  },
  B851: {
    words: 'Somebody’s security identity changed, and the chat waits for an answer about that. Each time it’s opened on a slow phone, the text box is there first, and goes away under the fingers of whoever began to write',
    async run({ ann, cleo, pair, group }) {
      const seen = {}, people = [cleo.owner.user]; await ann.enter(pair); let other = await tamper(ann, { 'rooms.strangers': { with: { people } } })
      try {
        await ann.enter(group); seen.notice = Boolean(await until(async () => !await ann.field.count(), 8000, 50)); await ann.enter(pair); await wait(500); await other.honest()
        other = await tamper(ann, { 'rooms.strangers': { hold: true, ok: { people } } }); await ann.enter(group); await ann.page.locator('.timeline:not(.loading)').waitFor({ timeout: 8000 }); await wait(700); seen.box = await ann.field.count()
      } finally { await other.honest() }
      await ann.enter(pair); await ann.enter(group); seen.after = Boolean(await until(async () => await ann.field.count(), 8000)); return { there: seen.notice ? seen.box > 0 || !seen.after : null, seen }
    },
  },
  B852: {
    words: 'Files that come late, while the chat’s details fill the phone’s screen, open a window that can’t be pressed, and neither can anything else. Only ending the app helps',
    async run({ ben, pair }, c) {
      const seen = {}, files = ['late1', 'late2'].map((word) => file(c, 'text', word)), { page } = ben
      await ben.enter(pair); await ben.button('Chat details').click(); await wait(900); await page.getByTestId('files').setInputFiles(files); await until(async () => (await ben.look()).dialogs.length, 8000); await wait(900)
      const press = async (name) => await page.getByRole('button', { name, exact: true }).last().click({ timeout: 3000 }).then(() => true, () => false)
      seen.box = await page.getByRole('dialog').getByLabel('Caption').fill('words', { timeout: 3000 }).then(() => true, () => false); seen.sent = await press('Send'); seen.closed = Boolean(await until(async () => !(await ben.look()).dialogs.length, 8000)); seen.covered = await page.evaluate(() => document.querySelector('.conversation').inert)
      if (!seen.closed) { await ben.reload(); await ben.enter(pair) }
      return { there: !(seen.box && seen.sent && seen.closed && seen.covered), seen }
    },
  },
  B853: {
    words: 'Somebody starts over on a computer, approves their phone from there, and makes the new recovery key on the phone: the computer goes on asking for one, and when it opens again, it deletes the phone’s without a word',
    async run(_, c) {
      const lia = await c.add(`lia${Date.now() % 10000}`, ['desktop']), desk = lia.gadgets[0], seen = {}
      await settings(desk, 'Account'); await desk.page.locator('.settings .row:not([role=switch])', { hasText: 'Someone saw my recovery key' }).click(); await desk.page.getByLabel('Your password').fill(PASSWORD); await desk.button('Get new keys').click()
      const create = desk.button('Create recovery key'); if (!await create.waitFor({ timeout: 30_000 }).then(() => true, () => false)) return { there: null, seen: { step: 'no new keys' } }
      const phone = await c.another(lia, 'small', `lia-new-${Date.now() % 1000}`, false), pictures = (g) => g.page.getByTestId('emoji').count()
      await phone.button('Use another device').click(); await pressing(desk, 'Start', 40_000); await until(async () => (await pictures(desk)) && pictures(phone), 40_000); await wait(700); await pressing(phone, 'They match', 5000); await pressing(desk, 'They match', 5000)
      if (!await until(async () => (await ask(phone, 'app.state')).protection?.device_approved, 40_000)) return { there: null, seen: { step: 'not approved' } }
      await wait(3000); const { recovery_key, error } = await ask(phone, 'trust.create_recovery'); if (!recovery_key) return { there: null, seen: { step: 'no recovery key', error } }
      seen.kept = (await ask(phone, 'trust.recovery_kept', { recovery_key })).error ?? true; lia.key = recovery_key
      seen.goesOn = Boolean(await until(async () => !(await create.count()), 30_000)); await desk.engine.kill(); await wait(500); await desk.engine.up(); await desk.reload(); await wait(12_000)
      const third = await c.another(lia, 'small', `lia-third-${Date.now() % 1000}`, false); seen.opens = (await ask(third, 'trust.unlock_recovery', { recovery_key })).error ?? true
      return { there: !(seen.goesOn && seen.opens === true), seen }
    },
  },
  B854: {
    words: '“Add people”: one of several can’t be added. That’s said for a moment, and the others push it away, so whoever looks a little later takes all for added',
    async run({ ann, ben, cleo }, c) {
      const { page } = ann, seen = {}, room = await c.together(ann.owner, [ben.owner], `Grows too ${Date.now() % 1000}`), dave = (await c.add(`dave${Date.now() % 10000}`, ['phone'])).owner ?? null
      await ann.enter(room); await ann.button('Chat details').first().click(); await page.locator('.details .row', { hasText: 'Add people' }).click(); const other = await tamper(ann, { 'rooms.invite': { error: { code: 'update_first', message: 'They have no approved device yet.' } } })
      const press = async (user) => { await page.getByLabel('Find people').fill(user); await until(async () => (await page.locator('.dialog .person').count()) === 1, 8000); await page.locator('.dialog .person').first().click() }
      await press(cleo.owner.user); await wait(800); await other.honest(); await page.getByLabel('Find people').fill(''); await wait(8500)
      seen.says = await page.locator('.dialog').last().innerText(); await ann.page.keyboard.press('Escape'); await ann.tidy()
      return { there: !/approved device/.test(seen.says), seen, dave: Boolean(dave) }
    },
  },
  B855: {
    words: 'A group that somebody is putting together is gone after a notification, a call or “Back” on the phone',
    async run({ ben, ann, cleo }) {
      const { page } = ben, seen = {}, pick = async (user) => { await page.getByLabel('Find people').fill(user); await until(async () => (await page.locator('.dialog .person').count()) === 1, 8000); await page.locator('.dialog .person').first().click(); await wait(300) }
      await ben.home(); await ben.button('New chat').first().click(); await page.getByRole('dialog').getByText('New group').click(); await pick(ann.owner.user); await pick(cleo.owner.user); seen.picked = await page.locator('.picked button').count()
      await ben.button('Next').click(); await page.getByLabel('Group name').fill('Lake house'); await wait(900); await page.evaluate(() => window.nacreBack()); await wait(600); seen.back = await page.locator('.picked button').count()
      await page.evaluate(() => window.nacreBack()); await wait(600); seen.closed = !(await ben.look()).dialogs.length; if (!seen.closed) await ben.tidy()
      await ben.button('New chat').first().click(); await wait(600); seen.again = await page.locator('.picked button').count(); await ben.button('Close').last().click().catch(() => {}); await wait(400)
      await ben.button('New chat').first().click(); await wait(600); seen.over = await page.locator('.picked button').count(); await ben.tidy()
      return { there: seen.picked === 2 ? seen.back !== 2 || seen.again !== 2 || seen.over !== 0 : null, seen }
    },
  },
  B856: {
    words: 'On a bad line somebody begins a new chat, and then opens an old one from “New chat”: it waits for the other one, for a minute or longer',
    async run({ ann, ben, pair }, c) {
      const seen = {}, fay = await c.add(`fay${Date.now() % 10000}`, ['phone']); await ask(ann, 'timeline.open', { room: pair }); await ask(ann, 'timeline.send', { room: pair, text: 'We talk here', mentions: [] }); await wait(1000)
      ann.engine.line.set('hang'); const first = ask(ann, 'rooms.start_chat', { user: fay.user }); await wait(800)
      const began = Date.now(), old = ask(ann, 'rooms.start_chat', { user: ben.owner.user }); seen.room = (await Promise.race([old, wait(6000).then(() => ({}))])).room === pair; seen.took = Date.now() - began; ann.engine.line.set('good'); await Promise.all([first, old])
      return { there: !seen.room, seen }
    },
  },
  B857: {
    words: 'The details of a chat with somebody who is blocked offer to block them once more, and that deletes the chat',
    async run(_, c) {
      const gus = await c.add(`gus${Date.now() % 10000}`, ['desktop']), hana = await c.add(`hana${Date.now() % 10000}`, ['phone']), g = gus.gadgets[0], seen = {}, room = await c.together(gus, [hana])
      await ask(g, 'people.block', { user: hana.user, on: true }); await g.enter(room); await g.button('Chat details').first().click(); await wait(1000); const row = (text) => g.page.locator('.details .row', { hasText: text })
      seen.blocks = await row(/^Block /).count(); seen.unblocks = await row(/^Unblock /).count(); if (seen.unblocks) { await row(/^Unblock /).click(); seen.after = Boolean(await until(async () => await row(/^Block /).count(), 15_000)) }
      return { there: !seen.unblocks || seen.blocks > 0 || !seen.after, seen }
    },
  },
  B858: {
    words: '“Back” on a phone goes from any page of the settings straight out of them, and not to the list of pages',
    async run({ ben }) {
      const seen = {}, { page } = ben; await settings(ben, 'Account'); await wait(900); await page.evaluate(() => window.nacreBack()); await wait(600); seen.list = await page.locator('.settings .row', { hasText: 'Appearance' }).count(); await wait(500)
      await page.evaluate(() => window.nacreBack()); await wait(600); seen.out = !(await ben.look()).dialogs.length; await ben.tidy(); return { there: !(seen.list && seen.out), seen }
    },
  },
  B859: {
    words: 'Somebody asks another device to approve this one, and the system ends the page meanwhile. When they press it again nothing happens, for ten minutes',
    async run(_, c) {
      const ivy = await c.add(`ivy${Date.now() % 10000}`, ['desktop']), phone = await c.another(ivy, 'small', `ivy-new-${Date.now() % 1000}`, false), seen = {}; ivy.gadgets[0].engine.line.set('cut')
      await phone.button('Use another device').click(); seen.first = Boolean(await until(async () => (await phone.look()).dialogs.length, 15_000)); await phone.reload(); await wait(1500); seen.gone = !(await phone.look()).dialogs.length
      await pressing(phone, 'Use another device', 10_000); seen.again = Boolean(await until(async () => (await phone.look()).dialogs.length, 10_000)); ivy.gadgets[0].engine.line.set('good')
      return { there: seen.first && seen.gone ? !seen.again : null, seen }
    },
  },
  B860: {
    words: 'With the keyboard, while a chat loads slowly: whoever opens its details meanwhile is taken out of them, into the text box',
    async run({ ann, group }) {
      const seen = {}, inside = () => ann.page.evaluate(() => Boolean(document.activeElement?.closest('.details'))); await ann.home(); await ann.reload(); await until(async () => (await ann.rooms())?.length, 20_000); await ann.home(); const other = await tamper(ann, { 'timeline.open': { wait: 2500 } })
      try { await ann.page.locator('.chat-list .chat-row').filter({ hasText: 'Ben' }).first().click(); await ann.button('Chat details').first().press('Enter'); seen.before = Boolean(await until(inside, 2000)); await ann.field.waitFor({ timeout: 10_000 }); await wait(500); seen.after = await inside() } finally { await other.honest() }
      await ann.tidy(); await ann.home(); await ann.enter(group); await ann.field.waitFor({ timeout: 10_000 }); await wait(500); seen.writes = await ann.page.evaluate(() => document.activeElement?.getAttribute('aria-label')); return { there: seen.before ? !seen.after || seen.writes !== 'Message' : null, seen }
    },
  },
}

const { values: options } = parseArgs({ options: { out: { type: 'string' }, only: { type: 'string' }, part: { type: 'string' }, offset: { type: 'string', default: '0' } } })
const out = resolve(options.out)
mkdirSync(join(out, 'shots'), { recursive: true })
const c = await cast(out, { offset: Number(options.offset), seed: 'bugs', many: true })
const move = (g) => (name, args) => c.move(g, name, args)
const ann = (await c.add('ann', ['desktop'])).gadgets[0]
const ben = (await c.add('ben', ['phone'])).gadgets[0]
const cleo = (await c.add('cleo', ['desktop'])).gadgets[0]
for (const g of [ann, ben, cleo]) g.move = move(g)
const pair = await c.together(ann.owner, [ben.owner])
const second = await c.together(ann.owner, [cleo.owner])
const group = await c.together(ann.owner, [ben.owner, cleo.owner], 'Three of us')
const cast_ = { ann, ben, cleo, pair, second, group }
const results = {}, everybody = [ann, ben, cleo]
for (const g of everybody) g.size = await g.page.evaluate(() => ({ width: innerWidth, height: innerHeight }))
let last = ''
/** Tests that ask the engine by themselves take the open chat away from the page, and it stops there. So each begins with a new page. */
const afresh = () => Promise.all(Object.values(c.people).flatMap((one) => one.gadgets).map(async (g) => {
  g.engine.line.set('good'); g.engine.fullDisk(false)
  // What a test left behind when it broke off in the middle would make the next ones fail, under their names.
  Object.assign(g.engine.line, { far: 0, uploads: 0, late: null, refuse: null, hangs: null, mutes: null, forgot: null, heard: null })
  if (g.size && g.page.viewportSize?.()) await g.page.setViewportSize(g.size).catch(() => {})
  await g.tidy().catch(() => {})
  await g.reload().catch(() => {})
  await until(async () => ['home', 'Locked.'].includes((await g.look()).heading), 20_000).catch(() => {})
  for (const code of ['271828', 'long enough 8']) {
    if ((await g.look().catch(() => ({}))).heading !== 'Locked.') break
    console.log(`     ${last} left ${g.name} locked`)
    if ((await ask(g, 'app.unlock', { passcode: code })).error) continue
    await ask(g, 'app.set_passcode', { passcode: null, current: code }); await g.reload().catch(() => {})
  }
  // In the archive a chat opens another list, and the next test doesn't find its own chats there.
  for (const one of (await g.rooms().catch(() => null)) ?? []) if (one.archived) await ask(g, 'rooms.archive', { room: one.id, on: false })
  if (everybody.includes(g)) for (const other of everybody) if ((await ask(g, 'people.blocked')).people?.includes(other.owner.user)) await ask(g, 'people.block', { user: other.owner.user, on: false })
}))
for (const [id, bug] of Object.entries(BUGS).sort(([, one], [, other]) => Number(one.last ?? false) - Number(other.last ?? false))) {
  if (options.only && !options.only.split(',').includes(id)) continue
  if (options.part) { const [part, of] = options.part.split('/').map(Number); if (Number(id.slice(1)) % of !== part) continue }
  last = id
  // An engine that stands still answers nothing any more, and everything here would wait for it.
  const stands = async () => { await wait(8 * 60_000); return { there: true, seen: 'It stood still for minutes', over: true } }
  const attempt = () => Promise.race([bug.run(cast_, c), stands()]).catch((error) => ({ there: null, seen: error.message.split('\n').slice(0, 3).join(' | ') }))
  let result = await attempt()
  // The steps didn't get as far as the bug: once more from the beginning. A bug that shows isn't asked twice.
  if (result.there === null) {
    console.log(`${id} didn’t get to its end, once more: ${JSON.stringify(result.seen)}`)
    await afresh()
    result = await attempt()
  }
  if (result.over) {
    console.log(`${id} STANDS STILL  ${bug.words}`)
    process.exit(1)
  }
  const everyone = Object.values(c.people).flatMap((one) => one.gadgets)
  await ann.shot(join(out, 'shots', `${id}.png`))
  if (result.there !== false) {
    for (const g of everyone) {
      await g.shot(join(out, 'shots', `${id}-${g.name}.png`))
      const { heading, title, state, dialogs, spinners, problems, toasts } = await g.look().catch(() => ({}))
      result.seen = { said: result.seen, ...(typeof result.seen === 'object' && result.seen), [g.name]: { heading, title, state, dialogs, spinners, problems, toasts } }
    }
  }
  results[id] = { words: bug.words, ...result }
  console.log(`${id} ${result.there === null ? 'couldn’t be tried' : result.there ? 'STILL THERE' : 'not there'}  ${bug.words}\n     ${JSON.stringify(result.seen)}`)
  await afresh()
}
writeFileSync(join(out, 'bugs.json'), JSON.stringify(results, null, 1))
await c.close()
process.exit(Object.values(results).some((one) => one.there !== false) ? 1 : 0)
