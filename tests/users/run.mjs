// Lets made-up people use the real app for a while, and says what went wrong.
//
//     node tests/users/run.mjs --out <folder> [--seed 7] [--minutes 20] [--every 6] [--people asha,ravi]
//                              [--trouble 1] [--offset 0] [--calls 0]
//     node tests/users/run.mjs --out <folder> --replay <an older folder>/log.jsonl
//
// See README.md for what it needs. Findings that could help an attacker are only written to
// <out>/private, never printed.
import { appendFileSync, mkdirSync, readFileSync, statSync, writeFileSync } from 'node:fs'
import { execFileSync } from 'node:child_process'
import { join, resolve } from 'node:path'
import { parseArgs } from 'node:util'
import { cast } from './cast.mjs'
import { check } from './checks.mjs'
import { Dice, until, wait } from './dice.mjs'
import { hooks, MOVES, Skip, unlock } from './moves.mjs'
import { Phone, PHONE_MOVES } from './phone.mjs'
import { PEOPLE } from './people.mjs'
import { REPO } from './stack.mjs'

// In a round, those who have an old phone get one.
process.env.NACRE_OLD_PHONES ??= '1'

process.env.LINE_GIVES_UP ??= '15000'
const { values: options } = parseArgs({ options: { out: { type: 'string' }, seed: { type: 'string', default: String(Date.now() % 100_000) }, minutes: { type: 'string', default: '20' }, every: { type: 'string', default: '6' }, people: { type: 'string' }, trouble: { type: 'string', default: '1' }, offset: { type: 'string', default: '0' }, calls: { type: 'string', default: '1' }, days: { type: 'string', default: '0' }, replay: { type: 'string' }, only: { type: 'string' }, phone: { type: 'string' } } })
const out = resolve(options.out ?? join(REPO, '../rounds', `${options.seed}`))
for (const dir of ['', 'shots', 'private', 'world']) mkdirSync(join(out, dir), { recursive: true })
const start = Date.now()
const clock = () => +((Date.now() - start) / 1000).toFixed(2)
const write = (one) => appendFileSync(join(out, 'log.jsonl'), `${JSON.stringify({ t: clock(), ...one })}\n`)
const say = (text) => console.log(`${String(Math.round(clock())).padStart(5)} s  ${text}`)
// Once in a while this program itself grew until it ended. Then the log says when it began, and with what.
let largest = 1000
setInterval(() => {
  const now = Math.round(process.memoryUsage().heapUsed / 1e6)
  if (now < largest) return
  largest = now * 1.3
  say(`this program holds ${now} MB; ${globalThis.checking ?? 'between two comparisons'}; ${findings.length} findings of ${Math.round(JSON.stringify(findings).length / 1e6)} MB`)
}, 5000).unref()

const chosen = options.people?.split(',') ?? Object.keys(PEOPLE)
const findings = []
const counts = {}
/** Slow answers, and what the app said when something didn't work. */
const slow = {}
const complaints = {}
const calm = () => Date.now() > lastTrouble + 45_000
let lastTrouble = 0
let resting = false

/** Bugs that have their steps in bugs.mjs are said once in a round, and counted. */
const KNOWN = { 'sent-twice': null }
const told = new Set()
function finding(one) {
  const at = clock()
  findings.push({ at, seed: options.seed, ...one })
  appendFileSync(join(out, one.private ? 'private/findings.jsonl' : 'findings.jsonl'), `${JSON.stringify({ at, seed: options.seed, ...one })}\n`)
  if (KNOWN[one.check]) { if (told.has(one.check)) return; told.add(one.check) }
  say(one.private ? `!! held back: something for the security review` : `!! ${one.check}: ${one.words}${one.device ? ` [${one.device}]` : ''}`)
}

