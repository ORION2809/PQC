import assert from 'node:assert/strict'
import test from 'node:test'
import { inOrder } from '../src/order.ts'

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
