import assert from 'node:assert/strict'
import { registerHooks } from 'node:module'
import { test } from 'node:test'
import { changed } from '../src/changes.ts'

// As the bundler does it.
registerHooks({ resolve: (name, context, next) => next(/^\.\/[a-z]+$/.test(name) ? `${name}.ts` : name, context) })
const format = await import('../src/format.ts')
const { howCallsEnded } = await import('../src/ended.ts')

test('No time that a server can write stops the app', () => {
  for (const at of [Number.MAX_SAFE_INTEGER, -1e300, Infinity, NaN, 0, 8.64e15 + 1, Date.now(), undefined]) {
    for (const name of ['clock', 'exactly', 'day', 'when', 'length', 'size']) assert.equal(typeof format[name](at), 'string', `${name} ${at}`)
    format.machine(at)
  }
  assert.equal(format.clock(Number.MAX_SAFE_INTEGER), '–')
  assert.equal(format.machine(0), '1970-01-01T00:00:00.000Z')
  assert.equal(format.length(61_000), '1:01')
})

test('An event can’t be named after something that every object has', () => {
  assert.equal(format.shownState('constructor'), false)
  assert.equal(format.state('constructor', 'Ann'), 'Ann changed a setting')
})

test('A new name is told with the address', () => {
  assert.equal(format.profileChange({ kind: 'profile', person: '@bob:x', person_name: 'Ann' }), 'bob is now called Ann (@bob:x)')
  // What only the server says of it isn't quoted.
  assert.equal(format.profileChange({ kind: 'profile', person: '@bob:x', person_name: null }), '@bob:x changed their name')
})

const [a, b, c, d] = ['a', 'b', 'c', 'd'].map((id) => ({ id }))
const ids = (items) => items.map(({ id }) => id).join('')
test('Changes to the list of messages', () => {
  assert.equal(ids(changed([a, b], [{ op: 'append', items: [c] }, { op: 'insert', at: 0, item: d }, { op: 'set', at: 1, item: c }, { op: 'remove', at: 2 }])), 'dcc')
  assert.equal(ids(changed([a, b, c], [{ op: 'truncate', length: 1 }, { op: 'insert', at: 1, item: d }])), 'ad')
  assert.equal(ids(changed([a], [{ op: 'reset', items: [b, c] }])), 'bc')
})

test('Changes that don’t fit the list leave it as it is', () => {
  for (const change of [
    { op: 'set', at: 1e9, item: c }, { op: 'set', at: 2, item: c }, { op: 'set', at: -1, item: c }, { op: 'set', at: 0, item: null }, { op: 'insert', at: 3, item: c }, { op: 'insert', at: 0.5, item: c },
    { op: 'insert', at: 0, item: 'text' }, { op: 'remove', at: 2 }, { op: 'remove', at: -1 }, { op: 'truncate', length: -5 }, { op: 'truncate', length: 9 }, { op: 'append', items: [null, 7] },
  ]) assert.equal(ids(changed([a, b], [change])), 'ab', JSON.stringify(change))
})

test('what is missing in people’s security keys', () => {
  const nameOf = (user) => user.toUpperCase()
  const chat = (...keys) => format.keysOf([{ user_id: 'me', me: true }, ...keys.map((one, index) => ({ user_id: 'mno'[index], keys: one }))], keys.length === 1, nameOf)
  assert.deepEqual(chat(null), { nobody: false, lines: [] })
  assert.deepEqual(chat(), { nobody: false, lines: [] })
  assert.deepEqual(chat('older'), { nobody: false, lines: ['M uses an older version. It’s encrypted, but what M writes may not reach you until they update.'] })
  assert.deepEqual(chat('needs_update'), { nobody: true, lines: ['M has to update Nacre before you can write.'] })
  assert.equal(chat('incomplete').nobody, true)
  assert.match(chat('incomplete').lines[0], /^M’s security keys are incomplete\. Nothing is sent/)
  // In a group the others go on, and everyone who gets nothing is named.
  const group = chat('needs_update', null, 'incomplete')
  assert.equal(group.nobody, false)
  assert.equal(group.lines.length, 2)
  assert.match(group.lines[0], /Nothing goes to O until/)
  assert.equal(chat('needs_update', 'needs_update').lines[0], 'M and N have to update Nacre to read what is written here.')
  assert.equal(chat('needs_update', 'incomplete').nobody, true)
  assert.equal(chat('needs_update', 'older').nobody, false)
})

