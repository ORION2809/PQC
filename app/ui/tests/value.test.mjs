import assert from 'node:assert/strict'
import { test } from 'node:test'
import { setTimeout as wait } from 'node:timers/promises'
import { Store } from '../src/value.ts'

test('one part of the page that can’t show a change right now doesn’t keep it from the others', async () => {
  const store = new Store(0)
  const seen = []
  let busy = true
  store.subscribe(() => {
    if (busy) throw new Error('Maximum update depth exceeded')
    seen.push(`first ${store.get()}`)
  })
  store.subscribe(() => seen.push(`second ${store.get()}`))
  const stop = store.subscribe(() => { throw new Error('gone by then') })
  store.set(1)
  stop()
  busy = false
  assert.deepEqual(seen, ['second 1'])
  await wait(20)
  assert.deepEqual(seen, ['second 1', 'first 1'])
})
