// Starts the real interface for one person and gives short words for what they do.
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { electron } from './electron.mjs'
import { passing } from '../passing.mjs'

const here = dirname(fileURLToPath(import.meta.url))

export const BRIDGE = process.env.NACRE_BRIDGE ?? 'http://127.0.0.1:4173'
export const SERVER = process.env.NACRE_TEST_SERVER ?? 'http://127.0.0.1:8008'
export const PHONE = '390x844'
export const DESKTOP = process.env.NACRE_TEST_DESKTOP ?? '1280x820'

/** A finger from the left edge to the middle. */
export const SWIPE = () => {
  const on = document.elementFromPoint(5, innerHeight / 2) ?? document.body
  const at = (x) => new Touch({ identifier: 1, target: on, clientX: x, clientY: innerHeight / 2 })
  for (const [type, x] of [['touchstart', 5], ['touchmove', 90], ['touchmove', 180], ['touchend', 180]])
    on.dispatchEvent(new TouchEvent(type, { bubbles: true, cancelable: true, touches: type === 'touchend' ? [] : [at(x)], changedTouches: [at(x)] }))
}

export async function person(profile, size = DESKTOP, server = SERVER) {
  // To try the iPhone's way back without an iPhone.
  const swipes = process.env.NACRE_SWIPE && size === PHONE
  const { app, page } = await electron({
    args: ['--no-sandbox', ...(process.env.NACRE_TEST_ANY_CERTIFICATE ? ['--ignore-certificate-errors'] : []), ...(swipes ? ['--user-agent=iPhone'] : []), join(here, 'window.cjs')],
    env: { ...process.env, NACRE_WINDOW_DATA: passing('nacre-window'), NACRE_WINDOW_SIZE: size, NACRE_WINDOW_URL: `${BRIDGE}/?profile=${profile}` },
  })
  page.setDefaultTimeout(process.env.NACRE_PHONE === 'ios' ? 90_000 : 30_000)
  // The test signs in by hand here and there, and ten minutes later the app asks whether that was them.
  await page.addLocatorHandler(page.getByRole('dialog').filter({ hasText: 'Did you sign in on another device?' }), () => page.getByRole('button', { name: 'Yes, that was me' }).click({ timeout: 5000 }).catch(() => {}), { noWaitAfter: true })
  // Web views on phones that are some years old encrypt media in another way.
  if (process.env.NACRE_OLD_WEBVIEW) {
    await page.addInitScript(() => { delete window.RTCRtpScriptTransform })
    await page.reload()
  }
  // GitHub's Macs can't keep up with several people who send large pictures.
  if (process.env.NACRE_PHONE === 'ios' || process.env.NACRE_SMALL_VIDEO) {
    await page.addInitScript(() => {
      const ask = MediaDevices.prototype.getUserMedia
      MediaDevices.prototype.getUserMedia = function (want) {
        return ask.call(this, want?.video ? { ...want, video: { width: 320, height: 180, frameRate: 8 } } : want)
      }
    })
    await page.reload()
  }
  const problems = []
  page.on('pageerror', (error) => problems.push(`error: ${error.message}`))
  page.on('console', (line) => line.type() === 'error' && problems.push(`console: ${line.text().replace(/access_token=[^&\s]+/g, 'access_token=…')}`))

  return words({ app, page, problems, server, back: swipes ? () => page.evaluate(SWIPE) : undefined })
}

/** What a person does, in a window or in the app on an emulator. */
export function words({ app, page, problems, server, back = () => page.evaluate(() => window.nacreBack()) }) {
  const button = (name, within = page) => within.getByRole('button', { name, exact: true })
  const me = {
    app, page, problems, button,
    async register(username, name, password) {
      await page.getByLabel('Server').fill(server)
      await page.getByLabel('Your name').fill(name)
      await page.getByLabel('Username').fill(username)
      await page.getByLabel('Password').fill(password)
      await page.getByLabel('Again').fill(password)
      await button('Create account').click()
      if (process.env.NACRE_TEST_INVITE) {
        await page.getByLabel('Invite code').fill(process.env.NACRE_TEST_INVITE)
        await button('Create account').click()
      }
      await button('Create recovery key').click()
      await page.getByTestId('recovery-key').waitFor()
      const parts = await page.getByTestId('recovery-key').locator('span').allTextContents()
      return parts.join(' ')
    },
    async keepRecovery(key) {
      await page.getByRole('button', { name: 'I kept it' }).click()
      await page.getByLabel('Last group').fill(key.split(' ').at(-1))
      await button('Done').click()
      await page.getByRole('heading', { name: 'Chats' }).waitFor()
    },
    async signIn(username, password) {
      // After signing out the page begins with the right form.
      await button('I already have an account').or(button('Create a new account')).waitFor()
      if (await button('I already have an account').count()) await button('I already have an account').click()
      await page.getByLabel('Server').fill(server)
      await page.getByLabel('Username').fill(username)
      await page.getByLabel('Password').fill(password)
      await button('Sign in').click()
      await page.getByRole('heading', { name: 'Approve this device.' }).waitFor()
    },
    async say(text) {
      const box = page.getByRole('textbox', { name: 'Message', exact: true })
      // Another line can take the place of the box for a moment, and the words would go nowhere. A person sees that.
      for (let tries = 0; tries < 5; tries++) {
        await box.fill(text)
        await new Promise((next) => setTimeout(next, 50))
        if ((await box.inputValue()) === text) break
      }
      await button('Send').click()
    },
    back,
    sees: (text) => page.locator('.bubble', { hasText: text }).last().waitFor(),
    // By its name: a group can say under its own that somebody joined.
    chat: (name) => page.locator('.chat-list .chat-row', { has: page.locator('.chat-top b', { hasText: name }) }).first(),
    shot: (path) => page.screenshot({ path }),
  }
  return me
}