// Whoever was taken out, or left, without a connection is out for that app and still in for the server until it's back.
const halfOut = new Map()
/** Somebody has just left and told everyone, and the server says it a moment later. The app says that too. */
const hasJustLeft = (room, text, user) => { const last = whoCame(room, user).members; return /in this group any more/.test(text) && Array.isArray(last) && last.some((line) => { const [at, who, what] = line.split(' '); return what === 'leave' && text.includes(who) && (Date.now() - Date.parse(`${new Date().toISOString().slice(0, 11)}${at}Z`)) < 90_000 }) }
// Whoever leaves tells the others first. On a bad line the server hears of it half a minute later, and only then is it
// known here that they left.
const isOnTheWayOut = async (room, text, user) => {
  const isKnown = () => hasJustLeft(room, text, user) || clock() - (halfOut.get(room) ?? -Infinity) < 300
  if (isKnown()) return true
  if (!/in this group any more/.test(text)) return false
  for (let times = 0; times < 24; times++) { await new Promise((then) => setTimeout(then, 5000)); if (isKnown()) return true }
  return false
}
hooks.strange = async (g, room, text) => !(await isOnTheWayOut(room, text, g.owner.user)) && finding({ check: 'stranger', words: 'The app says that nobody let somebody into the group', device: g.name, room: names.get(room), seen: { text: text.split('\n')[0], log: g.said?.(/Nobody let/), ...whoCame(room, g.owner.user) } })
/** Who came into a chat, who asked them and when, and what this person's devices know of it. */
function whoCame(room, user) {
  try {
    const members = world.ask(`select e.sender who, e.state_key whom, e.origin_server_ts at, j.json json from events e join event_json j using (event_id) where e.room_id = '${room}' and e.type = 'm.room.member' and e.rejection_reason is null order by e.stream_ordering`)
    const people = world.ask(`select content from room_account_data where room_id = '${room}' and user_id = '${user}' and account_data_type = 'io.github.orion2809.people'`)[0]?.content
    return { members: members.map((one) => `${new Date(one.at).toISOString().slice(11, 23)} ${one.who} ${JSON.parse(one.json).content.membership} ${one.whom}`), people: people && JSON.parse(people) }
  } catch (error) { return { members: String(error).slice(0, 100) } }
}
// ------------------------------------------------- names that also hold when a round is played again
const names = new Map()
const made = new Map()
function heard(gadget, one) {
  if (/^rooms\.start_/.test(one.command) && one.room && !names.has(one.room)) {
    const nth = (made.get(gadget.name) ?? 0) + 1
    made.set(gadget.name, nth)
    names.set(one.room, `${gadget.name}/${nth}`)
  }
  if (['offline', 'removed_later'].includes(one.error?.code) && ['rooms.remove', 'rooms.leave'].includes(one.command) && one.args?.room) halfOut.set(one.args.room, clock())
  if (one.error) {
    const key = `${one.command}: ${one.error.code} ${one.error.message}`.slice(0, 200)
    ;(complaints[key] ??= { times: 0, calm: 0, first: clock(), device: gadget.name }).times++
    if (calm()) complaints[key].calm++
    write({ kind: 'refused', gadget: gadget.name, command: one.command, error: one.error, ms: one.ms })
  }
  if (one.ms > 3000 && calm()) (slow[one.command] ??= []).push(one.ms)
}
const PLACES = ['room', 'other']
const EVENTS = ['event', 'first', 'second']
const outward = (args) => Object.fromEntries(Object.entries(args).map(([key, value]) => [key, PLACES.includes(key) ? (names.get(value) ?? value) : EVENTS.includes(key) ? (book.events.get(value)?.split(' ')[1] ?? value) : value]))
function inward(args) {
  const room = (name) => [...names].find(([, one]) => one === name)?.[0] ?? name
  const place = room(args.room)
  const event = (token) => [...book.events].filter(([, key]) => key === `${place} ${token}`).at(-1)?.[0] ?? token
  return Object.fromEntries(Object.entries(args).map(([key, value]) => [key, PLACES.includes(key) ? room(value) : EVENTS.includes(key) ? event(value) : value]))
}

// Clocks that are wrong by some minutes are common. Kofi's phone is late, Mei's tablet is early.
const { world, book, people, context, register, resume, close } = await cast(out, { seed: options.seed, offset: Number(options.offset), heard, ...(options.phone && { phone: { who: chosen[0], kind: options.phone } }), skews: options.trouble !== '0' ? { 'kofi-phone': -420, 'mei-tablet': 200, 'sofia-desktop': 3600 } : {} })
context.calls = options.calls !== '0'

