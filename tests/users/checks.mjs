// After a while of use everyone stops, the trouble ends, and everything has to be right again.
import { DatabaseSync } from 'node:sqlite'
import { until, wait } from './dice.mjs'
import { rights, TOKEN } from './book.mjs'

/** Who the server says is in a chat's call. */
const calls = (events) => [...new Map(events.filter((one) => one.type === 'org.matrix.msc3401.call.member').map((one) => [one.key, one])).values()].filter((one) => Object.keys(one.content).length).map((one) => `${one.key} since ${new Date(one.at).toISOString().slice(11, 19)}`)
/** Changes that the app itself shows as a line of their own. */
const plain = (text) => text.replace(/\s+/g, ' ').trim()

/** In which of a person's backups a key is, and which backups they have had. */
function inBackup(world, user, session) {
  let db
  try {
    db = new DatabaseSync(world.db, { readOnly: true })
    return {
      in: db.prepare('SELECT version FROM e2e_room_keys WHERE user_id = ? AND session_id = ?').all(user, session ?? '').map((one) => one.version),
      all: db.prepare('SELECT version, deleted, (SELECT count(*) FROM e2e_room_keys k WHERE k.user_id = v.user_id AND k.version = v.version) AS keys FROM e2e_room_keys_versions v WHERE user_id = ?').all(user).map((one) => `${one.version}: ${one.keys}${one.deleted ? ' deleted' : ''}`),
    }
  } catch (error) { return String(error).slice(0, 80) } finally { db?.close() }
}

/**
 * @returns findings: { check, words, seen, room, device, private }
 * `private` ones could help someone to attack and are never printed.
 */
