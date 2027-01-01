import assert from 'node:assert/strict'
import { registerHooks } from 'node:module'
import { test } from 'node:test'

// The sources name each other without an ending, as the build expects it.
registerHooks({ resolve: (name, from, next) => next(/^\.\.?\/[^.]*$/.test(name) && from.parentURL?.includes('/src/') ? `${name}.ts` : name, from) })
const { sameNames, whose, wrote } = await import('../src/whose.ts')
const { gist } = await import('../src/format.ts')

test('Words that stand alone say whose they are', () => {
  const [ann, eve, team] = [
    { id: '!1', name: 'Ann', direct: true, contact: '@ann:x' },
    { id: '!2', name: 'ann', direct: true, contact: '@eve:x' },
    { id: '!3', name: 'Team', direct: false, people: 3 },
  ]
  assert.deepEqual([...sameNames([ann, eve, team])].sort(), ['@ann:x', '@eve:x'])
  assert.equal(whose(eve), '@eve:x')
  assert.equal(whose(team), 'Group, 3 people')
  assert.equal(whose({ ...team, people: 6, with: ['Ben', 'Cleo', 'Eli'] }), 'Group with Ben, Cleo, Eli and 2 more')
  assert.equal(whose({ ...team, with: ['Ben', 'Cleo'] }), 'Group with Ben, Cleo')
  // Eve writes "Ann: call me at this number".
  assert.equal(wrote(team, { sender: '@eve:x', name: 'Eve' }), 'Eve: ')
  assert.equal(wrote(team, { sender: '@eve:x', name: 'Ann', twin: true }), 'Ann (@eve:x): ')
  assert.equal(wrote(eve, { sender: '@eve:x', name: 'ann' }), '')
  assert.equal(wrote(team, { sender: '@me:x' }, true), 'You: ')
})

test('What someone only passed on isn’t in their words', () => {
  assert.equal(gist({ kind: 'message', type: 'text', text: 'I quit', forwarded: true }, '@me:x'), 'Forwarded: I quit')
  assert.equal(gist({ kind: 'deleted', unproven: true }, '@me:x'), 'Deleted, says the server')
})
