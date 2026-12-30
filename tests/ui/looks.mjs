// Pictures of every screen, from the made-up people in app/ui/src/demo.ts. No server needed.
//
//     (cd app/ui && npm run dev) &
//     node tests/ui/looks.mjs <folder> [only]
//
// `only` is a part of a picture's name, to redo a few.
import { mkdirSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { mkdtempSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { electron } from './electron.mjs'

const here = dirname(fileURLToPath(import.meta.url))
const DEV = process.env.NACRE_DEV ?? 'http://127.0.0.1:5173'
const out = process.argv[2] ?? join(tmpdir(), 'nacre-looks')
const only = process.argv[3]
mkdirSync(out, { recursive: true })
const wait = (ms) => new Promise((done) => setTimeout(done, ms))
const DESKTOP = '1280x820'
const PHONE = '390x844'

const rightClick = (text) => async (page) => { await page.locator('.bubble', { hasText: text }).first().click({ button: 'right' }); await page.locator('.menu').waitFor() }
const click = (name) => async (page) => { await page.getByRole('button', { name, exact: true }).first().click(); await wait(350) }
const settings = (row) => async (page) => { await page.getByRole('button', { name: 'Settings', exact: true }).first().click(); if (row) await page.locator('.settings .row', { hasText: row }).first().click(); await wait(350) }

/** name, size, scene and query, theme, then what to do before the picture. */
const SHOTS = [
  ['welcome-desktop', DESKTOP, 'demo=welcome', 'light'],
  ['welcome-desktop-dark', DESKTOP, 'demo=welcome', 'dark'],
  ['welcome-phone', PHONE, 'demo=welcome', 'light'],
  ['recovery-key-desktop', DESKTOP, 'demo=recovery', 'light', click('Create recovery key')],
  ['recovery-key-phone-dark', PHONE, 'demo=recovery', 'dark', click('Create recovery key')],
  ['approve-phone', PHONE, 'demo=approve', 'light'],
  ['locked-phone-dark', PHONE, 'demo=locked', 'dark'],
  ['chats-desktop', DESKTOP, 'demo=chats&open=tomas', 'light'],
  ['chats-desktop-dark', DESKTOP, 'demo=chats&open=tomas', 'dark'],
  ['nothing-open-desktop', DESKTOP, 'demo=chats', 'light'],
  ['nothing-open-desktop-dark', DESKTOP, 'demo=chats', 'dark'],
  ['group-desktop', DESKTOP, 'demo=chats&open=club', 'light'],
  ['group-details-desktop-dark', DESKTOP, 'demo=chats&open=club', 'dark', click('Chat details')],
  ['contact-details-desktop', DESKTOP, 'demo=chats&open=tomas', 'light', click('Chat details')],
  ['beginning-desktop', DESKTOP, 'demo=chats&open=olaf', 'light'],
  ['beginning-phone-dark', PHONE, 'demo=chats&open=olaf', 'dark'],
  ['failed-phone', PHONE, 'demo=chats&open=jonas', 'light'],
  ['menu-desktop', DESKTOP, 'demo=chats&open=tomas', 'light', rightClick('needs paint')],
  ['emoji-desktop-dark', DESKTOP, 'demo=chats&open=tomas', 'dark', click('Emoji')],
  ['typing-desktop', DESKTOP, 'demo=typing&open=tomas', 'light'],
  ['changed-desktop', DESKTOP, 'demo=changed&open=tomas', 'light'],
  ['older-desktop', DESKTOP, 'demo=chats&open=jonas&keys=older', 'light', click('Chat details')],
  ['older-phone-dark', PHONE, 'demo=chats&open=olaf&keys=older', 'dark'],
  ['needs-update-desktop', DESKTOP, 'demo=chats&open=olaf&keys=needs_update', 'light', click('Chat details')],
  ['keys-incomplete-phone', PHONE, 'demo=chats&open=olaf&keys=incomplete', 'light'],
  ['left-out-by-the-server-desktop', DESKTOP, 'demo=missing&open=club', 'light', async (page) => { await page.getByTestId('missing').waitFor(); await page.getByTestId('late').waitFor() }],
  ['keys-in-a-group-desktop-dark', DESKTOP, 'demo=chats&open=club&keys=needs_update', 'dark'],
  ['compared-before-desktop-dark', DESKTOP, 'demo=chats&open=ines', 'dark', click('Chat details')],
  ['offline-phone', PHONE, 'demo=offline', 'light'],
  ['empty-desktop', DESKTOP, 'demo=empty', 'light'],
  ['list-phone', PHONE, 'demo=chats', 'light'],
  ['list-phone-dark', PHONE, 'demo=chats', 'dark'],
  ['chat-phone', PHONE, 'demo=chats&open=tomas', 'light'],
  ['chat-phone-dark', PHONE, 'demo=chats&open=tomas', 'dark'],
  ['group-phone-dark', PHONE, 'demo=chats&open=club', 'dark'],
  ['settings-desktop', DESKTOP, 'demo=chats&open=tomas', 'light', settings()],
  ['settings-phone-dark', PHONE, 'demo=chats', 'dark', settings()],
  ['protection-desktop', DESKTOP, 'demo=chats&open=tomas', 'light', settings('Protection')],
  ['protection-phone-dark', PHONE, 'demo=chats', 'dark', settings('Protection')],
  ['devices-desktop-dark', DESKTOP, 'demo=chats&open=tomas', 'dark', settings('Devices')],
  ['appearance-desktop', DESKTOP, 'demo=chats&open=tomas', 'light', settings('Appearance')],
  ['new-chat-desktop', DESKTOP, 'demo=chats&open=tomas', 'light', click('New chat')],
  ['new-chat-phone-dark', PHONE, 'demo=chats', 'dark', click('New chat')],
  ['verify-desktop', DESKTOP, 'demo=verify&open=tomas', 'light', async (page) => { await page.getByTestId('emoji').waitFor() }],
  ['added-desktop', DESKTOP, 'demo=added&open=tomas', 'light', async (page) => { await page.getByText('Did you add this device?').waitFor() }],
  ['added-phone-dark', PHONE, 'demo=added&open=tomas', 'dark', async (page) => { await page.getByRole('button', { name: 'No', exact: true }).click(); await page.getByText('New since').waitFor() }],
  ['verify-phone-dark', PHONE, 'demo=verify&open=tomas', 'dark', async (page) => { await page.getByTestId('emoji').waitFor() }],
  ['incoming-desktop', DESKTOP, 'demo=incoming&open=tomas', 'light', async (page) => { await page.getByTestId('incoming').waitFor() }],
  ['incoming-phone-dark', PHONE, 'demo=incoming', 'dark', async (page) => { await page.getByTestId('incoming').waitFor() }],
  ['call-desktop', DESKTOP, 'demo=call&open=tomas', 'dark', async (page) => { await page.getByTestId('call').waitFor() }],
  ['call-phone', PHONE, 'demo=call&open=tomas', 'dark', async (page) => { await page.getByTestId('call').waitFor() }],
  ['call-group-desktop', DESKTOP, 'demo=call&group&open=club', 'dark', async (page) => { await page.getByTestId('call').waitFor() }],
  ['call-group-phone', PHONE, 'demo=call&group&open=club', 'dark', async (page) => { await page.getByTestId('call').waitFor() }],
  ['small-call-desktop', DESKTOP, 'demo=call&small&open=tomas', 'light', async (page) => { await page.getByTestId('small-call').waitFor() }],
]

for (const [name, size, query, theme, act] of SHOTS) {
  if (only && !name.includes(only)) continue
  const { app, page } = await electron({
    args: ['--no-sandbox', join(here, 'window.cjs')],
    env: { ...process.env, NACRE_WINDOW_DATA: mkdtempSync(join(tmpdir(), 'nacre-window-')), NACRE_WINDOW_SIZE: size, NACRE_WINDOW_URL: `${DEV}/?${query}` },
  })
  try {
    page.setDefaultTimeout(15_000)
    const problems = []
    page.on('pageerror', (error) => problems.push(error.message))
    page.on('console', (line) => line.type() === 'error' && problems.push(line.text()))
    await page.evaluate((look) => { localStorage.setItem('theme', JSON.stringify(look)); localStorage.setItem('recovery-kept', 'true') }, theme)
    await page.reload()
    await page.locator('.home, .start').first().waitFor()
    if (query.includes('open=')) await page.locator('.timeline:not(.loading)').waitFor()
    await wait(900)
    if (act) await act(page)
    await wait(700)
    // Let what fades in arrive.
    await page.evaluate(() => Promise.race([Promise.allSettled(document.getAnimations().filter((one) => Number.isFinite(one.effect?.getComputedTiming().endTime)).map((one) => one.finished)), new Promise((done) => setTimeout(done, 1500))]))
    await page.screenshot({ path: join(out, `${name}.png`) })
    console.log(problems.length ? 'PROBLEM' : 'ok  ', name, problems.slice(0, 3).join(' | '))
  } catch (error) {
    console.log('FAIL', name, error.message.split('\n')[0])
  } finally {
    await app.close().catch(() => {})
  }
}
console.log(`pictures in ${out}`)
