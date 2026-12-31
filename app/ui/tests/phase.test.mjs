import assert from 'node:assert/strict'
import { test } from 'node:test'
import { canLock } from '../src/phase.ts'

test('The app also locks while an account waits for its password', () => {
  assert.ok(canLock({ phase: 'ready', has_passcode: true, user_id: '@mira:example.org' }))
  assert.ok(canLock({ phase: 'needs_password', has_passcode: true, account: '@mira:example.org' }))
  assert.ok(!canLock({ phase: 'needs_password', has_passcode: false, account: '@mira:example.org' }))
  assert.ok(!canLock({ phase: 'locked', has_passcode: true }))
  assert.ok(!canLock({ phase: 'signed_out', has_passcode: true }))
})
