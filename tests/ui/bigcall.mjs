// A video call with more people than the main test has.
//     node tests/ui/bigcall.mjs 6 [folder for a picture]
import { join } from 'node:path'
import { DESKTOP, person, SERVER } from './person.mjs'

const size = Number(process.argv[2] ?? 6)
const out = process.argv[3]
const id = Date.now().toString(36)
const NAMES = ['Mira', 'Tomás', 'Ines', 'Anouk', 'Bram', 'Chidi', 'Dalia', 'Emil', 'Farah', 'Goran', 'Hana', 'Ivo']
const user = (at) => `call${at}${id}`
const address = (at) => `@${user(at)}:${process.env.NACRE_TEST_SERVER_NAME ?? 'pqc.localhost'}`
const wait = (ms) => new Promise((done) => setTimeout(done, ms))
const start = Date.now()
const say = (text) => console.log(`${((Date.now() - start) / 1000).toFixed(1).padStart(6)} s  ${text}`)
async function until(test, words, ms = 60_000) {
  for (const end = Date.now() + ms; Date.now() < end; await wait(250)) if (await test()) return
  throw new Error(words)
}

const people = await Promise.all(Array.from({ length: size }, (_, at) => person(`call${at}${id}`, at ? '640x480' : DESKTOP)))
let failed = 0
try {
  await Promise.all(people.map(async (one, at) => one.keepRecovery(await one.register(user(at), NAMES[at % NAMES.length], 'correct horse battery 42'))))
  say(`${size} accounts`)
  const [first, ...others] = people
  await first.button('New chat').first().click()
  await first.page.locator('.row', { hasText: 'New group' }).click()
  for (let at = 1; at < size; at++) {
    await first.page.getByLabel('Find people').fill(address(at))
    await first.page.locator('.person', { hasText: address(at) }).click()
  }
  await first.page.getByRole('button', { name: 'Next' }).click()
  await first.page.getByLabel('Group name').fill('Many cameras')
  await first.button('Create group').click()
  await first.page.locator('.conversation-title', { hasText: 'Many cameras' }).waitFor()
  await Promise.all(others.map((one) => one.button('Accept').click()))
  await first.say('Ready?')
  await Promise.all(others.map((one) => one.sees('Ready?')))
  say('everyone is in the group')

  await first.button('Video call').click()
  await Promise.all(others.map((one) => one.button('Answer').click()))
  const answered = Date.now()
  const pictures = (one) => one.page.evaluate(() => [...document.querySelectorAll('.tile video')].filter((video) => video.videoWidth > 0 && video.currentTime > 0.3).length)
  const sound = (one) => one.page.evaluate(() => [...document.querySelectorAll('audio')].filter((audio) => audio.srcObject?.active && !audio.paused).length)
  for (const one of people) {
    await until(async () => (await pictures(one)) === size, `someone sees fewer than ${size} pictures`)
    await until(async () => (await sound(one)) >= size - 1, 'someone doesn’t hear everyone')
    await until(async () => (await one.page.getByTestId('call-protected').count()) === 1, 'someone hasn’t got every key')
  }
  say(`everyone sees and hears everyone, ${((Date.now() - answered) / 1000).toFixed(1)} s after the answers`)
  if (out) await first.shot(join(out, 'big-call.png'))

  await others.at(-1).button('Leave the call').click()
  const left = people.slice(0, -1)
  for (const one of left) await until(async () => (await one.page.locator('.tile').count()) === size - 1 && (await one.page.getByTestId('call-protected').count()) === 1, 'the call isn’t whole after someone left')
  await wait(3000)
  for (const one of left) {
    const moved = await one.page.evaluate(async () => {
      const videos = [...document.querySelectorAll('.tile video')]
      const before = videos.map((video) => video.currentTime)
      await new Promise((done) => setTimeout(done, 2000))
      return videos.every((video, at) => video.currentTime > before[at])
    })
    if (!moved) throw new Error('a picture stopped after the keys changed')
  }
  say('the call goes on with new keys after someone left')
} catch (error) {
  failed = 1
  console.log(`FAIL ${error.message}`)
  if (out) await Promise.all(people.map((one, at) => one.shot(join(out, `big-call-failed-${at}.png`)).catch(() => {})))
}
await Promise.all(people.map((one) => one.app.close()))
process.exit(failed)
