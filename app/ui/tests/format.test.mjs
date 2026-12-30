import assert from 'node:assert/strict'
import { test } from 'node:test'
import { changed } from '../src/changes.ts'
import * as format from '../src/format.ts'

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
  assert.equal(format.profileChange({ kind: 'profile', person: '@bob:x', old_name: 'Bob', person_name: 'Ann' }), 'Bob is now called Ann (@bob:x)')
  assert.equal(format.profileChange({ kind: 'profile', person: '@bob:x', old_name: null, person_name: 'Ann' }), 'bob is now called Ann (@bob:x)')
  assert.equal(format.profileChange({ kind: 'profile', person: '@bob:x', old_name: 'Bob', person_name: null }), 'Bob has no name any more (@bob:x)')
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
  assert.deepEqual(chat('older'), { nobody: false, lines: ['M uses an older version. It’s encrypted, but M should update soon.'] })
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