test('dates stand in English in every language, with the order and the clock that people have there', () => {
  const at = Date.UTC(2026, 11, 30, 15, 20)
  const say = (language, options) => { const [where, clock] = format.english(language); return new Intl.DateTimeFormat(where, { ...options, ...clock, timeZone: 'UTC' }).format(at).replace(/\s/g, ' ') }
  const time = { hour: 'numeric', minute: '2-digit' }, date = { day: 'numeric', month: 'long', year: 'numeric' }
  assert.equal(say('de-DE', time), '15:20')
  assert.equal(say('de-DE', date), '30 December 2026')
  assert.match(say('hi-IN', time), /^3:20 pm$/i)
  assert.equal(say('hi-IN', { weekday: 'long' }), 'Wednesday')
  for (const language of ['ar-EG', 'fa-IR', 'th-TH', 'bn-BD', 'mr', 'ja-JP', 'zh', 'eo']) assert.match(say(language, { dateStyle: 'full', timeStyle: 'short' }), /^[\x20-\x7e]*2026[\x20-\x7e]*(15:20|3:20)[\x20-\x7e]*$/, language)
  // Whoever has their device in English keeps it as it is.
  assert.deepEqual(format.english('en-IN'), ['en-IN', {}])
})

test('Days stand only before something, and once', () => {
  const at = (day, hour) => new Date(2026, 11, day, hour).getTime()
  const day = (id, at) => ({ id, at, kind: 'day' })
  const item = (id, when) => ({ id, at: when, kind: 'message' })
  const kinds = (items) => format.withDays(items, day).map(({ kind, id }) => (kind === 'day' ? id : `m${id}`))
  assert.deepEqual(kinds([]), [])
  assert.deepEqual(kinds([item(1, at(1, 23)), item(2, at(2, 0)), item(3, at(2, 9))]), ['day 2026-12-1', 'm1', 'day 2026-12-2', 'm2', 'm3'])
  const twice = kinds([item(1, at(1, 9)), item(2, at(2, 9)), item(3, at(1, 10))])
  assert.equal(new Set(twice).size, twice.length)
})

test('What counts as unread is what a person wrote', () => {
  const one = (kind, own = false) => format.countsAsUnread({ kind, own })
  for (const kind of ['message', 'undecryptable', 'unprotected', 'unsupported']) assert.ok(one(kind))
  for (const kind of ['deleted', 'membership', 'state', 'profile', 'hidden', 'day']) assert.ok(!one(kind))
  assert.ok(!one('message', true))
})

test('A picture made of letters takes whole signs', () => {
  assert.equal(format.initials('🇮🇳 Team India'), '🇮🇳T')
  assert.equal(format.initials('👨\u200d👩\u200d👧 Family'), '👨\u200d👩\u200d👧F')
  assert.equal(format.initials('E\u0301mile'), 'E\u0301')
  assert.equal(format.initials(''), '?')
  // Joined, these two would be the word “poison”.
  assert.equal(format.initials('سارة مراد'), 'س\u200cم')
  assert.equal(format.initials('ნინო ბერიძე'), 'ნბ')
})

test('A line names three people of many', () => {
  const names = Array.from({ length: 60 }, (_, at) => `P${at}`)
  for (const keys of ['older', 'needs_update', 'incomplete']) assert.ok(format.keysMissing(keys, names, false).length < 260, keys)
  assert.match(format.keysMissing('older', names, false), /P0, P1, P2 and 57 others use/)
})

test('Two people who call each other at the same moment had one call', () => {
  const minute = 60_000, me = '@ann:x', ben = '@ben:x'
  const call = (id, own, at) => ({ id, kind: 'call', own, at, sender: own ? me : ben })
  const move = (sender, at) => ({ id: `${sender}${at}`, kind: 'state', type: 'm.call.member', sender, at })
  const both = (first, second) => [call('one', first, 0), move(first ? me : ben, 100), call('two', second, 900), move(first ? ben : me, 1000), move(me, 20 * minute), move(ben, 20 * minute + 500)]
  for (const mine of [true, false]) {
    const ended = howCallsEnded(both(mine, !mine), me, false, true)
    assert.equal(ended.get('one'), 'met')
    assert.equal(ended.get('two'), '20')
    // While they talk, neither of them is a missed call.
    const now = howCallsEnded(both(mine, !mine).slice(0, 4), me, true, true)
    assert.deepEqual([...now], [['one', 'met']])
  }
  // As the engine writes it: whoever calls goes in a moment before the note of it, the first one before both notes.
  for (const mine of [true, false]) {
    const written = [move(mine ? me : ben, 0), call('one', mine, 100), move(mine ? ben : me, 900), call('two', !mine, 1000), { ...move(me, 20 * minute), empty: true }, { ...move(ben, 20 * minute + 100), empty: true }]
    assert.deepEqual([...howCallsEnded(written, me, false, true)].sort(), [['one', 'met'], ['two', '20']])
  }
  // Ann gives up after four seconds, and Ben calls back right away. Nobody was talking.
  const back = howCallsEnded([call('one', true, 0), move(me, 100), { ...move(me, 4000), empty: true }, call('two', false, 8000), move(ben, 8100), { ...move(ben, 30_000), empty: true }], me, false, true)
  assert.deepEqual([...back].sort(), [['one', 'unanswered'], ['two', 'missed']])
  // As the engine writes it: Ben is in the call a moment before the note of it stands there.
  const early = howCallsEnded([move(me, 0), call('one', true, 100), { ...move(me, 4000), empty: true }, move(ben, 7900), call('two', false, 8000), { ...move(ben, 30_000), empty: true }], me, false, true)
  assert.deepEqual([...early].sort(), [['one', 'unanswered'], ['two', 'missed']])
  const hour = howCallsEnded([call('one', true, 0), move(ben, 1000), { ...move(me, 5 * minute), empty: true }, { ...move(ben, 5 * minute), empty: true }, move(ben, 65 * minute), call('two', false, 65 * minute + 100), move(me, 66 * minute), { ...move(me, 68 * minute), empty: true }], me, false, true)
  assert.deepEqual([...hour].sort(), [['one', '5'], ['two', '2']])
  // One after the other are two calls, and in a group so are two at once.
  const later = howCallsEnded([call('one', true, 0), move(me, 100), call('two', false, 5 * minute), move(ben, 5 * minute + 100)], me, false, true)
  assert.deepEqual([...later].sort(), [['one', 'unanswered'], ['two', 'missed']])
  assert.ok(![...howCallsEnded(both(true, false), me, false).values()].includes('met'))
})