export async function check({ world, book, people, note, shots }) {
  let found = []
  const add = (check, words, more = {}) => found.push({ check, words, ...more })
  const gadgets = Object.values(people).flatMap((one) => one.gadgets)

  // ---------------------------------------------------- coming to rest
  globalThis.checking = 'coming to rest'
  world.wakeMedia()
  for (const g of gadgets) { g.engine.line.set('good'); g.engine.fullDisk(false) }
  await Promise.all(gadgets.map(async (g) => {
    if (!g.engine.alive()) add('engine-died', 'The app’s engine ended by itself', { device: g.name })
    for (let tries = 0; tries < 5 && (await g.look()).call; tries++) { if ((await g.look()).dialogs.length) await g.tidy(); await g.button('Leave the call').first().click({ timeout: 4000 }).catch(() => {}); await wait(500) }
    if ((await g.look()).call) add('call-stays', 'A call can’t be left', { device: g.name, seen: await g.look() })
    await g.tidy()
  }))
  const quiet = await until(async () => {
    const all = await Promise.all(gadgets.map((g) => g.look()))
    return all.every((one) => ['online', null, undefined].includes(one.online) && !one.offline && !one.waiting.length)
  }, 90_000, 1000)
  if (!quiet) for (const g of gadgets) {
    const now = await g.look()
    if (now.offline || (now.online && now.online !== 'online')) add('stays-offline', 'The app doesn’t come back online after the connection is good again', { device: g.name, seen: { online: now.online, offline: now.offline } })
    for (const one of now.waiting) if (one.ms > 60_000) add('endless-wait', `Something never ends: ${one.command}`, { device: g.name, seen: one })
  }
  await wait(4000)

  /** How many times a device was asked for a chat's details. */
  let asked = 0
  // Something can still be on its way at the first look. What is wrong at the second one, a good
  // while later, stays wrong.
  const early = found
  let rooms = 0
  /** What the server holds, as of the last look. */
  let truth = new Map()
  const looks = []
  const shown = new Map()
  for (const second of [false, true]) {
    found = []
    await compare(second ? new Set(looks[0].filter((one) => one.room).map((one) => `${one.device ?? ''} ${one.room}`)) : null)
    looks.push(found)
    if (!looks[0].length) break
    if (!second) { note?.({ first: looks[0].reduce((all, one) => ({ ...all, [one.check]: (all[one.check] ?? 0) + 1 }), {}) }); await wait(looks[0].some((one) => one.check === 'call-ghost') ? 45_000 : 12_000) }
  }
  const same = (one) => `${one.check} ${one.device ?? ''} ${one.room ?? ''}`
  const again = new Set((looks[1] ?? []).map(same))
  found = [...early, ...looks[0].filter((one) => /^(error|window|engine)/.test(one.check)), ...(looks[1] ?? [])]
  note?.({ passing: looks[0].filter((one) => !again.has(same(one)) && !/^(error|window|engine)/.test(one.check)).map(({ check, device, room, seen }) => ({ check, device, room, seen })).slice(0, 40) })

  async function compare(only) {
  // Whether someone had left a chat, or was removed from it, at a moment.
  const left = (room, user, at) => at && truth.get(room)?.findLast((event) => event.type === 'm.room.member' && event.key === user && event.at < at + 5000)?.content.membership === 'leave'
  /** Whether someone went out of a chat, or was taken out, after this moment. */
  const wentOut = (room, user, since) => truth.get(room)?.some((event) => event.type === 'm.room.member' && event.key === user && event.at > since - 5000 && ['leave', 'ban'].includes(event.content.membership)) ?? false
  /** And in again after that. Whoever only went out still has the chat as it was, with what they could never open. */
  const cameBack = (room, user, since) => {
    const ways = truth.get(room)?.filter((event) => event.type === 'm.room.member' && event.key === user && event.at > since - 5000) ?? []
    const out = ways.findIndex((event) => ['leave', 'ban'].includes(event.content.membership))
    return out >= 0 && ways.slice(out).some((event) => event.content.membership === 'join')
  }
  // ------------------------------------------------- what every device shows
  globalThis.checking = 'what every device shows'
  await Promise.all(gadgets.map(async (g) => {
    const mine = shown.get(g) ?? new Map()
    shown.set(g, mine)
    const list = ((await g.rooms()) ?? []).filter((one) => !one.invited && (!only || only.has(`${g.name} ${one.id}`) || only.has(` ${one.id}`)))
    if (!only) mine.clear()
    for (const room of list) {
      // The app lock can have been left on by a step that broke off, and nobody presses anything now.
      if (g.owner.code && (await g.look()).heading === 'Locked.') { await g.page.getByLabel('Passcode').fill(g.owner.code).catch(() => {}); await g.button('Unlock').click().catch(() => {}); await until(async () => (await g.look()).heading === 'home', 20_000) }
      if (!(await g.enter(room.id).catch(() => false))) {
        if ((await g.rooms())?.some((one) => one.id === room.id && !one.invited)) add('chat-won’t-open', 'A chat in the list doesn’t open', { device: g.name, room: room.id, seen: await g.look() })
        continue
      }
      let { whole, how, list: messages } = await g.all()
      if (!whole) add('history-won’t-load', 'The beginning of a chat never loads', { device: g.name, room: room.id, seen: { ...(({ spinners, waiting, online, offline, status }) => ({ spinners, waiting, online, offline, status }))(await g.look()), line: g.engine?.line?.now?.(), messages: messages.length, asked: await g.askOlder(room.id), state: { left: room.left, over: room.over, people: room.people, removed: room.removed }, how } })
      // What is still on its way gets a minute and a half more.
      if (messages.some((one) => ['sending', 'waiting'].includes(one.state))) { await until(async () => !(await g.messages()).some((one) => ['sending', 'waiting'].includes(one.state)), 90_000, 1000); messages = await g.messages() }
      messages.readAt = book.now()
      // Until this person says that a new identity is fine, what was deleted with it doesn't count here.
      // Until they accept somebody's new identity, nothing of that person's opens, changes or reacts. A slow phone shows the question late.
      messages.undecided = (await g.look()).changed || Boolean(await g.page.evaluate((room) => window.ear.run('trust.changed', { room }).then(({ people }) => people.length, () => 0), room.id).catch(() => 0))
      mine.set(room.id, messages)
      book.seen(room.id, messages)
      await g.toEnd()
      await wait(250)
    }
    await g.home()
  }))
  await wait(2500)

  // ------------------------------------------------------------- compare
  globalThis.checking = 'compare'
  truth = book.server()
  rooms = truth.size
  const byUser = new Map(Object.values(people).map((one) => [one.user, one]))
  for (const g of gadgets) {
    const user = g.owner.user
    const list = new Map(((await g.rooms()) ?? []).map((one) => [one.id, one]))
    for (const [room, messages] of shown.get(g)) {
      const events = truth.get(room) ?? []
      const { map: may } = rights(events, user)
      const order = new Map(events.map((one, at) => [one.id, at]))
      const byId = new Map(events.map((one) => [one.id, one]))
      const where = { device: g.name, room }
      const ids = messages.filter((one) => one.event).map((one) => one.event)
      if (new Set(ids).size !== ids.length) add('shown-twice', 'The same message is shown twice', { ...where, seen: ids.filter((one, at) => ids.indexOf(one) !== at) })
      const places = ids.map((id) => order.get(id)).filter((at) => at !== undefined)
      const wrong = places.findIndex((at, index) => index > 0 && at < places[index - 1])
      // Written at the same moment, two messages can stand either way round: the server itself has two orders.
      const depth = new Map(events.map((one) => [one.id, one.depth]))
      const known = ids.filter((id) => order.has(id)), behind = known.find((id, index) => index > 0 && order.get(id) < order.get(known[index - 1]) && depth.get(id) < depth.get(known[index - 1]))
      const really = Boolean(behind), spot = ids.indexOf(behind)
      if (wrong > 0 && really) add('order', 'Messages stand in another order than on the server', { ...where, seen: {
        near: messages.filter((one) => one.event).slice(Math.max(0, spot - 3), spot + 4).map(({ event, text, own }) => ({ text: text.slice(-20), own, place: order.get(event) ?? null, depth: depth.get(event) ?? null, at: byId.get(event)?.at ?? null })),
        of: ids.length, engine: { ...(await g.diagnose(room, behind)), tail: undefined },
      } })
      for (const one of messages) {
        // A change that the app holds back until somebody's new identity is accepted says so.
        if (['sending', 'waiting'].includes(one.state) && one.tick !== 'Not sent yet') add('never-leaves', 'A message stays on “sending” although the connection is good', { ...where, seen: one })
        // One kind of the test users' files is a picture that nothing can open.
        if (one.broken && !/photo (broken|logo) #/.test(one.file)) add('picture-broken', 'A picture doesn’t load', { ...where, seen: `${one.file} ${one.why ?? ''}` })
        // To someone who has left a chat for two nothing goes any more, and the app says so.
        const alone = list.get(room)?.direct && events.findLast((other) => other.type === 'm.room.member' && other.key !== user)?.content.membership === 'leave'
        // Someone without a connection can write in a group that they were removed from a minute ago.
        if (one.state === 'failed' && !alone && !wentOut(room, user, ([...book.notes.values()].find((note) => note.token === TOKEN.exec(one.text)?.[1])?.at ?? 0) - 120_000) && !g.owner.everBlocked.size && !/^film /.test(one.file ?? '')) {
          const told = (await g.diagnose(room, null)).tail
          // Somebody in the chat started over. Until this person accepts that, the app keeps the message back, and says so.
          // Or somebody joined since it was written, and it waits for a “Try again”.
          const waits = told?.some((other) => ['identity_changed', 'joined_since'].includes(other.problem) && other.text && one.text.endsWith(other.text))
          if (!waits) add('failed-stays', 'A message couldn’t be sent, although the connection is good again', { ...where, seen: { ...one, told, log: g.unsent?.() } })
        }
        if (!one.event) continue
        const right = may.get(one.event)
        if (right && !right.may && !right.sameTime && !one.quiet && !one.own) add('reads-without-right', 'Someone who isn’t in the group reads a message', { ...where, private: true, seen: one })
        const sent = byId.get(one.event)
        if (one.quiet && !messages.undecided && /doesn’t have the key|around the time you were added/.test(one.text)) {
          const sender = byUser.get(sent?.sender)
          const before = g.approved && sent?.at < g.approved
          // Written in the last moments of a phone that is gone, and its keys with it.
          if (before && g.approved - sent.at < 30_000) continue
          // Their own words from a device that they removed a moment later. Whoever removed it takes no keys from it any more.
          if (sent?.sender === user && g.owner.removals?.some((at) => sent.at > at - 30_000 && sent.at < at + 30_000)) continue
          // The app leaves those out from before the chat was deleted. Another device of theirs can have been told later.
          if (!before && sent && cameBack(room, user, sent.at + 5000)) { add('unreadable-again', 'After a new invitation, messages stand there that were deleted with the chat', { ...where, seen: { event: one.event, at: sent.at, sender: sender?.id, ways: events.filter((other) => other.type === 'm.room.member' && other.key === user).slice(-8).map((other) => [other.at, other.content.membership, other.sender === user ? 'own' : 'others']), key: g.keyStory?.(sent.content.session_id, user) } }); continue }
          add(before ? 'unreadable-history' : right?.since < 15_000 ? 'unreadable-new-member' : 'unreadable', `A message can’t be opened: “This device doesn’t have the key for this message”${before ? ' (sent before this device was signed in)' : right?.since < 15_000 ? ' (sent just after this person was invited)' : ''}`, { ...where, seen: { event: one.event, at: sent?.at, afterJoining: right?.since, sender: sender?.id, senderDevices: sender?.gadgets.length, mine: g.approved, fullDisk: g.diskFull ?? null, from: sent?.content.device_id ?? null, session: sent?.content.session_id?.slice(0, 8), before: events.filter((other) => other.content.session_id === sent?.content.session_id && other.at < sent.at).length, key: { theirs: (sender?.gadgets ?? []).map((other) => other.keyStory?.(sent?.content.session_id, user)), mine: g.keyStory?.(sent?.content.session_id, user), carried: (sender?.gadgets ?? []).flatMap((other) => other.keyStory?.(sent?.content.session_id, user)?.given ?? []).flatMap((one) => one.slice(1)).map((one) => g.carried?.(one.split(' by ')[1])), saved: inBackup(world, user, sent?.content.session_id) }, signedIn: g.signedIn, theirs: (sender?.gadgets ?? []).map((other) => [other.name, other.approved ?? null, other.aboutKeys?.(sent?.at)]), log: g.aboutKeys?.(sent?.at) } })
        }
        // Whoever has removed a device of theirs believes nothing that this one could have put into the backup (369).
        if (one.warning && !(g.owner.removals && /came from elsewhere/.test(one.warning))) add('warning', `A message carries a warning: ${one.warning}`, { ...where, seen: { event: one.event, sender: sent?.sender } })
      }
      // What the server has and this person may read has to be there.
      const there = new Set(ids)
      for (const one of events) {
        if (one.type !== 'm.room.encrypted' || one.relation === 'm.replace' || one.relation === 'm.annotation' || one.redacted || there.has(one.id)) continue
        const right = may.get(one.id)
        if (!right?.may || right.sameTime) continue
        // Taken out, and invited again by someone they blocked: the app says nothing of that.
        if (right.invited && list.get(room)?.over) continue
        const key = book.events.get(one.id)
        const text = book.notes.get(key)
        if (!text) continue
        const fate = book.fate(room, text.at)
        if (fate.kind !== 'stays') continue
        // Whoever leaves a chat deletes it, and what was said until then stays away when they're asked back.
        if (wentOut(room, user, one.at)) continue
        const blocked = g.owner.everBlocked.has(one.sender)
        // What shows nowhere went by a timer that its sender's phone still had.
        const others = gadgets.some((other) => other !== g && shown.get(other).get(room)?.some((shows) => shows.event === one.id))
        // Written while the invitation was still on its way through the server: for the server it came before.
        if (!blocked && others) add(right.since < 5000 ? 'missing-new-member' : 'missing', 'A message that others see isn’t there', { ...where, seen: { event: one.id, token: text.token, at: one.at, afterJoining: right.since, invited: right.invited, engine: await g.diagnose(room, one.id, one.at) } })
      }
      // The list says the same as the chat.
      const line = list.get(room)
      const last = messages.filter((one) => one.event && !one.quiet).at(-1)
      if (line && last) {
        // Whether reading it once more helps says where it's stuck: at the screen, or in the engine.
        const again = line.unread > 0 ? await g.page.evaluate((room) => window.ear.run('timeline.read', { room }).then(() => new Promise((then) => setTimeout(then, 4000))).then(() => window.ear.run('rooms.list')).then((all) => (all.rooms ?? all).find((one) => one.id === room)?.unread, (error) => error.message), room).catch(() => null) : 0
        if (line.unread > 0) add('unread-stays', 'A chat still counts unread messages after everything was read', { ...where, seen: { unread: line.unread, again, last: events.slice(-5).map(({ id, type, sender, relation, redacted, at }) => [id.slice(0, 6), type, sender === user ? 'own' : sender, relation, Boolean(redacted), at, ids.includes(id), messages.find((message) => message.event === id)?.text.slice(-24), { may: may.get(id), blocked: g.owner.everBlocked.has(sender) }]) } })
        const preview = line.preview?.content
        const token = TOKEN.exec(preview?.text ?? preview?.file?.name ?? '')?.[1]
        const lastToken = TOKEN.exec(last.text || last.file || '')?.[1]
        const lastAt = messages.filter((one) => one.event).at(-1)
        // One that disappears can be gone from the list a moment after the chat was read.
        if (token && lastToken && token !== lastToken && lastAt === last && !last.dies && !messages.some((one) => one.state === 'failed' && one.text.includes(`#${token}`))) add('list-behind', 'The list of chats shows an older message than the chat', { ...where, seen: { list: preview.text?.slice(0, 60), chat: last.text.slice(0, 60), tail: messages.slice(-6).map((one) => [TOKEN.exec(one.text || one.file || '')?.[1] ?? one.kind ?? one.text.slice(0, 20), one.state, byId.get(one.event)?.depth, order.get(one.event)]), listed: [...book.events].filter(([, key]) => book.notes.get(key)?.token === token).map(([event]) => [byId.get(event)?.depth, order.get(event), byId.get(event)?.relation]) } })
      }
      if (line?.in_call) add('call-ghost', 'The chat says that a call is going on, but everyone has left', { ...where, seen: { since: line.in_call, members: calls(events), here: await g.page.evaluate((room) => window.ear?.run('calls.members', { room }).catch((error) => error.message), room).catch(() => null) }, whose: gadgets.find((other) => calls(events).some((one) => one.startsWith(`_${other.owner.user}_`)))?.name })
    }
  }

  // ------------------------------------------------------- each message by itself
  globalThis.checking = 'each message by itself'
  for (const one of book.notes.values()) {
    const mine = [...book.events].filter(([, key]) => key === one.key).map(([event]) => event)
    const alive = mine.filter((event) => !one.gone?.has(event))
    const devices = gadgets.filter((g) => shown.get(g).has(one.room))
    const fate = book.fate(one.room, one.at)
    if (mine.length > one.sent + one.unsure) add('sent-twice', `One press on “Send” made ${mine.length} messages`, { room: one.room, device: one.device, seen: { token: one.token, sent: one.sent, unsure: one.unsure, file: one.file } })
    const author = devices.find((g) => g.owner.user === one.user)
    // It waits, or stands there as not sent, on the device where it was written.
    const stuck = devices.filter((g) => g.owner.user === one.user).some((g) => shown.get(g).get(one.room).some((message) => !message.event && `${message.text} ${message.file ?? ''}`.includes(`#${one.token}`)))
    // It went out and was taken back again, as messages are that disappear after a while. Nobody shows which one it was.
    const wentAgain = mine.length < one.sent && (truth.get(one.room) ?? []).some((event) => event.sender === one.user && event.type === 'm.room.encrypted' && event.redacted && event.at >= one.at - 2000 && event.at - one.at < 15_000 && !book.events.has(event.id))
    if (author && !wentAgain && mine.length < one.sent && fate.kind === 'stays' && book.fate(one.room, one.last).kind === 'stays' && !stuck && !one.deleted && !book.early.loose.some(({ room, user, at }) => room === one.room && user === one.user && at >= one.at && at - one.at < 60_000) && one.at > (author.approved ?? 0) && ![one.user, ...(one.by ?? [])].some((user) => wentOut(one.room, user, one.at))) add('lost', 'The app took a message, and it’s nowhere', { room: one.room, device: one.device, seen: { token: one.token, text: one.text.slice(0, 50), sent: one.sent, there: mine.length, at: one.at,
      // What the server got from this person around then, whether anyone shows it, and what the engine said.
      server: (truth.get(one.room) ?? []).filter((event) => event.sender === one.user && Math.abs(event.at - one.at) < 40_000).slice(-12).map(({ id, type, at }) => ({ id, type, after: at - one.at, shown: devices.filter((g) => shown.get(g).get(one.room).some((message) => message.event === id)).map((g) => g.name), says: devices.flatMap((g) => shown.get(g).get(one.room)).find((message) => message.event === id)?.text.slice(-40) })),
      log: author.about?.(one.at),
      // Whether it stands in a text box after all, or the engine has it and the screen doesn't.
      box: await author.look?.().then((now) => [now.room, now.draft?.slice(0, 60)], () => null), draft: (await author.rooms?.().catch(() => null))?.find((room) => room.id === one.room)?.draft ?? null,
      engine: await author.page?.evaluate(([room, token]) => window.ear.run('timeline.open', { room }).then(({ items }) => ({ last: items.slice(-4).map((one) => [one.kind, one.own, one.state, one.content?.text?.slice(0, 30)]), it: items.filter((one) => JSON.stringify(one).includes(token)).length }), (error) => error.message), [one.room, one.token]).catch(() => null) } })
    // Whoever leaves takes along what still waited for a connection.
    // So does a device that was signed out before it had sent the change.
    // And in a chat for two that the other one leaves just then, it's held back.
    const people = new Set((truth.get(one.room) ?? []).filter((event) => event.type === 'm.room.member').map((event) => event.key))
    const wentAway = one.edited && (wentOut(one.room, one.user, one.edited) || (people.size === 2 && [...people].some((user) => wentOut(one.room, user, one.edited)))
      || author?.owner.gadgets.some((g) => g.name === one.changedOn && g.approved > one.edited))
    for (const g of devices) {
      for (const message of shown.get(g).get(one.room)) {
        if (!mine.includes(message.event) || message.quiet) continue
        if (one.gone?.has(message.event) && !shown.get(g).get(one.room).undecided && !left(one.room, g.owner.user, one.deleted?.at)) add('deleted-shows', 'A deleted message can still be read', { room: one.room, device: g.name, seen: { token: one.token, text: message.text.slice(0, 50), event: message.event, at: one.deleted?.at ?? one.at, sent: one.at } })
        // Its time runs from when the server got it, by the clock of the device that shows it.
        const waited = Math.max(0, (truth.get(one.room)?.find((sent) => sent.id === message.event)?.at ?? 0) - one.at)
        if (fate.kind === 'goes' && message.dies && (shown.get(g).get(one.room).readAt ?? book.now()) > fate.by + waited + 90_000) add('expired-shows', 'A message that should have disappeared can still be read', { room: one.room, device: g.name, seen: { token: one.token, event: message.event, shows: message.text.slice(0, 40), late: (shown.get(g).get(one.room).readAt ?? book.now()) - fate.by - waited, at: one.at, there: truth.get(one.room)?.find((sent) => sent.id === message.event)?.at, timers: book.held?.get(one.room) ?? book.timers.get(one.room), here: (await g.page.evaluate((room) => window.ear.run('rooms.info', { room }), one.room).catch(() => null))?.disappearing } })
        const right = one.texts ? [...one.texts, one.text] : [one.text]
        // Whoever wasn't in the chat when it was changed keeps the old words.
        const outside = left(one.room, g.owner.user, one.edited) || (one.edited && wentOut(one.room, g.owner.user, one.edited))
        // Words that a full disk gave back stand in the box, and go out with what is written next.
        const together = (message.text.match(/#[0-9a-z]{6}\b/g) ?? []).length > 1
        // As with a message: written in the last moments of a phone that is gone, and its keys with it.
        const phoneWent = g.approved > one.edited && g.approved - one.edited < 30_000
        const held = [...shown.values()].some((rooms) => (rooms.get(one.room) ?? []).some((other) => other.event === message.event && other.tick === 'Not sent yet'))
        if (!held && !shown.get(g).get(one.room).undecided && !outside && !wentAway && !phoneWent && !together && alive.includes(message.event) && !one.file && one.sent === 1 && !right.some((text) => plain(text) === plain(message.text))) add('text-differs', 'A message doesn’t say what its writer wrote last', { room: one.room, device: g.name, whose: one.changedOn, seen: { shows: message.text.slice(0, 90), wrote: one.text.slice(0, 90), edited: one.edited ?? null, there: await devices.find((g) => g.name === one.changedOn)?.page?.evaluate(([room, token]) => window.ear.run('timeline.open', { room }).then(({ items }) => items.filter((item) => JSON.stringify(item).includes(token)).map((item) => JSON.stringify(item).slice(0, 700)), (error) => error.message), [one.room, one.token]).catch(() => null) ?? null, signedIn: g.signedIn, edits: (truth.get(one.room) ?? []).filter((other) => other.relation === 'm.replace' && Math.abs(other.at - one.edited) < 5000).map((other) => ({ event: other.id, by: other.sender, from: other.content.device_id, mine: g.keyStory?.(other.content.session_id, g.owner.user), saved: inBackup(world, g.owner.user, other.content.session_id) })) } })
      }
      // Nor in a quote.
      if (one.gone?.size && alive.length === 0 && !shown.get(g).get(one.room).undecided) for (const message of shown.get(g).get(one.room)) if (message.quote?.includes(`#${one.token}`) && !left(one.room, g.owner.user, one.deleted?.at)) add('deleted-in-quote', 'A deleted message can still be read in the answer to it', { room: one.room, device: g.name, seen: { token: one.token, quote: message.quote.slice(0, 60), reply: message.event, went: truth.get(one.room)?.filter((event) => event.type === 'm.room.member' && event.key === g.owner.user).map((event) => [event.at, event.content.membership]), deleted: one.deleted } })
    }
  }
  // ------------------------------------------------ the same for everyone
  globalThis.checking = 'the same for everyone'
  for (const room of truth.keys()) {
    const devices = gadgets.filter((g) => shown.get(g).has(room))
    const reactions = new Map()
    // Whoever blocked someone doesn't see that person's reactions either.
    for (const g of devices.filter((one) => !one.owner.everBlocked.size && !shown.get(one).get(room).undecided)) for (const one of shown.get(g).get(room)) if (one.event && !one.quiet && !(truth.get(room).find(({ id }) => id === one.event)?.at < g.approved)) reactions.set(one.event, [...(reactions.get(one.event) ?? []), [g.name, one.reactions.map((key) => key.replace('*', '')).join(' ')]])
    // Whoever was out of the chat for a while after the message never gets what was said then.
    for (const [event, all] of reactions) {
      const at = truth.get(room).find(({ id }) => id === event)?.at ?? 0
      reactions.set(event, all.filter(([name]) => { const user = devices.find((g) => g.name === name).owner.user; return !truth.get(room).some((one) => one.type === 'm.room.member' && one.key === user && one.at > at - 5000 && ['leave', 'ban'].includes(one.content.membership)) }))
    }
    for (const [event, all] of reactions) if (new Set(all.map(([, key]) => key)).size > 1) {
      // Who gave them, as the engine has it. On the screen stands only how many.
      const people = await Promise.all(all.slice(0, 6).map(async ([name]) => [name, await devices.find((g) => g.name === name).page.evaluate(([room, event]) => window.ear.run('timeline.open', { room }).then(({ items }) => items.find((one) => one.event === event)?.reactions ?? null, () => null), [room, event]).catch(() => null)]))
      add('reactions-differ', 'People see different reactions on the same message', { room, device: all[0][0], seen: { event, all, people, server: truth.get(room).filter((one) => one.relation === 'm.annotation' && one.content['m.relates_to'].event_id === event).map((one) => ({ from: byUser.get(one.sender)?.id ?? one.sender, key: one.content['m.relates_to'].key, at: one.at, redacted: one.redacted })) } })
    }
    // A group without a name of its own is called after the others in it, so by everyone in another way.
    const names = new Set()
    if (truth.get(room).some((one) => one.type === 'm.room.name' && one.content.name)) for (const g of devices) { const one = (await g.rooms())?.find((line) => line.id === room); if (one && !one.direct && !one.over) names.add(one.name) }
    if (names.size > 1) add('names-differ', 'The group has different names on different devices', { room, seen: [...names] })
    // Who is in it, who leads it, and how long messages stay there.
    const inIt = new Map()
    for (const event of truth.get(room)) if (event.type === 'm.room.member') inIt.set(event.key, event.content.membership)
    const should = [...inIt].filter(([, way]) => ['join', 'invite'].includes(way)).map(([user]) => user).sort()
    const details = []
    for (const g of devices) {
      // A real phone can't be asked that.
      if (g.kind || inIt.get(g.owner.user) !== 'join') continue
      const info = await g.page.evaluate((room) => window.ear.run('rooms.info', { room }).catch((error) => ({ error: error.code ?? error.message })), room).catch(() => null)
      if (!info?.people) { if (info?.error) add('no-details', 'The details of a chat can’t be opened', { room, device: g.name, seen: info }); continue }
      asked++
      const has = info.people.map((one) => one.user_id).sort()
      if (info.complete !== false && String(has) !== String(should)) add('people-differ', 'The details of a chat name other people than the server', { room, device: g.name, seen: { missing: should.filter((user) => !has.includes(user)), tooMany: has.filter((user) => !should.includes(user)) } })
      if (info.complete !== false) details.push([g.name, String(info.people.filter((one) => one.admin && !one.invited).map((one) => one.user_id).sort()), info.disappearing ?? 0])
    }
    if (new Set(details.map(([, admins]) => admins)).size > 1) add('admins-differ', 'The admins of a group aren’t the same on all devices', { room, device: details[0][0], seen: details.map(([name, admins]) => [name, admins]) })
    if (new Set(details.map(([,, seconds]) => seconds)).size > 1) add('timers-differ', 'How long messages stay isn’t the same on all devices', { room, device: details[0][0], seen: { devices: details.map(([name,, seconds]) => [name, seconds]), server: truth.get(room).filter((one) => one.type === 'io.github.orion2809.disappearing').slice(-3).map((one) => [one.sender, one.content.seconds ?? 0]) } })
  }
  // ------------------------------------------------ the devices of one person
  globalThis.checking = 'the devices of one person'
  for (const one of Object.values(people)) {
    if (one.gadgets.length < 2) continue
    const lists = []
    for (const g of one.gadgets) lists.push([g.name, new Map(((await g.rooms().catch(() => null)) ?? []).map((line) => [line.id, line]))])
    for (const room of new Set(lists.flatMap(([, list]) => [...list.keys()]))) {
      const where = lists.filter(([, list]) => list.has(room)).map(([name]) => name)
      // A group that somebody is out of stays readable where it was, and a device that came later never gets it.
      if (where.length < lists.length && lists.every(([, list]) => list.get(room)?.over ?? true)) continue
      if (where.length < lists.length) { add('chat-not-everywhere', 'A chat is in the list of only some of a person’s devices', { room, device: where[0], seen: { in: where, notIn: lists.filter(([, list]) => !list.has(room)).map(([name]) => name), line: lists.find(([, list]) => list.has(room))[1].get(room) } }); continue }
      for (const what of ['invited', 'pinned', 'muted', 'archived', 'marked_unread', 'unread']) {
        const all = lists.map(([name, list]) => [name, list.get(room)[what] || false])
        if (new Set(all.map(([, value]) => value)).size > 1) add('own-devices-differ', `One person’s devices disagree: ${what}`, { room, device: all[0][0], seen: Object.fromEntries(all) })
      }
    }
  }
  for (const g of gadgets) {
    const now = await g.look()
    // Something in the engine broke off in the middle. The app goes on without that part, and nobody is told.
    const broke = (g.panics?.() ?? []).filter((line) => !(g.broke ??= new Set()).has(line))
    for (const line of broke) { g.broke.add(line); add('engine-panic', `Something in the engine broke off: ${line.replace(/.*panicked at /, '').slice(0, 160)}`, { device: g.name, seen: { line } }) }
    if (now.spinners.length) add('spinner', `Something goes on spinning: ${now.spinners[0]}`, { device: g.name, seen: now.spinners })
    for (const one of g.problems.splice(0)) {
      // Tracks that couldn't be published again are published by the app itself a moment later (call.ts, lost).
      // The last one: on a new way to the media server its first offer can still speak of someone who has left.
      if (/missing key at index|Tried to add a track for a participant, that's not present|InvalidKey: Decryption failed|ERR_CONNECTION|ERR_EMPTY|ERR_NETWORK|leave request while trying to|development bridge|WebSocket connection to|the engine went away|licences\.txt|websocket error during connection establishment|encryption status, participant not found|no message received as first message|missing track resolver|trying to re-publish tracks after reconnection|NegotiationError|cannot send signal request before connected|ebsocket closed before/.test(one.text)) continue
      add(one.kind === 'crash' ? 'window-crashed' : 'error-in-page', `Error in the app’s page: ${one.text.split('\n')[0].slice(0, 160)}`, { device: g.name, seen: one })
    }
  }
  }
  note?.({ checked: found.length, rooms, details: asked, notes: book.notes.size })
  // A picture of the first of each kind.
  const kinds = new Set()
  for (const one of found) {
    if (kinds.has(one.check) || !one.device || one.private) continue
    kinds.add(one.check)
    const g = gadgets.find((other) => other.name === one.device)
    if (!g) continue
    if (one.room) await g.enter(one.room).catch(() => {})
    // A real phone can't be asked to scroll there.
    if (one.seen?.event && !g.kind) await g.bubble(one.seen.event).scrollIntoViewIfNeeded({ timeout: 1500 }).catch(() => {})
    one.picture = `${one.check}-${g.name}.png`
    await g.shot(`${shots}/${one.picture}`)
    await g.home().catch(() => {})
  }
  // What the server told this device about the deletion, and about the message before.
  for (const one of found.filter(({ check }) => check === 'deleted-shows').slice(0, 3)) {
    const g = gadgets.find((other) => other.name === one.device)
    const about = (truth.get(one.room) ?? []).filter((event) => event.id === one.seen.event || (event.content.redacts ?? event.redacts) === one.seen.event)
    one.seen.server = about.map(({ id, type, at, depth, redacted }) => ({ id: id.slice(0, 7), type, after: at - one.seen.at, depth, redacted }))
    one.seen.news = g.news?.(one.room, one.seen.at)
    one.seen.told = await g.diagnose?.(one.room, one.seen.event).catch(() => null)
  }
  // Whether it's in what the device has stored, or only on its screen.
  for (const one of found.filter(({ check }) => ['missing', 'missing-new-member', 'order'].includes(check)).slice(0, 3)) {
    const g = gadgets.find((other) => other.name === one.device)
    // A real phone can't be asked that.
    if (g.kind) continue
    const events = await g.stored(one.room)
    const depths = new Map((truth.get(one.room) ?? []).map(({ id, depth }) => [id, depth]))
    const known = events?.map((id) => depths.get(id)).filter((depth) => depth !== undefined)
    const at = one.check !== 'order' ? one.seen.at : one.seen.near.reduce((late, { at }) => Math.max(late, at ?? 0), 0)
    one.seen.news = g.news(one.room, at)
    // And what the server had told this device of by then, before the app saw any of it.
    const told = g.engine?.line?.told ?? [], short = ({ at, pos, next, limited, initial, arrived, events }) => `${new Date(at).toISOString().slice(11, 23)} ${pos?.slice(0, 40) ?? 'none'} > ${next?.slice(0, 40)}${limited ? ' limited' : ''}${initial ? ' initial' : ''}${arrived ? '' : ' LOST'} ${events.slice(-12).map((id) => id.slice(0, 7)).join(' ')}`
    if (one.seen.event) one.seen.told = told.filter((those) => those.events.includes(one.seen.event)).slice(0, 4).map(short)
    one.seen.line = told.filter((those) => those.room === one.room && Math.abs(those.at - at) < 90_000).slice(0, 24).map(short)
    // And every answer around that time, also those that said nothing of this chat.
    if (one.check === 'missing') one.seen.syncs = (g.engine?.line?.syncs ?? []).filter((those) => those.conn !== 'encryption' && those.at > at - 12_000 && those.at < at + 45_000).slice(0, 60).map((those) => `${new Date(those.at).toISOString().slice(14, 23)} ${those.pos?.slice(0, 26) ?? 'none'} > ${those.next?.slice(0, 26) ?? those.code ?? those.status} [${those.asked}] ${those.rooms}${those.empty ? ` EMPTY ${those.empty}` : ''}${those.arrived ? '' : ' LOST'}`)
    one.seen.stored = !events ? null : one.check !== 'order' ? events.includes(one.seen.event) : known.every((depth, index) => !index || depth >= known[index - 1])
  }
  return found
}
