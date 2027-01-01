import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

const made = []
process.on('exit', () => {
  for (const one of made) try { rmSync(one, { recursive: true, force: true }) } catch { /* A window that still closes writes there. */ }
})

/** A folder that goes with this process. Each window leaves megabytes, and a day of tests filled the disk. */
export function passing(name) {
  const folder = mkdtempSync(join(tmpdir(), `${name}-`))
  made.push(folder)
  return folder
}
