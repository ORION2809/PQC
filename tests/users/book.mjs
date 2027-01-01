// What should be true, written down from what the engine said yes to. The checks compare it with
// what every device shows, and with what the server holds.

export const TOKEN = /#([a-z0-9]{6})/
/** How long after a change of who is in a chat a message may still be on its way to someone. */

export class Book {
  constructor(world) {
    this.world = world
    /** `room token` to what was sent. */
    this.notes = new Map()
    /** Event to the note it belongs to, learned from the screens. */
    this.events = new Map()
    /** The same, also before the answer to the sending is here. On a slow device that can come after the message was deleted. */
    this.early = { keys: new Map(), deleted: new Map(), loose: [] }
    this.timers = new Map()
    this.next = 0
    /** How far a day that passed for everyone has moved the clocks, the server's too. */
    this.ahead = 0
  }
  now() { return Date.now() + this.ahead }
  token(dice) { return `${(this.next++).toString(36).padStart(3, '0')}${Math.floor(dice.next() * 46656).toString(36).padStart(3, '0')}` }
  key = (room, token) => `${room} ${token}`

  /** What an answer is about. On a slow phone a message can be changed before anyone has seen which event it is. */
  of({ room, event, text = '' }) { return this.notes.get(this.events.get(event) ?? this.key(room, TOKEN.exec(text)?.[1])) }

  /** A device's engine answered. */
  heard(gadget, { command, args, error, asks }) {
    const at = this.now()
    if (command === 'timeline.send' || command === 'timeline.send_file') {
      const token = TOKEN.exec(args.text ?? `${args.caption ?? ''} ${args.name ?? ''}`)?.[1]
      if (!token) return
      const key = this.key(args.room, token)
      const note = this.notes.get(key) ?? { key, token, room: args.room, user: gadget.owner.user, device: gadget.name, at, text: command === 'timeline.send' ? args.text.trim() : (args.caption ?? '').trim(), file: command === 'timeline.send_file' ? args.name : null, sent: 0, unsure: 0, refused: 0, texts: null, deleted: null }
      note.last = at
      // Whoever passes it on into the same chat.
      ;(note.by ??= new Set()).add(gadget.owner.user)
      if (!error) note.sent++
      else if (error.code === 'gone' || error.code === 'bridge') note.unsure++
      else note.refused++
      this.notes.set(key, note)
      const deleted = this.early.deleted.get(key)
      if (deleted) { note.deleted = deleted; (note.gone ??= new Set()).add(deleted.event); this.early.deleted.delete(key) }
    }
    // It hasn't gone out yet when the app first asks whether somebody who came later may read it.
    if (command === 'timeline.edit' && !asks) {
      const note = this.of(args)
      if (!note) return
      // While it isn't clear whether the change went out, both are fine.
      if (error) note.texts = [...(note.texts ?? [note.text]), args.text]
      // Changed on two devices at nearly the same moment: the server's order decides, whichever that is.
      else { note.was = [...(note.was ?? []), note.text]; note.texts = note.edited && at - note.edited < 60_000 ? [...(note.texts ?? []), note.text] : null; note.text = args.text; note.edited = at; note.changedOn = gadget.name }
    }
    // Somebody came before the change went out, so it doesn't, and the app says so. It names only the chat.
    if (command === 'timeline.not_changed') {
      const all = [...this.notes.values()].filter((note) => note.room === args.room && note.changedOn === gadget.name)
      const note = all.sort((one, other) => other.edited - one.edited)[0]
      if (note) note.texts = [...(note.texts ?? []), ...note.was]
    }
    if (command === 'timeline.delete') {
      const note = this.of(args) ?? this.notes.get(this.early.keys.get(args.event))
      if (!note && !error && this.early.keys.has(args.event)) this.early.deleted.set(this.early.keys.get(args.event), { at, event: args.event })
      // Deleted before anything said which message that is.
      if (!note && !error && !this.early.keys.has(args.event)) this.early.loose.push({ room: args.room, user: gadget.owner.user, at })
      if (note) note.deleted = error ? (note.deleted ?? 'unsure') : { at, event: args.event }
      if (note && !error) (note.gone ??= new Set()).add(args.event)
    }
    if (command === 'rooms.change' && args.disappearing !== undefined) this.timers.set(args.room, [...(this.timers.get(args.room) ?? []), { at, seconds: args.disappearing, unsure: Boolean(error) }])
  }
  /** Someone presses “Save”. When the app is closed at that moment, nobody hears whether the change went out. */
  mayChange(room, event, text) {
    const note = this.of({ room, event, text })
    if (note) note.texts = [...(note.texts ?? [note.text]), text]
  }
  /** Connects events with notes. */
  seen(room, list) {
    for (const one of list) {
      if (!one.event) continue
      const token = TOKEN.exec(`${one.text} ${one.file ?? ''}`)?.[1]
      if (token) this.early.keys.set(one.event, this.key(room, token))
      if (token && this.notes.has(this.key(room, token))) this.events.set(one.event, this.key(room, token))
    }
  }
  /** 'stays', 'goes' at a time, or 'unsure', for a message sent at a moment. */
  fate(room, at) {
    // What was asked for may never have got there, so the server's own list counts when there is one.
    const all = [{ at: 0, seconds: 0 }, ...(this.held?.get(room) ?? this.timers.get(room) ?? [])]
    const now = all.filter((one, index) => one.at <= at + 4000 && (all[index + 1]?.at ?? Infinity) > at - 20_000).map((one) => one.seconds)
    if (now.every((one) => one === 0)) return { kind: 'stays' }
    if (now.every((one) => one > 0)) return { kind: 'goes', by: at + Math.max(...now) * 1000 }
    return { kind: 'unsure' }
  }

  /** What the server holds, in its order. */
  server() {
    const rooms = new Map()
    const redacted = new Set(this.world.ask('select redacts from redactions').map((one) => one.redacts))
    for (const row of this.world.ask('select e.event_id id, e.room_id room, e.type type, e.sender sender, e.state_key key, e.stream_ordering stream, e.topological_ordering depth, e.origin_server_ts at, j.json json from events e join event_json j using (event_id) where not e.outlier and e.rejection_reason is null order by e.stream_ordering')) {
      const { content } = JSON.parse(row.json)
      const one = { ...row, json: undefined, content, redacted: redacted.has(row.id), relation: content['m.relates_to']?.rel_type }
      if (rooms.has(row.room)) rooms.get(row.room).push(one)
      else rooms.set(row.room, [one])
    }
    this.held = new Map([...rooms].map(([room, all]) => [room, all.filter((one) => one.type === 'io.github.orion2809.disappearing').map((one) => ({ at: one.at, seconds: one.content.seconds ?? 0 }))]))
    return rooms
  }
}

/** For one person: which of a chat's events they may read, and how close to coming or going. */
export function rights(events, user) {
  let state = 'leave'
  let since = 0
  let depth = 0
  const result = new Map()
  for (const one of events) {
    if (one.type === 'm.room.member' && one.key === user) { state = one.content.membership; since = one.at; depth = one.depth }
    // Written at the same moment as the change of who is in the chat: the server may see it either way.
    result.set(one.id, { may: ['join', 'invite'].includes(state), sameTime: one.depth <= depth, invited: state === 'invite', since: one.at - since })
  }
  return { map: result, now: state, since }
}
