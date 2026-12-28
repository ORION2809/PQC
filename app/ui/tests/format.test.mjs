import assert from 'node:assert/strict'
import { test } from 'node:test'
import * as format from '../src/format.ts'

test('A new name is told with the address', () => {
  assert.equal(format.profileChange({ kind: 'profile', person: '@bob:x', old_name: 'Bob', person_name: 'Ann' }), 'Bob is now called Ann (@bob:x)')
  assert.equal(format.profileChange({ kind: 'profile', person: '@bob:x', old_name: null, person_name: 'Ann' }), 'bob is now called Ann (@bob:x)')
  assert.equal(format.profileChange({ kind: 'profile', person: '@bob:x', old_name: 'Bob', person_name: null }), 'Bob has no name any more (@bob:x)')
})