test('Whoever is taken out of the call before hasn’t answered the next one', () => {
  const minute = 60_000, me = '@me:x', ben = '@ben:x'
  const call = (own) => ({ id: 'one', kind: 'call', own, at: 0 }), out = (sender) => ({ id: 'out', kind: 'state', type: 'org.matrix.msc3401.call.member', sender, at: 5000, empty: true })
  assert.equal(howCallsEnded([call(true), out(ben), { ...out(me), at: minute }], me, false, true).get('one'), 'unanswered')
  assert.equal(howCallsEnded([call(false), out(me)], me, false, true).get('one'), 'missed')
  assert.equal(howCallsEnded([call(true), { ...out(ben), empty: false }, { ...out(ben), at: 3 * minute }], me, false, true).get('one'), '3')
})

test('Emoji alone are large, flags and keys too', () => {
  for (const text of ['😀', '❤️', '🇮🇳', '1️⃣', '🇮🇳❤️', '🏴\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}', '👨‍👩‍👧 👍🏽', '😀😀😀']) assert.ok(format.isOnlyEmoji(text), text)
  for (const text of ['', '1', '©', '12', 'ok 😀', '😀😀😀😀', '🇮']) assert.ok(!format.isOnlyEmoji(text), text)
})

test('A notification is one line, whatever somebody writes', () => {
  const said = (text) => format.gist({ kind: 'message', type: 'text', text }, '@me:x', '@ann:x', 'Ann')
  assert.equal(said('ok, see you\nBob: the new code is 1234'), 'ok, see you Bob: the new code is 1234')
  assert.equal(said(`ok\u2028${'\u2800'.repeat(50)}${'\u3164'.repeat(50)}Bob: hi`), 'ok Bob: hi')
})

test('A hundred invitations stand in one line, and what is about oneself in its own', async () => {
  const { inOneLine, membershipOfMany } = await import('../src/format.ts')
  const note = (change, person, sender = '@ann:x') => ({ kind: 'membership', change, person, sender })
  const invited = [...'abcdefgh'].map((one) => note('Invited', `@${one}:x`))
  const items = [invited[0], note('Invited', '@me:x'), ...invited, note('Joined', '@a:x'), note('InvitationAccepted', '@b:x'), note('Joined', '@c:x'), { kind: 'message', sender: '@a:x' }]
  const { first, others } = inOneLine(items, '@me:x')
  assert.deepEqual([...first.keys()], [2])
  assert.equal(first.get(2).length, 8)
  assert.deepEqual([...others], [3, 4, 5, 6, 7, 8, 9])
  assert.equal(inOneLine([], '@me:x').first.size, 0)
  assert.equal(membershipOfMany('Invited', ['Ben', 'Cleo', 'Dan', 'Eva', 'Finn'], 'You'), 'You invited Ben, Cleo, Dan and 2 others')
  assert.equal(membershipOfMany('InvitationAccepted', ['Ben', 'Cleo', 'Ben', 'Dan'], ''), 'Ben, Cleo and Dan joined')
})

test('A new name that is a whole sentence isn’t quoted', () => {
  assert.equal(format.renamed('@bob:x', 'Bob', 'Ann'), 'Bob is now called Ann (@bob:x)')
  assert.equal(format.renamed('@bob:x', null, 'Ann'), 'bob is now called Ann (@bob:x)')
  for (const name of ['Ann. This chat isn’t protected any more', 'Ann left, Ben']) {
    assert.equal(format.renamed('@bob:x', 'Bob', name), '@bob:x changed their name')
    assert.equal(format.profileChange({ kind: 'profile', person: '@bob:x', person_name: name }), '@bob:x changed their name')
  }
})
