import assert from 'node:assert/strict'
import test from 'node:test'
import { inOrder, queueOf } from '../src/order.ts'

test('an older look that comes later is left out', () => {
  const lists = inOrder()
  assert.equal(lists.isNews([7, 1]), true)
  assert.equal(lists.isNews([7, 3]), true)
  assert.equal(lists.isNews([7, 2]), false)
  assert.equal(lists.isNews([7, 3]), true)
  assert.equal(lists.isNews([7, 4]), true)
})

test('an engine that started again counts from the beginning', () => {
  const lists = inOrder()
  lists.isNews([7, 90])
  assert.equal(lists.isNews([8, 0]), true)
  assert.equal(lists.isNews([8, 1]), true)
})

test('news without a number is taken as it comes, and changes nothing for the others', () => {
  const states = inOrder()
  states.isNews([7, 5])
  assert.equal(states.isNews(), true)
  assert.equal(states.isNews([7, 4]), false)
  states.forget()
  assert.equal(states.isNews([7, 4]), true)
})

test('“off” waits for “on”, and nothing waits for another chat', () => {
  assert.equal(queueOf('rooms.pin', { room: '!a' }), queueOf('rooms.pin', { room: '!a' }))
  assert.notEqual(queueOf('rooms.pin', { room: '!a' }), null)
  assert.notEqual(queueOf('rooms.pin', { room: '!a' }), queueOf('rooms.pin', { room: '!b' }))
  assert.notEqual(queueOf('rooms.pin', { room: '!a' }), queueOf('rooms.mute', { room: '!a' }))
  assert.notEqual(queueOf('account.set_profile', {}), null)
  assert.notEqual(queueOf('trust.rename_device', { device: 'A' }), queueOf('trust.rename_device', { device: 'B' }))
  assert.notEqual(queueOf('people.block', { user: '@a:b' }), queueOf('people.block', { user: '@c:b' }))
})

test('“writes …” is over before the next one, and holds up no message', () => {
  assert.equal(queueOf('timeline.typing', { room: '!a' }), queueOf('timeline.typing', { room: '!a' }))
  assert.notEqual(queueOf('timeline.typing', { room: '!a' }), null)
  assert.notEqual(queueOf('timeline.typing', { room: '!a' }), queueOf('timeline.typing', { room: '!b' }))
  assert.notEqual(queueOf('timeline.typing', { room: '!a' }), queueOf('timeline.send', { room: '!a' }))
})

test('a draft doesn’t wait for the messages of its chat, and what only asks waits for nothing', () => {
  assert.equal(queueOf('timeline.send', { room: '!a' }), queueOf('timeline.edit', { room: '!a' }))
  assert.notEqual(queueOf('timeline.save_draft', { room: '!a' }), queueOf('timeline.send', { room: '!a' }))
  assert.notEqual(queueOf('timeline.react', { room: '!a' }), queueOf('timeline.send', { room: '!a' }))
  const react = (event, key) => queueOf('timeline.react', { room: '!a', event, key })
  assert.equal(react('$1', '👍'), react('$1', '👍'))
  assert.notEqual(react('$1', '👍'), react('$1', '❤️'))
  assert.notEqual(react('$1', '👍'), react('$2', '👍'))
  assert.equal(queueOf('rooms.info', { room: '!a' }), null)
  assert.equal(queueOf('app.state', {}), null)
})
