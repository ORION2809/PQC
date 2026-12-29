import assert from 'node:assert/strict'
import { test } from 'node:test'
import { withKey } from '../src/keys.ts'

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
