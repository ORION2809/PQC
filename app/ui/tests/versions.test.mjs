import assert from 'node:assert/strict'
import { test } from 'node:test'
import { isNewer } from '../src/versions.ts'

test('Only a higher version is newer, and nonsense never is', () => {
  for (const [one, than] of [['0.2.10', '0.2.9'], ['0.3.0', '0.2.99'], ['1.0.0', '0.99.99']]) {
    assert.equal(isNewer(one, than), true)
    assert.equal(isNewer(than, one), false)
  }
  for (const wrong of ['0.2.9', '', '9', '9.9', 'v9.9.9', '9.9.9-evil', '9.9.9\n<b>']) assert.equal(isNewer(wrong, '0.2.9'), false)
})
