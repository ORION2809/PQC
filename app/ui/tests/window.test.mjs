import assert from 'node:assert/strict'
import { readFileSync, readdirSync } from 'node:fs'
import test from 'node:test'

const read = (name) => JSON.parse(readFileSync(new URL(`../../shell/${name}`, import.meta.url)))

// Tauri takes files that are dropped on a window for itself, and the page hears nothing of them. On
// Linux it has to, because the web view there doesn't say which files they are. See watchDrops.
test('files that are dropped on the window reach the page', () => {
  const [everywhere, linux] = ['tauri.conf.json', 'tauri.linux.conf.json'].map((name) => read(name).app.windows[0])
  assert.equal(everywhere.dragDropEnabled, false)
  assert.deepEqual(linux, { ...everywhere, dragDropEnabled: true })
  // The window hands them over. The page can read nothing by itself, also no folder that was dropped.
  assert.deepEqual(readdirSync(new URL('../../shell/capabilities', import.meta.url)), ['android.json', 'main.json'])
  // On Android it writes in parts what the person saves. Nothing is dropped there, and it still reads nothing.
  assert.deepEqual(read('capabilities/android.json').platforms, ['android'])
  assert.deepEqual(read('capabilities/android.json').permissions, ['fs:allow-open', 'fs:allow-write', 'core:resources:allow-close'])
  assert.ok(!read('capabilities/main.json').permissions.some((one) => /^fs:(?!allow-write-file$)/.test(one.identifier ?? one)))
  assert.equal(read('tauri.conf.json').plugins.fs.scopeDroppedPaths, false)
})
