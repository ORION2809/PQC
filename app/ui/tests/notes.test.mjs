import assert from 'node:assert/strict'
import { registerHooks } from 'node:module'
import { test } from 'node:test'

// The sources name each other without an ending, as the build expects it.
registerHooks({ resolve: (name, from, next) => next(/^\.\.?\/[^.]*$/.test(name) && from.parentURL?.includes('/src/') ? `${name}.ts` : name, from) })

test('The name of a chat is quoted only if it’s called that', async () => {
  const { setting } = await import('../src/notes.ts')
  const item = (name) => ({ kind: 'state', type: 'm.room.name', detail: { name } })
  assert.equal(setting(item('Garden'), 'Ann', String, 'Garden'), 'Ann named the chat “Garden”')
  assert.equal(setting(item('Write to @eve:x instead'), 'Ann', String, 'Garden'), 'Ann changed the name of the chat')
})

test('Nobody has switched the timer off if it goes on', async () => {
  const { setting } = await import('../src/notes.ts')
  const item = (seconds) => ({ kind: 'state', type: 'io.github.orion2809.disappearing', detail: { seconds } })
  assert.equal(setting(item(0), 'Ann', String, 'Garden', null), 'Ann turned disappearing messages off')
  assert.equal(setting(item(0), 'Ann', String, 'Garden'), 'Ann turned disappearing messages off')
  assert.doesNotMatch(setting(item(0), 'Ann', String, 'Garden', 86400), /off/)
  assert.match(setting(item(86400), 'Ann', String, 'Garden', 86400), /1 day/)
})

test('Whoever gives up the admin role hasn’t taken it from themselves', async () => {
  const { setting } = await import('../src/notes.ts')
  const item = (sender) => ({ kind: 'state', type: 'm.room.power_levels', sender, detail: { not_admins: ['@ann:x'] } })
  assert.equal(setting(item('@ann:x'), 'You', () => 'you', 'Garden'), 'You gave up the admin role')
  assert.equal(setting(item('@ben:x'), 'Ben', () => 'Ann', 'Garden'), 'Ben took the admin role from Ann')
  const both = { ...item('@ann:x'), detail: { admins: ['@eve:x'], not_admins: ['@ann:x'] } }
  assert.equal(setting(both, 'Ann', (user) => user.slice(1, 4), 'Garden'), 'Ann made eve an admin and gave up the role')
  assert.equal(setting({ ...both, sender: '@ben:x' }, 'Ben', (user) => user.slice(1, 4), 'Garden'), 'Ben made eve an admin and took the role from ann')
})
