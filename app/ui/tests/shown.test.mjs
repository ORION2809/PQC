import assert from 'node:assert/strict'
import { test } from 'node:test'
import { hasPassed } from '../src/shown.ts'

test('A notification goes with the message that it shows', () => {
  const room = (at, kind, unread = 1) => ({ invited: false, unread, at, preview: { own: false, content: { kind } } })
  assert.equal(hasPassed(5, room(5, 'message')), false)
  assert.equal(hasPassed(5, room(6, 'profile')), false)
  assert.equal(hasPassed(5, { ...room(5, 'message'), preview: null }), false)
  assert.equal(hasPassed(5, room(5, 'message', 0)), true, 'read on another device')
  assert.equal(hasPassed(5, room(5, 'deleted')), true)
  assert.equal(hasPassed(5, room(4, 'message')), true, 'deleted, and the one before is the last now')
  assert.equal(hasPassed(5, room(5, 'disappeared')), true)
  assert.equal(hasPassed(5, undefined), true, 'the chat is gone')
  assert.equal(hasPassed(5, { ...room(null, 'message', 0), invited: true, preview: null }), false)
})