// ------------------------------------------------------------------------------- one device's day
/** A real phone can do less in some ways, and more in others. */
const movesOf = (g) => (g instanceof Phone ? Object.fromEntries(Object.entries(PHONE_MOVES).filter(([name, one]) => (!one.only || one.only === g.kind) && !(g.kind === 'linux' && name === 'voice'))) : MOVES)
async function act(g, name, args) {
  counts[name] = (counts[name] ?? 0) + 1
  const quietBefore = calm() && g.engine.line.mode === 'good'
  write({ kind: 'move', gadget: g.name, move: name, args: outward(args), line: g.engine.line.mode })
  if (name === 'block') g.owner.everBlocked.add(args.contact)
  try {
    const result = await movesOf(g)[name].go(g, args, context)
    if (result?.finding) finding({ check: result.finding, words: result.words, device: g.name, private: result.private, seen: result.seen, move: name, args: outward(args), calm: quietBefore })
    if (result?.note) write({ kind: 'note', gadget: g.name, move: name, note: result.note })
  } catch (error) {
    if (error instanceof Skip) return write({ kind: 'skip', gadget: g.name, move: name, why: error.message })
    // It was deleted, or its time was over, while somebody had their finger on it. Whether anything is missing is compared later.
    if (args.event && await g.messages().then((all) => all.length > 0 && !all.some((one) => one.event === args.event), () => false)) { await g.tidy().catch(() => {}); return write({ kind: 'skip', gadget: g.name, move: name, why: 'the message went meanwhile' }) }
    const words = error.message.replace(/\u001b\[\d+m/g, '').split('\n').filter(Boolean).filter((line, at, all) => at < 5 || at > all.length - 5).join(' | ').slice(0, 900)
    const seen = await g.look().catch((problem) => ({ problem: String(problem) }))
    const quiet = quietBefore && calm() && !seen.blocked && !seen.changed && !seen.incoming && !(name === 'accept' && seen.waiting?.length) && g.engine.line.mode === 'good'
    write({ kind: 'failed', gadget: g.name, move: name, words, calm: quiet, seen })
    const picture = `move-${name}-${g.name}-${Math.round(clock())}.png`
    await g.shot(join(out, 'shots', picture))
    if (quiet) finding({ check: `couldn’t-${name}`, words: words.split(' | ')[0], device: g.name, picture, move: name, args: outward(args), seen })
    await g.tidy().catch(() => {})
  }
  const now = await g.look().catch(() => null)
  if (now?.wide) finding({ check: 'too-wide', words: 'The page is wider than the screen', device: g.name, seen: { title: now.title, size: now.size }, picture: await g.shot(join(out, 'shots', `wide-${g.name}-${Math.round(clock())}.png`)).then(() => `wide-${g.name}-${Math.round(clock())}.png`) })
}
async function live(g, end) {
  const [short, long] = g.owner.pace
  while (Date.now() < end) {
    if (g.borrowed) { await wait(300); continue }
    if (resting) { g.resting = true; await wait(200); continue }
    g.resting = false
    const list = Object.entries(movesOf(g)).filter(([name]) => !options.only || options.only.split(',').includes(name)).map(([name, move]) => [name, move.often * (g.owner.likes?.[name] ?? 1)])
    const now = await g.look().catch(() => ({}))
    // The app isn't where it should be, for example because it was opened without a connection.
    // The app lock was on, because its move was interrupted, and nobody pressed anything for minutes.
    if (now.heading === 'Locked.' && g.owner.code) await unlock(g).catch(() => {})
    // A new recovery key was on the screen when its move was interrupted. The person goes on there.
    else if (now.heading === 'Keep this somewhere safe.' && (g.keyWaits = (g.keyWaits ?? 0) + 1) % 5 === 0) {
      const key = (await g.page.getByTestId('recovery-key').locator('span').allTextContents().catch(() => [])).join(' ')
      await g.page.getByRole('button', { name: 'I kept it' }).click({ timeout: 2000 }).catch(() => {})
      await g.page.getByLabel('Last group').fill(key.split(' ').at(-1), { timeout: 2000 }).then(() => { g.owner.key = key }).catch(() => {})
      await g.button('Done').click({ timeout: 4000 }).catch(() => {})
    // The move that signs a device in again was interrupted before it approved the device.
    } else if (now.heading === 'Approve this device.' && g.owner.key && (g.approves = (g.approves ?? 0) + 1) % 8 === 0) {
      await g.page.getByLabel('Recovery key').fill(g.owner.key, { timeout: 2000 }).catch(() => {})
      await g.button('Approve with the key').click({ timeout: 4000 }).catch(() => {})
    } else if (now.heading && !['home', 'splash'].includes(now.heading)) {
      if ((g.lostFor = (g.lostFor ?? 0) + 1) > 20) {
        g.lostFor = 0
        finding({ check: 'not-at-home', words: `The app shows “${now.heading}” instead of the chats`, device: g.name, seen: { line: g.engine.line.mode, online: now.online, page: await g.page.locator('main, #root').first().innerText({ timeout: 2000 }).then((text) => text.replace(/\s+/g, ' ').slice(0, 500), () => null), busy: await g.page.locator('[aria-busy="true"]').count().catch(() => null), engine: g.said?.(/WARN|ERROR/) ?? null } })
        g.engine.line.set('good')
        await wait(1500)
        await g.reload().catch(() => {})
        await until(async () => (await g.look()).heading === 'home', 15_000)
        // Signing in on a new phone didn't get through, or keeping a new key. Its owner goes on there.
        await resume(g).then((note) => note && write({ kind: 'note', gadget: g.name, note }), (error) => write({ kind: 'failed', gadget: g.name, move: 'resume', calm: false, words: error.message.split('\n').slice(0, 4).join(' | ') }))
      }
      await wait(500)
      continue
    }
    g.lostFor = 0
    // Whoever is called answers now, or not at all.
    const name = now.incoming && movesOf(g).declinecall && g.dice.chance(0.8) ? g.dice.weigh([['answer', 4], ['declinecall', 1]]) : now.invites && g.dice.chance(0.7) ? 'accept' : g.dice.weigh(list)
    const args = await movesOf(g)[name].plan(g, g.context).catch((error) => { write({ kind: 'plan-failed', gadget: g.name, move: name, words: error.message.split('\n')[0] }); return null })
    if (args && !resting) await act(g, name, args)
    if (g.dice.chance(0.3) && !g.borrowed) await g.tidy().catch(() => {})
    await wait(args ? g.dice.between(short, long) : 60)
  }
  g.resting = true
}

// ----------------------------------------------------------------------------------- bad luck
/** What a line does less often, see stack.mjs: a Wi-Fi with its own page, a server that is ill or wants fewer requests,
 *  connections that died without a word, and answers, news or files that don't come while everything else does. */
const RARER = [['portal', 1.5], ['stale', 2], ['ill', 1], ['toofast', 1], ['lost', 1.5], ['deaf', 1], ['halfway', 1], ['nonews', 1], ['files', 1], ['nohistory', 0.5]]
async function trouble(end) {
  const dice = new Dice(`${options.seed} trouble`)
  const much = Number(options.trouble)
  if (!much) return
  while (Date.now() < end) {
    await wait(dice.between(4000, 16_000) / much)
    if (resting) continue
    const all = Object.values(people).flatMap((one) => one.gadgets)
    const g = dice.pick(all)
    const what = dice.weigh([['cut', 5], ['lossy', 5], ['slow', 3], ['hang', 3], ['moved', 3], ['gate', 2], ['sluggish', 3], ['full', 0.8], ['server', 1], ['killserver', 0.7], ['media', 1.2], ...RARER])
    const ms = dice.between(3000, 25_000)
    write({ kind: 'trouble', what, gadget: g.name, ms })
    counts[`trouble: ${what}`] = (counts[`trouble: ${what}`] ?? 0) + 1
    await misfortune(what, g, ms)
  }
}
async function misfortune(what, g, ms) {
  if (['cut', 'lossy', 'slow', 'hang', 'moved', 'gate'].includes(what) || RARER.some(([name]) => name === what)) {
    g.engine.line.set(what)
    g.troubled = Date.now()
    // The others go on meanwhile, so nobody waits for this one.
    void wait(ms).then(() => { if (!resting) g.engine.line.set('good'); lastTrouble = Math.max(lastTrouble, Date.now() - 25_000) })
  } else if (what === 'sluggish') {
    // A real phone can't be made slower from here.
    if (g.kind) return
    const answersWithin = (most) => g.page.evaluate((most) => { window.ear.sluggish = most }, most).catch(() => {})
    await answersWithin(1500)
    void wait(ms).then(() => answersWithin(Number(process.env.NACRE_SLUGGISH ?? 0)))
    lastTrouble = Math.max(lastTrouble, Date.now() + ms - 25_000)
  } else if (what === 'full') {
    g.engine.fullDisk(true)
    g.diskFull = [...(g.diskFull ?? []), Date.now()]
    void wait(Math.min(ms, 12_000)).then(() => g.engine.fullDisk(false))
    lastTrouble = Date.now()
  } else if (what === 'media') {
    world.freezeMedia()
    await wait(Math.min(ms, 15_000))
    world.wakeMedia()
    lastTrouble = Date.now()
  } else {
    lastTrouble = Date.now() + ms
    await (what === 'server' ? world.stopServer() : world.killServer())
    await wait(Math.min(ms, 15_000))
    await world.startServer()
    lastTrouble = Date.now()
  }
}
/** Some people always have a bad connection. */
async function badLines(end) {
  while (Date.now() < end) {
    await wait(5000)
    if (resting) continue
    for (const one of Object.values(people)) {
      if (!one.line || options.trouble === '0') continue
      const [g] = one.gadgets
      if (g.dice.chance(one.line[1] / 3)) g.engine.line.set(one.line[0] === 'any' ? g.dice.pick(['cut', 'lossy', 'slow', 'hang', 'moved']) : one.line[0])
      else if (g.dice.chance(0.4)) g.engine.line.set('good')
    }
  }
}

// --------------------------------------------------------------------------------- the round
const costs = []
async function rest(label) {
  resting = true
  const all = Object.values(people).flatMap((one) => one.gadgets)
  await until(async () => all.every((g) => g.resting), 90_000, 200)
  for (const g of all) g.borrowed = false
  say(`${label}: everyone stops, now comparing`)
  write({ kind: 'rest', label })
  // The line broke while someone signed in on a new phone or made a new key, and then everyone stopped. They go on.
  for (const g of all) {
    if (!g.owner.key || !g.engine.alive() || !['signed_out', 'needs_approval', 'needs_recovery'].includes((await g.look().catch(() => ({}))).state)) continue
    g.engine.line.set('good'); g.engine.fullDisk(false)
    await g.reload()
    await wait(1500)
    await resume(g).then((note) => note && write({ kind: 'note', gadget: g.name, note }), async (error) => finding({ check: 'no-way-on', words: 'On a good line someone can’t go on with signing in or with a new recovery key', device: g.name, seen: { error: error.message.split('\n')[0], ...(await g.look().catch(() => ({}))) } }))
  }
  // A page or an engine that never answers would hold everyone up until the machine is taken away, and nobody would know which one it was.
  const still = setTimeout(async () => {
    const soon = (work, ms = 8000) => Promise.race([Promise.resolve().then(work).then((said) => JSON.stringify(said ?? null).slice(0, 200), (error) => `error: ${error.message.slice(0, 120)}`), wait(ms).then(() => 'no answer')])
    for (const g of all) finding({ check: 'stands-still', words: 'The comparison never ended', device: g.name, label, seen: { page: await soon(() => g.page.evaluate(() => [document.visibilityState, location.hash])), look: await soon(async () => { const { heading, state, title, dialogs, spinners, waiting } = await g.look(); return { heading, state, title, dialogs, spinners, waiting } }), engine: await soon(() => g.page.evaluate(() => window.ear.run('app.state').then((said) => said.phase))), chats: await soon(async () => (await g.rooms())?.length) } })
    await Promise.race([save(), wait(20_000)]); process.exit(1)
  }, 25 * 60_000)
  const list = await check({ world, book, people, shots: join(out, 'shots'), note: (one) => write({ kind: 'checked', ...one }) })
  clearTimeout(still); globalThis.checking = undefined
  // The same thing on ten messages is one finding with ten examples.
  const grouped = new Map()
  for (const one of list) { const key = `${one.check} ${one.device ?? ''} ${one.room ?? ''} ${one.check.startsWith('error') ? one.words : ''}`; grouped.set(key, grouped.has(key) ? { ...grouped.get(key), times: grouped.get(key).times + 1 } : { ...one, times: 1 }) }
  for (const one of grouped.values()) finding({ ...one, room: names.get(one.room) ?? one.room, label })
  const cost = Object.fromEntries(await Promise.all(all.map(async (g) => [g.name, await g.cost()])))
  const disk = Number(execFileSync('du', ['-sm', join(out, 'world/devices')]).toString().split('\t')[0])
  costs.push({ t: clock(), disk, db: Math.round((statSync(world.db, { throwIfNoEntry: false })?.size ?? 0) / 1e6), devices: cost })
  write({ kind: 'cost', disk, devices: cost })
  for (const g of all) if (!g.engine.alive()) await g.engine.up().then(() => g.reload())
  await save()
  resting = false
}
async function save() {
  const result = {
    seed: options.seed, began: new Date(start).toISOString(), seconds: clock(), people: chosen, commit: execFileSync('git', ['-C', REPO, 'rev-parse', '--short', 'HEAD']).toString().trim(),
    actions: Object.fromEntries(Object.entries(counts).toSorted(([, a], [, b]) => b - a)), messages: [...book.notes.values()].reduce((sum, one) => sum + one.sent, 0),
    findings: findings.filter((one) => !one.private).reduce((all, one) => ({ ...all, [one.check]: (all[one.check] ?? 0) + 1 }), {}), held_back: findings.filter((one) => one.private).length,
    complaints, slow: Object.fromEntries(Object.entries(slow).map(([command, all]) => [command, { times: all.length, longest: Math.max(...all) }])), costs,
  }
  writeFileSync(join(out, 'result.json'), JSON.stringify(result, null, 1))
  return result
}

process.on('SIGINT', async () => { await save(); await world.close(); process.exit(130) })
try {
  say(`seed ${options.seed}, ${chosen.length} people`)
  for (let at = 0; at < chosen.length; at += 4) await Promise.all(chosen.slice(at, at + 4).map(register))
  say(`everyone has an account, ${Object.values(people).flatMap((one) => one.gadgets).length} devices`)
  write({ kind: 'start', options })
  if (options.replay) {
    const lines = readFileSync(options.replay, 'utf8').trim().split('\n').map((line) => JSON.parse(line))
    const zero = lines.find((one) => one.kind === 'start').t
    const mine = clock()
    const all = Object.fromEntries(Object.values(people).flatMap((one) => one.gadgets).map((g) => [g.name, g]))
    const queues = {}
    for (const one of lines) {
      if (one.kind === 'rest') { await Promise.all(Object.values(queues)); await rest(one.label); continue }
      if (!['move', 'trouble'].includes(one.kind)) continue
      await wait(Math.max(0, (one.t - zero - (clock() - mine)) * 1000))
      if (one.kind === 'trouble') { void misfortune(one.what, all[one.gadget], one.ms); continue }
      const g = all[one.gadget]
      if (g) queues[one.gadget] = (queues[one.gadget] ?? Promise.resolve()).then(() => act(g, one.move, inward(one.args)))
    }
  } else {
    // Something to talk about from the first minute.
    const opener = new Dice(`${options.seed} start`)
    const [first, ...others] = Object.values(people).map((one) => one.gadgets[0]).sort((a, b) => Number(a instanceof Phone) - Number(b instanceof Phone))
    await act(first, 'newgroup', { name: 'Everyone', who: others.map((g) => g.owner.user) })
    for (const g of others.slice(0, 6)) if (!(g instanceof Phone)) await act(g, 'newchat', { who: opener.pick(Object.values(people).filter((one) => one !== g.owner)).user })
    const end = Date.now() + Number(options.minutes) * 60_000
    const everyone = () => Object.values(people).flatMap((one) => one.gadgets)
    const lives = [...everyone().map((g) => live(g, end)), trouble(end), badLines(end)]
    hooks.came = (g) => { write({ kind: 'note', gadget: g.name, note: 'a new device' }); lives.push(live(g, end)) }
    let day = 0
    for (let round = 1; Date.now() < end; round++) {
      await wait(Math.min(Number(options.every) * 60_000, Math.max(0, end - Date.now())))
      if (Date.now() < end) await rest(`round ${round}`)
      if (day < Number(options.days)) {
        // A night passes for everyone at once.
        // A device that begins later would live in the day before.
        hooks.came = null
        day++
        write({ kind: 'trouble', what: 'day', days: day })
        world.clock(day * 86_400)
        book.ahead += 86_400_000
        for (const g of everyone()) { g.skew += 86_400; await g.page.evaluate((skew) => window.shiftClock(skew), g.skew * 1000).catch(() => {}) }
        lastTrouble = Date.now()
      }
    }
    // Somebody can have got a new device meanwhile.
    for (const one of lives) await one
  }
  await rest('at the end')
} catch (error) {
  finding({ check: 'round-broke', words: error.message.split('\n')[0], seen: error.stack?.slice(0, 1500) })
  for (const g of Object.values(people).flatMap((one) => one.gadgets)) await g.shot(join(out, 'shots', `broke-${g.name}.png`))
}
const result = await save()
say(`${result.messages} messages, ${Object.values(counts).reduce((a, b) => a + b, 0)} actions. Findings: ${JSON.stringify(result.findings)}, held back: ${result.held_back}`)
await close()
process.exit(0)

