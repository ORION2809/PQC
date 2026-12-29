// Opens a window of Electron, which stands for the browser part of the app in these tests.
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const need = createRequire(join(dirname(fileURLToPath(import.meta.url)), '../../app/ui/package.json'))
const { _electron } = need('playwright-core')

/**
 * On GitHub's busy Macs, Electron itself now and then stops while it starts ("Network service
 * crashed"), before it has opened a page. Nothing of the app has run then, so it's started once more.
 */
export async function electron({ args, env }) {
  for (let turn = 1; ; turn++) {
    let app
    try {
      app = await _electron.launch({ executablePath: need('electron'), args, env, timeout: 90_000 })
      return { app, page: await app.firstWindow({ timeout: 60_000 }) }
    } catch (problem) {
      console.log(`     Electron didn’t start (${turn}): ${problem.message.split('\n')[0]}`)
      app?.process().kill('SIGKILL')
      if (turn === 3) throw problem
    }
  }
}
