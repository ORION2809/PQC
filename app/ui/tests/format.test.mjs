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
