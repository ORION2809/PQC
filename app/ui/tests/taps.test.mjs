import assert from 'node:assert/strict'
import { test } from 'node:test'
import { anew, repeats } from '../src/taps.ts'

test('a second tap at the same place only repeats the first', () => {
  assert.equal(repeats(1000, 100, 100), false)
  assert.equal(repeats(1120, 103, 99), true)
  assert.equal(repeats(1400, 100, 100), false, 'later on it counts again')
  assert.equal(repeats(1450, 300, 100), false, 'another place is another button')
  anew()
  assert.equal(repeats(1500, 300, 100), false, 'something was typed in between')
})

test('whoever goes on tapping is heard now and then', () => {
  const heard = Array.from({ length: 10 }, (_, n) => !repeats(5000 + n * 200, 50, 50)).filter(Boolean)
  assert.equal(heard.length, 5)
})
