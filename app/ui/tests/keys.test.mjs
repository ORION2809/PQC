import assert from 'node:assert/strict'
import { test } from 'node:test'
import { beside, older, withKey } from '../src/keys.ts'

const key = (user, device, index) => ({ call: 'c', identity: `${user}|${device}`, index, key: `${user} ${device} ${index}` })

test('Many keys of one person don’t push out anyone else’s', () => {
  let known = [key('@ann:x', 'phone', 0), key('@ben:x', 'phone', 0)]
  for (let device = 0; device < 20; device++) for (let index = 0; index < 16; index++) known = withKey(known, key('@max:x', `d${device}`, index))
  const of = (user) => known.filter(({ identity }) => identity.startsWith(user))
  assert.equal(of('@ann:x').length, 1)
  assert.equal(of('@ben:x').length, 1)
  assert.equal(of('@max:x').length, 32)
  assert.deepEqual(known.at(-1), key('@max:x', 'd19', 15))
})

test('A new key takes the place of the one with its number', () => {
  const [old, other, next] = [key('@ann:x', 'phone', 3), key('@ann:x', 'laptop', 3), { ...key('@ann:x', 'phone', 3), key: 'new' }]
  assert.deepEqual(withKey([old, other], next), [other, next])
})

test('A new connection doesn’t go back to an older key of its own', () => {
  const mine = (index, made) => ({ ...key('@ann:x', 'phone', index), made })
  const ben = key('@ben:x', 'phone', 0), last = { ...ben, call: 'before' }
  const known = [mine(0, 100), ben, last, mine(1, 200)]
  assert.deepEqual(beside(known, mine(1, 200)), [ben])
  assert.deepEqual(beside([...known, mine(2, 300)], mine(1, 200)), [ben, mine(2, 300)])
  // Another device of the same person says nothing of when it made its key.
  const laptop = key('@ann:x', 'laptop', 5)
  assert.deepEqual(beside([laptop, mine(0, 100)], mine(1, 200)), [laptop])
})

test('Older keys go, also when there is a newer one yet', () => {
  const [a, b, c] = [0, 1, 2].map((index) => key('@max:x', 'phone', index))
  const ben = key('@ben:x', 'phone', 0)
  const known = [a, ben, b, c]
  assert.deepEqual(older(known, b), [a])
  assert.deepEqual(older(known, c), [a, b])
  assert.deepEqual(older(known, a), [])
  assert.deepEqual(older([ben, c], b), [])
})
