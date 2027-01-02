import assert from 'node:assert/strict'
import { test } from 'node:test'
import { waveOf } from '../src/wave.ts'

test('a part in which the window was hidden is as long in the picture as it was', () => {
  // Three seconds of silence, heard once a second, and three seconds of sound, heard every 80 milliseconds.
  const hidden = [1000, 2000, 3000].map((at) => ({ at, level: 0 }))
  const seen = Array.from({ length: 37 }, (_, index) => ({ at: 3080 + index * 80, level: 0.5 }))
  const bars = waveOf([...hidden, ...seen], 6000)
  assert.equal(bars.length, 40)
  const first = bars.findIndex((level) => level > 0)
  assert.ok(first >= 19 && first <= 21, `it begins at bar ${first}`)
})

test('without a pause each bar has the loudest of its part', () => {
  const levels = Array.from({ length: 120 }, (_, index) => ({ at: (index + 1) * 80, level: index % 2 }))
  assert.deepEqual(waveOf(levels, 9600), Array(60).fill(1))
  assert.deepEqual(waveOf([], 0), [])
  assert.deepEqual(waveOf([{ at: 80, level: 0.3 }], 90), [0.3])
})
