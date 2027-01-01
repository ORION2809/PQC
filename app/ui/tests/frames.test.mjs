import assert from 'node:assert/strict'
import { test } from 'node:test'
import { Once, stampOf } from '../src/frames.ts'

const frame = (stream, time, count, key = 0, body = 20) => {
  const data = new ArrayBuffer(body + 14)
  const end = new DataView(data, body)
  end.setUint32(0, stream)
  end.setUint32(4, time)
  end.setUint32(8, time - count)
  end.setUint8(12, 12)
  end.setUint8(13, key)
  return stampOf(data)
}

test('A frame counts once', () => {
  const once = new Once()
  assert.equal(once.first(frame(7, 1000, 5)), true)
  assert.equal(once.first(frame(7, 1000, 5)), false)
  assert.equal(once.first(frame(7, 1960, 6)), true)
  assert.equal(once.first(frame(7, 1000, 5)), false)
})

test('Frames may arrive in another order, and two can share a time', () => {
  const once = new Once()
  for (const [time, count] of [[960, 1], [2880, 3], [1920, 2], [2880, 4]]) assert.equal(once.first(frame(7, time, count)), true)
})

test('A frame from long ago doesn’t count, also when it was never seen', () => {
  const once = new Once()
  for (let n = 1; n < 3000; n++) assert.equal(once.first(frame(7, n * 960, n)), true)
  assert.equal(once.first(frame(7, 960, 1)), false)
  assert.equal(once.first(frame(7, 961, 1)), false)
})

test('A number that comes round again hours later starts anew', () => {
  const once = new Once(), hours = 8 * 3600 * 90_000
  for (let n = 0; n < 2000; n++) assert.equal(once.first(frame(7, n * 3000, n, 3)), true)
  assert.equal(once.first(frame(7, hours, 5, 3)), false)
  once.forget(4)
  assert.equal(once.first(frame(7, hours, 5, 3)), false)
  once.forget(3)
  assert.equal(once.first(frame(7, hours, 5, 3)), true)
})

test('A picture that was away for eight hours comes back, and nothing from before does', () => {
  for (const rate of [90_000, 48_000]) {
    const once = new Once(), start = 1_800_000_000_000, hours = (8 * 90_000 / rate) * 3600
    const at = (second) => (second * rate) >>> 0
    for (let n = 0; n < 2000; n++) assert.equal(once.first(frame(7, at(n / 50), n), start + n * 20), true)
    const back = start + (40 + hours) * 1000
    // Something old that the server passes on once more, before it and after it.
    assert.equal(once.first(frame(7, at(10), 1), back), false)
    assert.equal(once.first(frame(7, at(40 + hours + 5), 9), back), true)
    assert.equal(once.first(frame(7, at(40 + hours + 6), 10), back + 1000), true)
    assert.equal(once.first(frame(7, at(40 + hours + 5), 9), back + 1000), false)
    assert.equal(once.first(frame(7, at(10), 1), back + 2000), false)
    assert.equal(once.first(frame(7, at(39.9), 1995), back + 2000), false)
  }
})

test('Clocks that start again at zero go on', () => {
  const once = new Once()
  for (let n = 0; n < 3000; n++) assert.equal(once.first(frame(7, (0xffffffff - 960 * 1500 + n * 960) >>> 0, n)), true, String(n))
})

test('Each stream and each key counts for itself', () => {
  const once = new Once()
  for (const [stream, key] of [[7, 0], [8, 0], [7, 1]]) assert.equal(once.first(frame(stream, 1000, 5, key)), true)
})

test('What has no stamp isn’t taken for one', () => {
  assert.equal(stampOf(new ArrayBuffer(3)), null)
  assert.equal(stampOf(new ArrayBuffer(40)), null)
})
