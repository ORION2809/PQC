import assert from 'node:assert/strict'
import { test } from 'node:test'
import { canLock, locksAfter } from '../src/phase.ts'

test('The app also locks while an account waits for its password', () => {
  assert.ok(canLock({ phase: 'ready', has_passcode: true, user_id: '@mira:example.org' }))
  assert.ok(canLock({ phase: 'needs_password', has_passcode: true, account: '@mira:example.org' }))
  assert.ok(!canLock({ phase: 'needs_password', has_passcode: false, account: '@mira:example.org' }))
  assert.ok(!canLock({ phase: 'locked', has_passcode: true }))
  assert.ok(!canLock({ phase: 'signed_out', has_passcode: true }))
})

test('a time that nobody can choose doesn’t keep the app open', () => {
  for (const minutes of [1, 5, 15, 60]) assert.equal(locksAfter(minutes), minutes)
  for (const minutes of [0, 2, 61, 1e6, Infinity, NaN, -1, '60', null, undefined, {}]) assert.equal(locksAfter(minutes), 5)
})
