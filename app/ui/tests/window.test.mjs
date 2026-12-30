import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'

const read = (name) => JSON.parse(readFileSync(new URL(`../../shell/${name}`, import.meta.url)))

// Tauri takes files that are dropped on a window for itself, and the page hears nothing of them. On
// Linux it has to, because the web view there doesn't say which files they are. See watchDrops.
test('files that are dropped on the window reach the page', () => {
  const [everywhere, linux] = ['tauri.conf.json', 'tauri.linux.conf.json'].map((name) => read(name).app.windows[0])
  assert.equal(everywhere.dragDropEnabled, false)
  assert.deepEqual(linux, { ...everywhere, dragDropEnabled: true })
  assert.deepEqual(read('capabilities/linux.json').platforms, ['linux'])
  assert.ok(!read('capabilities/main.json').permissions.includes('fs:allow-read-file'))
})
