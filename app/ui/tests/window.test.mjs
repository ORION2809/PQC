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
  assert.deepEqual(readdirSync(new URL('../../shell/capabilities', import.meta.url)), ['main.json'])
  // Nor can it write anywhere. The shell asks where a file goes, see its saving.rs. And no notification for later: that
  // would still come after signing out.
  const allowed = read('capabilities/main.json').permissions.map((one) => one.identifier ?? one)
  assert.deepEqual(allowed.filter((one) => /^(fs|dialog):|^notification:(default|allow-(batch|show))/.test(one)), [])
  assert.equal(read('tauri.conf.json').plugins.fs.scopeDroppedPaths, false)
})
