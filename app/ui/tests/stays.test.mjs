import assert from 'node:assert/strict'
import { test } from 'node:test'
import { whoStays } from '../src/stays.ts'

test('Strangers in a call use up no warning about somebody who can hear it', () => {
  const look = whoStays(30)
  const members = new Set(['@mira:x', '@jon:x'])
  const during = (user, times) => Array.from({ length: times }, () => look(new Set([user]), members, 10)).filter(Boolean)
  for (const user of ['@a:x', '@b:x', '@c:x']) assert.deepEqual(during(user, 5), [{ user, isIn: false }])
  assert.deepEqual(during('@d:x', 5), [])
  assert.deepEqual(during('@mira:x', 3), [])
  assert.deepEqual(during('@mira:x', 9), [{ user: '@mira:x', isIn: true }])
  assert.deepEqual(during('@jon:x', 9), [{ user: '@jon:x', isIn: true }])
  // Whoever goes and comes back isn't told about once more.
  during('@nobody:x', 30)
  assert.deepEqual(during('@a:x', 9), [])
})
