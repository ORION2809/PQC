/** What the interface knows, kept current by the engine's events. */
import { forgetNames } from './names'
import { countsAsUnread, exactly, shortName } from './format'
import { useEffect, useSyncExternalStore } from 'react'
import { type Change, changed } from './changes'
import { code, listen, run, words } from './engine'
import { forgetMedia, type Ready, type VoiceRecorder } from './media'
import { inOrder, type Order } from './order'
import { PHONE, whenLinkFails } from './system'
import { CLOSED } from './phase'
import type { AppState, Item, MediaSource, Ringing, RoomSummary, Verification } from './types'
import { Store } from './value'

export { Store }

export function useStore<T>(store: Store<T>): T {
  return useSyncExternalStore(store.subscribe, store.get)
}
/** What concerns one chat. Whoever shows it isn't drawn again when something changes in another one. */
export function useOne<T>(store: Store<Record<string, T>>, room: string): T | undefined {
  return useSyncExternalStore(store.subscribe, () => store.get()[room])
}

/** One plain value out of a store. Whoever wants to know only that isn't drawn again when the rest changes: a
 *  call changes whenever somebody in it begins or stops to speak. */
export function usePart<T, P extends string | number | boolean | null | undefined>(store: Store<T>, part: (all: T) => P): P {
  return useSyncExternalStore(store.subscribe, () => part(store.get()))
}

export const ofAccount: ((atStart: boolean) => void)[] = []
/** A setting that stays on this device. Never anything from a chat. With `account`, it goes when that signs out. */
export function kept<T>(name: string, initial: T, account = false): Store<T> {
  let value = initial
  try {
    value = JSON.parse(localStorage.getItem(name) ?? '') as T
  } catch {
    // First start.
  }
  const store = new Store(value)
  store.subscribe(() => localStorage.setItem(name, JSON.stringify(store.get())))
  if (account) ofAccount.push((atStart) => {
    // A page that has just been opened hears of a try to sign in from before that.
    if (atStart && name === 'server') return
    store.set(initial)
    localStorage.removeItem(name)
  })
  return store
}

whenLinkFails(() => say('That link couldn’t be opened. You can copy it and open it yourself.', 'error'))
export const app = new Store<AppState>({ phase: 'starting', has_passcode: false })
export const connection = new Store<'online' | 'connecting' | 'offline'>('connecting')
export const rooms = new Store<RoomSummary[] | null>(null)
export const openRoom = new Store<string | null>(null)
/** A message that the open chat should show, found by a search. */
export const wantedEvent = new Store<string | null>(null)
/** What stands in the search field. */
export const searched = new Store('')
/** A message that waited, by its number, and that won't be sent. Someone can be changing it right now. */
export const notToBeSent = new Store<string | null>(null)
export const typing = new Store<Record<string, string[]>>({})
export const verification = new Store<Verification | null>(null)
/** Comparisons that were closed or declined here before there was anything to compare. */
export const putAway = new Set<string>()
/** Who is calling. Two people can call at the same time: the newest is on top, and then the other one again. */
export const ringing = new Store<Ringing[]>([])
export const stopRinging = (ring: Ringing) => ringing.set((all) => all.filter((one) => one !== ring))
export const toasts = new Store<{ id: number; text: string; tone: 'info' | 'error' }[]>([])
/** Goes up when someone's identity changed or was accepted, so that views look again. */
export const identities = new Store(0)
/** Whom the last of them was about, or nobody if that isn't known. */
export const keyNews = new Store<string[]>([])
/** When this device was away for longer than the server keeps messages, `days` long: those between the two never came. */
export type Absence = { from: number; to: number; days: number }
export const absences = new Store<Absence[]>([])

export type Theme = 'system' | 'light' | 'dark'
export const theme = kept<Theme>('theme', 'system')
/** The day it is. Whoever says “Today” somewhere looks at it, because the app can stay open for weeks. */
export const dayIs = (trips = 0) => `${new Date().toDateString()} ${trips}`
export const today = new Store(dayIs())
export const textSize = kept<number>('text-size', 1)
export const notify = kept<{ on: boolean; show_content: boolean }>('notifications', { on: true, show_content: false }, true)
/** Android: keep a connection to the server while another app is in front. */
export const stayConnected = kept<boolean>('stay-connected', true, true)
/** Android: no pictures of the screen. Until someone chooses, it goes with the app lock. */
export const shieldScreen = kept<boolean | null>('shield-screen', null, true)
/** The same on all devices of the person: the engine tells the others. */
export const readReceipts = kept<boolean>('read-receipts', true, true)
export const lockAfter = kept<number>('lock-after', 5, true)
/** False from the moment a recovery key is made until the person showed that they kept it. */
export const recoveryKept = new Store(true)
// Not on the disk: the engine writes down when it begins, and says so after every start. Someone who closed the app
// before that would otherwise have to make a new one, although the old one still works.
ofAccount.push(() => recoveryKept.set(true))
/** Without a connection no key can be made, and the chats are here all the same. */
export const recoveryLater = new Store(false)
/** The server has refused a new key, perhaps because it's full. Nobody is kept from their chats for that. */
export const recoveryRefused = new Store(false)
ofAccount.push(() => recoveryRefused.set(false))
ofAccount.push(() => recoveryLater.set(false))
/** The settings are showing a new recovery key right now, so the big screen for it isn't needed. */
export const recoveryInSettings = new Store(false)
/** Here, and not in the screen that asks for it, so that a new key outlives a closed dialog. */
/** How many places on the screen show the recovery key, or wait for it to be written there. */
export const secretsShown = new Store(0)
export function useSecretOnScreen(on = true) {
  useEffect(() => {
    if (!on) return
    secretsShown.set((many) => many + 1)
    return () => secretsShown.set((many) => many - 1)
  }, [on])
}
export const newRecovery = new Store<{ busy: boolean; key: string | null }>({ busy: false, key: null })
/** Files that only come when someone opens them: very large ones, and more than enough in one day. */
export const notHere = new Store<ReadonlyMap<string, boolean>>(new Map())
// Not the address alone: a profile picture is fetched unencrypted, and may have the address of an encrypted file.
export const fileKey = (source: MediaSource) => JSON.stringify(source)
/** And whether the server has deleted them. */
export type FileAway = { source: MediaSource; gone: boolean }
export const filesAway = (all: FileAway[]) => notHere.set(new Map(all.map(({ source, gone }) => [fileKey(source), gone])))

let nextToast = 1
/** `waits`: nobody may be looking right now. It stays until somebody does something, and for a while after that. They are
 *  there then, and `waits` hears of it. */
export function say(text: string, tone: 'info' | 'error' = 'info', waits?: () => void) {
  const id = nextToast++
  toasts.set((all) => [...all.slice(-2), { id, text, tone }])
  const goes = () => setTimeout(() => toasts.set((all) => all.filter((toast) => toast.id !== id)), tone === 'error' ? 7000 : 3500)
  if (!waits) return void goes()
  const seen = new AbortController()
  for (const kind of ['pointerdown', 'keydown', 'wheel']) document.addEventListener(kind, () => { seen.abort(); if (toasts.get().some((toast) => toast.id === id)) waits(); goes() }, { signal: seen.signal, passive: true })
}

/** Run something from a button: a failure becomes a message. */
/** For what a menu starts: it's closed by then, and on a slow line nothing would show that it's under way. */
export async function underWay<T>(what: string, work: Promise<T>, told = false): Promise<T | undefined> {
  const slow = window.setTimeout(() => say(what), 1500)
  return attempt(work.finally(() => clearTimeout(slow)), told)
}
/** What was pressed a moment before the lock, and didn't get through. */
let undone = 0
/** What the lock stopped. While it's closed, the engine has no account, and says “Sign in first.” to what comes after that. */
export const isOfTheLock = (error: unknown) => app.get().phase === 'locked' && ['locked', 'signed_out'].includes(code(error) ?? '')
/** `told`: whoever pressed that hears afterwards that it wasn't done. Nothing else shows it. */
export async function attempt<T>(work: Promise<T>, told = false): Promise<T | undefined> {
  try {
    return await work
  } catch (error) {
    // On the lock screen nobody asked for anything. What got lost is said afterwards.
    if (!isOfTheLock(error)) say(words(error), 'error')
    else if (told) undone++
    return undefined
  }
}

// ------------------------------------------------------------- open chats

/** `sure`: the engine has said how many are new, for this visit, and `told` is that number for these items. */
export type OpenChat = { items: Item[]; loading: boolean; sure: boolean; told?: number; atStart: boolean; refused?: boolean; draft: string; answers?: string | null; named?: Record<string, string> | null; problem: string | null }
const EMPTY: OpenChat = { items: [], loading: true, sure: false, atStart: false, draft: '', problem: null }
export const chats = new Store<Record<string, OpenChat>>({})

const patch = (room: string, change: Partial<OpenChat>) =>
  chats.set((all) => ({ ...all, [room]: { ...(all[room] ?? EMPTY), ...change } }))

/** What stands in the text box of each chat, as of now. The engine saves it a moment later. */
const drafts = new Map<string, string>()
export const draftOf = (room: string) => drafts.get(room) ?? chats.get()[room]?.draft ?? ''
/** Which message these words answer. Without it they'd go out as something of their own, and mean something else. */
const answers = new Map<string, string | null>()
/** Whom these words name, and as whom: of two people with one name only the one who was picked from the list is meant. */
const named = new Map<string, Map<string, string>>()
export function namedIn(room: string) {
  if (!named.has(room)) named.set(room, new Map(Object.entries(chats.get()[room]?.named ?? {})))
  return named.get(room)!
}
const draftWith = (room: string) => ({ room, text: toKeep(room), answers: answerOf(room), named: Object.fromEntries(named.get(room) ?? Object.entries(chats.get()[room]?.named ?? {})) })
export const answerOf = (room: string) => (answers.has(room) ? answers.get(room) : chats.get()[room]?.answers) ?? null
export function keepAnswer(room: string, event: string | null) {
  if (CLOSED.includes(app.get().phase) || gone.has(room) || answerOf(room) === event) return
  answers.set(room, event)
  if (draftOf(room).trim()) saveDraft(room)
}
/** The same for the list of chats, as of when each chat was left. */
export const leftOver = new Store<Record<string, string>>({})
// That nothing is left is noted too: what the engine knew at the start can come later.
const noteLeftOver = (room: string, text: string) =>
  leftOver.get()[room] !== text && leftOver.set((all) => ({ ...all, [room]: text }))
let saving: { room: string; timer: number } | null = null
/** What was sent, but the engine doesn't have yet. It's saved in front of the draft, for whoever closes the app at that moment. */
const onItsWay = new Map<string, string[]>()
/** After the lock or a start only the chat itself knows what was written. */
const toKeep = (room: string) => [...(onItsWay.get(room) ?? []), draftOf(room)].filter(Boolean).join('\n')
/** Chats whose draft is being saved. The value says that it changed since. */
const beingSaved = new Map<string, boolean>()
/** The server had ended the session when these were to be saved, and the engine had closed the account already. */
const notSaved = new Set<string>()
/** They wait here while the app asks for the password: somebody had just written them. For no other account, and no lock. */
let writtenLast: { account?: string | null; kept: ReturnType<typeof draftWith>[] } | null = null
function keepWrittenLast() {
  const state = app.get()
  if (state.phase !== 'needs_password') return void (writtenLast = null)
  const words = new Map([...new Set([...notSaved, ...beingSaved.keys(), ...(saving ? [saving.room] : [])])].map((room) => [room, draftWith(room)]))
  for (const [room, caption] of captionsLeft()) words.set(room, { ...(words.get(room) ?? draftWith(room)), text: [words.get(room)?.text ?? toKeep(room), caption].filter((one) => one.trim()).join('\n') })
  const all = [...words.values()].filter((one) => one.text.trim())
  if (all.length) writtenLast = { account: state.user_id ?? state.account, kept: all }
}
function writtenIsBack() {
  const last = writtenLast
  writtenLast = null
  if (!last || last.account !== app.get().user_id) return
  for (const one of last.kept) {
    drafts.set(one.room, one.text)
    answers.set(one.room, one.answers)
    named.set(one.room, new Map(Object.entries(one.named)))
    noteLeftOver(one.room, one.text)
    saveDraft(one.room)
  }
  say('What you wrote last wasn’t sent. It’s back in the text box of its chat.')
}
/** Said once. */
let draftsLost = false
/** One at a time, and the next one with the newest words: whoever writes quickly doesn't wait for all that is out of date. */
function saveDraft(room: string) {
  if (beingSaved.has(room)) return void beingSaved.set(room, true)
  beingSaved.set(room, false)
  const now = life
  const over = () => {
    if (life !== now) return
    const changed = beingSaved.get(room)
    beingSaved.delete(room)
    if (changed && !CLOSED.includes(app.get().phase)) saveDraft(room)
  }
  run('timeline.save_draft', draftWith(room)).then(() => {
    notSaved.delete(room)
    over()
  }, (error) => {
    if (life === now && ['signed_out', 'locked'].includes(code(error) ?? '')) notSaved.add(room)
    over()
    if (code(error) !== 'disk_full' || draftsLost) return
    draftsLost = true
    say('This device is full, so what you’re writing isn’t kept if Nacre closes. Free some space.', 'error')
  })
}
/** What was typed in the last moment and isn't saved yet. Whoever takes it here saves it. */
/** The words under files that wait to be sent. The files go with the lock, and the words are somebody's work. */
const captionsLeft = () => [
  ...[...captionsOnTheirWay].filter(([room]) => !unsentFiles.get(room)?.caption.trim()),
  ...[...unsentFiles].map(([room, { caption }]) => [room, caption] as const),
].map(([room, words]) => [room, words.trim()] as const).filter(([, words]) => words)
export function captionsStay() {
  for (const [room, words] of captionsLeft()) captionStays(room, words)
  captionsOnTheirWay.clear()
}
export function captionStays(room: string, words: string) {
  if (!words.trim()) return
  keepDraft(room, [draftOf(room), words.trim()].filter(Boolean).join('\n'))
  captionsKept = true
}
let captionsKept = false
export function unsaved() {
  if (!saving) {
    // Or these came while older words were still being saved, and would have been the next.
    const next = [...beingSaved].find(([, changed]) => changed)?.[0]
    return next && draftWith(next)
  }
  const { room, timer } = saving
  clearTimeout(timer)
  saving = null
  return draftWith(room)
}
/** Gives words to the engine, and says whether it took them. Until then they're kept on this device. */
export async function handOver(room: string, words: string, send: () => Promise<boolean | undefined>) {
  onItsWay.set(room, [...(onItsWay.get(room) ?? []), words])
  drafts.set(room, '')
  noteLeftOver(room, '')
  if (saving?.room === room) {
    clearTimeout(saving.timer)
    saving = null
  }
  saveDraft(room)
  const now = life
  const sent = await send()
  if (life !== now) return sent
  const left = onItsWay.get(room) ?? []
  const at = left.indexOf(words)
  if (at >= 0) onItsWay.set(room, left.filter((_, index) => index !== at))
  if (sent && !CLOSED.includes(app.get().phase)) saveDraft(room)
  return sent
}
/** Voice messages that the engine didn't take. Each stays with its chat until it's sent or thrown away. */
/** Goes up when someone presses a notification. */
export const followed = new Store(0)

/** Chats that this person is just leaving, so that nobody tells them. */
export const leaving = new Set<string>()
/** What someone made of a message that they were changing, when they went away before it was saved. */
export const halfChanged = new Map<string, { room: string; text: string; from: string | null; named?: Map<string, string> }>()
/** `from`: what the message said until then. Nothing if it doesn't matter what it says by now. */
export function keepChange(item: string, room: string, text: string, from: string | null, named?: Map<string, string>) {
  // The text box goes a moment after everything else.
  if (gone.has(room)) return
  if (CLOSED.includes(app.get().phase)) changesLeft += Number(shut())
  else {
    halfChanged.set(item, { room, text, from, named: named && new Map(named) })
    looksForThem ||= window.setInterval(forgetThose, 10_000)
  }
}
let looksForThem = 0
/** Nobody can go on changing a message that has gone, and the app would ask about it at each end. */
async function forgetThose() {
  for (const [item, half] of [...halfChanged]) if (await isGoneFor(half.room, item) && halfChanged.get(item) === half) halfChanged.delete(item)
  if (halfChanged.size) return
  clearInterval(looksForThem)
  looksForThem = 0
}
/** Once a waiting message is sent it has another name, and nobody would find them under the old one. */
function renameChanges(before: Item[], items: Item[]) {
  if (!halfChanged.size) return
  for (const { id, transaction } of before) {
    const half = transaction && halfChanged.get(transaction)
    if (!half) continue
    const now = items.find((one) => one.event && (one.transaction === transaction || one.id === id))
    if (!now || !halfChanged.delete(transaction)) continue
    halfChanged.set(now.event!, half)
  }
}
/** Changes that nobody saved before the app locked. They aren't written down, since the message can disappear. */
let changesLeft = 0
/** The chats are closed for now, and come back: with the passcode, or when somebody signs in again. */
const shut = () => ['locked', 'needs_password'].includes(app.get().phase)
/** Why, in the words of what is said afterwards. */
let shutBy = 'the app locked'
type Answers = { reply_to?: string | null }
type Voice = Ready & Answers
/** Those that couldn't be sent, or that were interrupted, the oldest first. Each waits until it's sent or thrown away. */
export const unsentVoices = new Store<Record<string, Voice[]>>({})
export const waitingVoice = (room: string) => unsentVoices.get()[room]?.[0] ?? null
const voicesOf = (room: string, waiting: Voice[]) => unsentVoices.set(({ [room]: _, ...others }) => (waiting.length ? { ...others, [room]: waiting } : others))
export function dropVoice(room: string, voice: Voice) {
  voicesOf(room, (unsentVoices.get()[room] ?? []).filter((one) => one !== voice))
}
const letWait = (room: string, voice: Voice) => voicesOf(room, [...(unsentVoices.get()[room] ?? []), voice])
/** Files that someone chose, and hadn't sent yet when a call or a notification took them away from it. */
/** The words under files that are just being made ready. None of them has gone out yet. */
export const captionsOnTheirWay = new Map<string, string>()
export const unsentFiles = new Map<string, { files: File[]; caption: string; original: boolean } & Answers>()
/** The message that they answer isn't there any more. Files that stand on the screen hear of it from their text box. */
export function answersNothing(room: string, event: string) {
  const voices = unsentVoices.get()[room] ?? []
  if (voices.some((one) => one.reply_to === event)) voicesOf(room, voices.map((one) => (one.reply_to === event ? { ...one, reply_to: null } : one)))
  const files = unsentFiles.get(room)
  if (files?.reply_to === event) unsentFiles.set(room, { ...files, reply_to: null })
}
/** What waited can answer a message that went away while nobody looked at its chat. */
export async function stillAnswers(room: string, event?: string | null): Promise<string | undefined> {
  if (!event) return undefined
  if (!(await isGoneFor(room, event))) return event
  answersNothing(room, event)
  say('The message that you answer isn’t here any more. What you send goes without it.')
}
/** Chats that were marked as unread on this device. Another device's mark is a new one for whoever comes back to the chat. */
export const markedHere = new Set<string>()
/** Files that are on their way to the engine. */
export const goingOut = new Set<unknown>()
/** Until the engine has it, closing the app or signing out asks first. */
export function isGoingOut<T>(work: Promise<T>) {
  goingOut.add(work)
  const over = () => void goingOut.delete(work)
  work.then(over, over)
  return work
}
/** Chats in whose text box somebody has picked files or speaks right now. */
export const inHand = new Set<unknown>()
/** Text boxes in which a message is being changed right now, and nothing of that is kept yet. */
export const changing = new Set<unknown>()
/** Files that are being written where somebody wanted them. Half a film is left otherwise. */
export const beingWritten = new Set<unknown>()
/** Files that are on their way to the server. If the app ends, they begin anew once it's open again. */
export const sending = new Store(0)
listen('files.going', ({ count }: { count: number }) => sending.set(count))
/** The system can end the page and not the app, and then the page begins anew. What it held then is gone, and nothing else says so. */
const HELD = 'nacre.held'
let heldBefore: string | null = null
try {
  heldBefore = sessionStorage.getItem(HELD)
  sessionStorage.removeItem(HELD)
} catch { /* Then nobody hears of it. */ }
export function holdsNow(what: 'call' | 'unsent' | null) {
  try {
    if (what) sessionStorage.setItem(HELD, what)
    else sessionStorage.removeItem(HELD)
  } catch { /* As above. */ }
}
/** What only this page knows, and what is gone when the app ends. */
export const wouldLose = () => inHand.size > 0 || goingOut.size > 0 || unsentFiles.size > 0 || Object.keys(unsentVoices.get()).length > 0 || changing.size > 0 || halfChanged.size > 0 || writtenLast !== null
/** They read something else by now, and would take it for that. */
export function elsewhere(room: string, what: string, error: unknown) {
  const chat = openRoom.get() === room ? undefined : rooms.get()?.find((one) => one.id === room)
  return chat ? { code: code(error), message: `${what} ${chat.direct ? 'to' : 'in'} “${chat.name}” wasn’t sent, and waits there. ${words(error)}` } : error
}
export async function sendVoice(room: string, voice: Voice, about: Answers & { disappearing?: number }) {
  // It was still being finished when the app locked, and goes with the rest.
  if (shut()) return void voicesLeft++, false
  const now = life
  dropVoice(room, voice)
  const ready = { ...voice, reply_to: about.reply_to ?? voice.reply_to }
  // A long chat that nobody looks at is closed in the engine.
  const send = run('timeline.need', { room }).then(async () => run('timeline.send_file', { room, ...about, ...ready, reply_to: await stillAnswers(room, ready.reply_to) })).then(() => true, (error) => { throw elsewhere(room, 'Your voice message', error) })
  const sent = await attempt(isGoingOut(send))
  if (!sent && life === now) letWait(room, ready)
  // The app locked at that moment, and may be open again by now.
  else if (!sent && shut()) voicesLeft++
  else if (!sent && app.get().phase === 'ready') say('A voice message wasn’t sent, because the app locked.', 'error')
  return sent
}
/** How many files the app is getting ready right now, for the next start: the app can end in the middle of that. */
const GOING = 'files-going-out'
let filesGoing = 0
export function filesGoOut(more: number) {
  filesGoing += more
  if (filesGoing > 0) localStorage.setItem(GOING, String(filesGoing))
  else localStorage.removeItem(GOING)
}
let cutShort = Number(localStorage.getItem(GOING) ?? 0)
localStorage.removeItem(GOING)
/** Files that were still going out when the app locked. How many, and nothing more: it's locked. */
let leftByLock = 0
let voicesLeft = 0
let savesLeft: string[] = []
/** What became of a new password or new keys after that page was left. Said after the lock, which takes messages off the screen. */
let passwordWords = ''
export function saidLater(words: string, locks: boolean) {
  if (!shut() && app.get().phase !== 'signed_out' && !locks) return say(words, 'error')
  passwordWords = words
}
/** Somebody tried passcodes, some time before the right one. It's said once the app is open. */
let triedWords = ''
listen('app.passcodes_tried', ({ times, since }: { times: number; since: number }) => {
  triedWords = `${times === 1 ? 'Somebody entered a wrong passcode' : `Somebody entered ${times} wrong passcodes`} here. The first was on ${exactly(since)}.`
  if (app.get().phase === 'ready') sayTried()
})
function sayTried() {
  // The app can lock itself before anybody comes, and that takes the words away. Then they're said again.
  const words = triedWords
  if (words) say(words, 'error', () => { if (triedWords === words) triedWords = '' })
}
let forwardsLeft = 0
let choosing = false
/** The app locked while somebody looked for files in the system's own window. What they choose there reaches nobody any more. */
export const leftChoosing = () => { choosing = true }
export const forwardLeft = () => void forwardsLeft++
let invitesLeft = 0
export const inviteLeft = () => void invitesLeft++
/** The files that are on their way to be saved. Once they're here they have no name: no lock stops them any more. */
export const saves = new Map<string, { name: string }>()
export const leftBehind = (count: number) => void (leftByLock += count)
let phaseBefore = app.get().phase
app.subscribe(() => {
  const { phase } = app.get()
  // They name people, and stay for some seconds.
  if (phase === 'locked' && phaseBefore !== 'locked') toasts.set([])
  if (shut()) {
    savesLeft = [...savesLeft, ...[...saves.values()].map(({ name }) => name).filter(Boolean)]
    saves.clear()
  }
  if (shut()) shutBy = phase === 'locked' ? 'the app locked' : 'the server ended your session'
  phaseBefore = phase
  if (phase === 'ready' && cutShort) {
    say(`${cutShort === 1 ? 'A file was still being prepared' : `${cutShort} files were still being prepared`} when Nacre closed. If ${cutShort === 1 ? 'it isn’t' : 'they aren’t'} in the chat, choose ${cutShort === 1 ? 'it' : 'them'} again.`, 'error', () => {})
    cutShort = 0
  }
  if (phase === 'ready' && leftByLock) say(`${leftByLock === 1 ? 'One file wasn’t' : `${leftByLock} files weren’t`} sent, because ${shutBy}. Choose ${leftByLock === 1 ? 'it' : 'them'} again.${captionsKept ? ' What you wrote with it is in the text box.' : ''}`, 'error')
  if (phase === 'ready' && voicesLeft) say(voicesLeft === 1 ? `A voice message wasn’t sent, because ${shutBy}.` : `${voicesLeft} voice messages weren’t sent, because ${shutBy}.`, 'error')
  if (phase === 'ready' && undone) say('Something you changed a moment before the app locked wasn’t done. Look at it again.', 'error')
  if (phase === 'ready' && changesLeft) say(`A message still says what it said before: ${shutBy} before your change was saved.`, 'error')
  if (phase === 'ready' && forwardsLeft) say(`${forwardsLeft === 1 ? 'A message wasn’t' : `${forwardsLeft} messages weren’t`} forwarded, because ${shutBy}.`, 'error')
  if (phase === 'ready' && invitesLeft) say(`${invitesLeft === 1 ? 'One person wasn’t' : `${invitesLeft} people weren’t`} invited, because ${shutBy}. Add them again.`, 'error')
  if (phase === 'ready' && savesLeft.length) say(savesLeft.length === 1 ? `“${savesLeft[0]}” wasn’t saved, because ${shutBy}. Save it again.` : `${savesLeft.length} files weren’t saved, because ${shutBy}. Save them again.`, 'error')
  if (phase === 'ready' && choosing) say(`Files that you chose weren’t taken over, because ${shutBy}. Choose them again.`, 'error')
  if (phase === 'ready' && passwordWords) say(passwordWords, 'error')
  if (phase === 'ready' && heldBefore) say(heldBefore === 'call' ? 'Nacre’s window had to start again, and your call ended with it.' : 'Nacre’s window had to start again. Look whether something you wrote or recorded wasn’t sent.', 'error')
  if (phase === 'ready') heldBefore = null
  if (phase !== 'ready') sending.set(0)
  if (phase === 'ready') sayTried()
  if (phase === 'ready' || phase === 'signed_out') {
    undone = leftByLock = voicesLeft = changesLeft = forwardsLeft = invitesLeft = 0
    captionsKept = false
    savesLeft = []
    passwordWords = ''
    choosing = false
  }
})
const STILL_LISTED = 'This device can still be in your list. Look under Devices on another one, and remove it there.'
/** Signing out. Without a connection the server doesn't hear of it, and the person has to know. */
/** Somebody signed out or cleared this device, so they have an account. */
export const usedBefore = new Store(false)
export async function signOut() {
  usedBefore.set(true)
  const answer = await attempt(run<{ still_listed?: boolean; asked?: boolean } | null>('account.logout'))
  if (answer?.still_listed) say(answer.asked === false ? STILL_LISTED : 'The server can’t be reached, so this device can still be in your list. Look under Devices on another one, and remove it there.', 'error')
}
/** What still waits in a chat that someone left goes along to the new one with them. An answer has nothing to answer there. */
export function waitsThere(from: string, to: string) {
  for (const voice of unsentVoices.get()[from] ?? []) letWait(to, { ...voice, reply_to: null })
  voicesOf(from, [])
  const files = unsentFiles.get(from)
  if (files && !unsentFiles.has(to)) {
    unsentFiles.set(to, { ...files, reply_to: null })
    unsentFiles.delete(from)
  }
}
/** Someone went to another chat, or answered a call, while they spoke. What they said waits in its chat. */
export async function keepVoice(room: string, voice: VoiceRecorder, reply_to?: string | null) {
  const now = life
  if (CLOSED.includes(app.get().phase) || voice.elapsed() < 1000) {
    if (shut() && voice.elapsed() >= 1000) voicesLeft++
    return void voice.cancel()
  }
  const ready = await voice.finish().catch((error) => {
    if (life === now && !CLOSED.includes(app.get().phase)) say(words(error), 'error')
    return null
  })
  // The app locked in the moment in which the recorder ended.
  if (ready && life !== now && shut()) voicesLeft++
  else if (ready && life !== now && app.get().phase === 'ready') say('A voice message wasn’t sent, because the app locked.', 'error')
  if (!ready || life !== now || gone.has(room)) return
  if (rooms.get()?.find((one) => one.id === room)?.over) return say('Your voice message isn’t sent, because nothing can be sent to this chat any more.', 'error')
  letWait(room, { ...ready, reply_to })
  // A phone ends apps that nobody looks at, and what somebody said is only kept in memory.
  const until = app.get().has_passcode ? ' until Nacre locks or is closed' : PHONE ? ' as long as Nacre is open' : ''
  say(`Your voice message isn’t sent. It waits in its chat${until}.`)
}
/** Messages the engine didn't take, as they stand at the top of their chat's text box. `number`: in which order they were sent. */
const refused = new Map<string, { number: number; words: string }[]>()
/** What the text box says with one more of them in it. */
export function putBack(room: string, one: { number: number; words: string }, now: string) {
  const before = refused.get(room) ?? []
  const top = before.map(({ words }) => words).join('\n')
  const stands = top !== '' && (now === top || now.startsWith(`${top}\n`))
  const all = [...(stands ? before : []), one].sort((a, b) => a.number - b.number)
  refused.set(room, all)
  return [...all.map(({ words }) => words), stands ? now.slice(top.length + 1) : now].filter(Boolean).join('\n')
}
export function keepDraft(room: string, text: string, wait = 600) {
  // The text box goes a moment after everything else.
  if (CLOSED.includes(app.get().phase) || gone.has(room)) return
  if (!wait) noteLeftOver(room, text)
  if (draftOf(room) === text && !saving) return
  drafts.set(room, text)
  const save = () => {
    saving = null
    saveDraft(room)
  }
  if (saving) {
    clearTimeout(saving.timer)
    // Someone went to another chat in the meantime.
    if (saving.room !== room) saveDraft(saving.room)
  }
  saving = null
  if (wait) saving = { room, timer: window.setTimeout(save, wait) }
  else save()
}

// Who leaves the page with the mouse may be about to close the window, and then the app ends at once.
if (typeof document !== 'undefined') document.documentElement.addEventListener('mouseleave', () => {
  if (!saving) return
  const { room, timer } = saving
  clearTimeout(timer)
  saving = null
  saveDraft(room)
})

let typed = 0
if (typeof addEventListener === 'function') addEventListener('input', () => void typed++, { capture: true, passive: true })
/** Ask before something that can take long on a bad line. The answer says whether the person still
 * waits for it: whoever has gone to another chat or types something isn't taken away from there. */
export function stillWaits() {
  const [at, then] = [openRoom.get(), typed]
  return () => openRoom.get() === at && typed === then
}

/** Someone taps a notification, and the app is locked or still starting. The chat opens when it can. */
let tapped: string | null = null
const canOpen = () => ['ready', 'needs_recovery'].includes(app.get().phase)
app.subscribe(() => {
  if (app.get().phase === 'signed_out') tapped = null
  const room = tapped
  if (!room || !canOpen()) return
  tapped = null
  openOnceListed(room)
})
/** Without the list nobody can say whether it's an invitation, or is there at all. */
function openOnceListed(room: string) {
  const still = stillWaits()
  const follow = () => {
    if (!rooms.get()) return false
    // It can be deleted on another device since.
    if (still() && rooms.get()!.some(({ id }) => id === room)) openOrShow(room)
    return true
  }
  if (follow()) return
  const stop = rooms.subscribe(() => { if (follow()) stop() })
}
/** The invitation that the list should show now. */
export const asked = new Store<{ room: string } | null>(null)
/** Whoever was asked to a chat finds the question in the list. There's nothing in the chat yet. */
export function openOrShow(room: string) {
  if (canOpen() && !rooms.get()) return openOnceListed(room)
  if (canOpen() && rooms.get()?.find((one) => one.id === room)?.invited) {
    // What is looked for there, and where the list stands, hides it.
    searched.set('')
    asked.set({ room })
    return openRoom.set(null)
  }
  void openChat(room)
}

export async function openChat(room: string, event: string | null = null) {
  if (!canOpen()) return void (tapped = room)
  // It's open already, and nothing else would take the mark off.
  if (openRoom.get() === room && rooms.get()?.find((one) => one.id === room)?.marked_unread) void markRead(room)
  if (chats.get()[room]) patch(room, { sure: false })
  openRoom.set(room)
  wantedEvent.set(event)
  return load(room, false)
}

/** An open chat keeps all that comes, here and in the engine. Someone who never stops writing long
 *  messages would fill the memory of everyone who has the chat open, or had it open last. */
function tooLong(items: Item[]) {
  if (items.length < 200) return false
  let letters = 0
  // Those that have disappeared are empty, and to begin anew because of them would never end.
  const now = Date.now()
  // Many days of them are too much all the same.
  return items.length > 6000 || items.filter((item) => !(item.expires_at && item.expires_at <= now)).length > 1500 || items.some((item) => (letters += item.text?.length ?? 0) > 5_000_000)
}
const shortened = new Map<string, number>()
/** Goes on with the newest messages only. The others are on the device and load as someone scrolls up.
 *  A chat that isn't on the screen is closed, and opens like any other the next time. */
export function shorten(room: string) {
  const items = chats.get()[room]?.items ?? []
  if (!tooLong(items) || items.some((item) => item.state === 'sending' || item.state === 'waiting') || performance.now() - (shortened.get(room) ?? -30_000) < 30_000) return
  shortened.set(room, performance.now())
  if (room === openRoom.get()) return void load(room, true)
  sessions.delete(room)
  chats.set(({ [room]: _, ...others }) => others)
  void run('timeline.close', { room }).catch(() => {})
}

/** Whoever comes back to a chat goes on where they stopped, so what is new is loaded before the chat
 *  shows. For very much, or when it takes long, it begins at the end. */
export const NEW_AT_MOST = 300
const NEW_WAITS = 1500
async function loadNew(room: string) {
  const { unread = 0 } = rooms.get()?.find((one) => one.id === room) ?? {}
  // Only what the number of unread messages counts. Who came, who has a new name and who is in a call
  // would make it stop too early, and then the first new message isn't found.
  const others = () => chats.get()[room]?.items.filter((item) => item.event && countsAsUnread(item) && !(item.expires_at && item.expires_at <= Date.now())).length ?? 0
  const until = Date.now() + NEW_WAITS
  if (unread > NEW_AT_MOST) return
  while (others() < unread && !chats.get()[room]?.atStart && Date.now() < until) {
    const through = await Promise.race([loadOlder(room), new Promise<false>((next) => setTimeout(() => next(false), until - Date.now()))])
    if (!through) return
  }
}

async function load(room: string, afresh: boolean) {
  const cold = !chats.get()[room]
  if (cold) patch(room, {})
  opening.set(room, (opening.get(room) ?? 0) + 1)
  const mine = life
  openedNow.add(room)
  try {
    // Changes to the new snapshot can arrive before the snapshot itself.
    if (!early.has(room)) early.set(room, [])
    const { items, draft, answers, named, session, unread } = await run<{ items: Item[]; draft: string | null; answers?: string | null; named?: Record<string, string> | null; session: number; unread: number }>('timeline.open', { room, afresh })
    // Opened twice in a row: the engine goes on with the newer one, whichever answer comes first.
    if (mine !== life || session < (sessions.get(room) ?? 0)) return
    sessions.set(room, session)
    // The list of chats can be behind the messages, on a slow device by seconds. The first new one would count as read then.
    rooms.set((all) => all && all.map((one) => (one.id === room && !one.over && one.unread < unread ? { ...one, unread } : one)))
    // Someone can be writing while a long chat starts again.
    const written = afresh ? {} : { draft: draft ?? '', answers, named }
    patch(room, { items, loading: cold, sure: true, told: unread, ...written, problem: null, refused: false, atStart: items.some((item) => item.kind === 'start') })
    if (items.filter((item) => item.event).length < 25) void loadOlder(room)
  } catch (error) {
    openedNow.delete(room)
    // What was read before stays readable.
    if (mine === life) patch(room, chats.get()[room]?.items.length ? { loading: false, sure: true } : { loading: false, sure: true, problem: words(error) })
  } finally {
    const others = opening.get(room)! - 1
    opening.set(room, others)
    if (others) return
    const missed = early.get(room) ?? []
    early.delete(room)
    missed.forEach(applyChanges)
  }
  if (!cold || mine !== life || !chats.get()[room]?.loading) return
  await loadNew(room)
  if (mine === life && chats.get()[room]) patch(room, { loading: false })
}

type Changes = { room: string; session: number; changes: Change[] }
/** The chats that were opened since the engine last said how things are. */
const openedNow = new Set<string>()
/** How often a chat is being opened at this moment. */
const opening = new Map<string, number>()
const early = new Map<string, Changes[]>()
const sessions = new Map<string, number>()

/** Says whether it got through. Whoever asks while it's loading already waits for the same answer. */
export function loadOlder(room: string): Promise<boolean> {
  const chat = chats.get()[room]
  if (!chat || chat.atStart || chat.refused) return Promise.resolve(true)
  let loading = loadingOlder.get(room)
  if (!loading) loadingOlder.set(room, (loading = getOlder(room).finally(() => loadingOlder.delete(room))))
  return loading
}
const loadingOlder = new Map<string, Promise<boolean>>()

async function getOlder(room: string) {
  const messages = () => chats.get()[room]?.items.filter((item) => item.event).length ?? 0
  const drawn = () => Boolean(chats.get()[room]?.items.some((item) => item.kind === 'start'))
  const before = messages()
  let opened = sessions.get(room)
  try {
    // A page can hold nothing that is shown, so go on until something came. Someone in the chat can
    // send very many things that nobody sees. Whoever looks at it would find it empty, with nothing
    // to scroll, so then it goes on for much longer.
    const empty = () => messages() < 15 && openRoom.get() === room
    for (let page = 0; page < 10 || (page < 1000 && empty()); page++) {
      const { at_start } = await run<{ at_start: boolean }>('timeline.older', { room, ...(wantedEvent.get() && openRoom.get() === room && { far: true }) })
      if (!chats.get()[room]) return true
      // Opened again meanwhile: the answer is about what was loaded before, and that is gone.
      if (sessions.get(room) !== opened) {
        opened = sessions.get(room)
        continue
      }
      // The answer can overtake the messages it's about, on a slow device by seconds, and some of them
      // can still be held back. The mark for the beginning comes with the last of them. Without it a
      // chat would seem to begin in the middle, and nothing would ask for the rest again.
      if (at_start) for (let waits = 0; waits < 20 && !drawn() && sessions.get(room) === opened; waits++) await new Promise((next) => setTimeout(next, 100))
      if (sessions.get(room) !== opened) continue
      if (at_start && !drawn() && page < 9) continue
      // Or the next page is asked for although this one is enough. Most of the time they're here within a moment.
      for (let waits = 0; waits < 5 && !at_start && messages() < before + 15; waits++) await new Promise((next) => setTimeout(next, 20))
      patch(room, { atStart: at_start })
      if (at_start || messages() >= before + 15) break
    }
    return true
  } catch (error) {
    // The server gives this person nothing more of it, as in a group that they aren't in any more.
    if ((error as { code?: string })?.code === 'forbidden' && sessions.get(room) === opened) return patch(room, { refused: true }), true
    // Offline. Scrolling up tries again.
    return false
  }
}

function applyChanges({ room, session, changes }: Changes) {
  const chat = chats.get()[room]
  // The engine has started this chat anew, and nobody here heard of it. It would stand still from now on.
  if (chat && session > (sessions.get(room) ?? Infinity) && !opening.get(room)) return void load(room, true)
  if (!chat || sessions.get(room) !== session) return
  const items = changed(chat.items, changes)
  // After a long time away the engine starts again with the newest messages, and the rest has to be
  // loaded once more. The mark for the beginning is gone then.
  const again = changes.some(({ op }) => op === 'reset' || op === 'truncate' || op === 'remove')
  const atStart = items.some((item) => item.kind === 'start') || (chat.atStart && !again)
  renameChanges(chat.items, items)
  patch(room, { items, atStart })
  // The one on the screen decides itself, because someone can be reading further up.
  if (room !== openRoom.get()) shorten(room)
  if (again && !atStart && items.filter((item) => item.event).length < 25) void loadOlder(room)
}

// ----------------------------------------------------------------- events

const states = inOrder()
/** Who used the app here before leaves no settings behind. */
function isSignedOut(state: AppState, before: AppState['phase']) {
  // A try to sign in that didn't work says it once more. Then the address that was typed stays.
  if (state.phase === 'signed_out' && before !== 'signed_out') ofAccount.forEach((clear) => clear(before === 'starting' || Boolean(signedOutByServer.get())))
  // Also when the sign-in was cut off, and went on by itself at the next start.
  if (state.user_id && ['signed_out', 'starting'].includes(before)) signedOutByServer.set(null)
}

/** Whether a message was deleted, or its time is over. What isn't loaded any more doesn't change on the screen. */
export const isGoneFor = (room: string, event: string) => run<boolean>('timeline.is_gone', { room, event }).catch(() => false)

let shutting = 0
/** The lock screen is there from now on, and what the engine still says until it has locked opens nothing again. It can
 * take some seconds. What isn't sent yet goes only then: if it can't lock, the app stays open. */
export function shutUntil(lock: Promise<unknown>) {
  shutting++
  app.set((now) => ({ ...now, phase: 'locked' }))
  const { order } = app.get()
  void lock.then(() => {
    shutting--
    // Somebody turned app lock off at that very moment. The lock screen would open for nobody.
    if (!shutting && app.get().order === order) void refresh()
  }, () => void shutting--)
}

/** Also an answer that was under way when the person locked the app opens nothing again. */
const isOld = (state: AppState) => !states.isNews(state.order) || (shutting > 0 && !CLOSED.includes(state.phase))
/** What a command says of the app once it's done. */
export function takeIn(state: AppState) {
  if (!isOld(state)) app.set(state)
}

listen('app.state', (state: AppState) => {
  if (isOld(state)) return
  if (state.protection?.certificate_shown === false && app.get().protection?.certificate_shown !== false) say('Your server doesn’t show your security keys to others. New contacts can’t write to you.', 'error')
  const before = app.get().phase
  app.set(state)
  // It was only for a sign-in that didn't work out, and nothing here is encrypted.
  if (state.user_id) localStorage.removeItem('server')
  if (CLOSED.includes(state.phase)) forget()
  else if (state.phase === 'ready') {
    void (rooms.get() ? ofThisAccount() : loadRooms())
    writtenIsBack()
  }
  if (state.phase === 'signed_out') absences.set([])
  isSignedOut(state, before)
})
listen('app.connection', connection.set)
/** The server's certificate doesn't fit the date of this device. With a wrong date nothing else connects either. */
export const wrongDate = new Store(false)
connection.subscribe(() => { if (connection.get() === 'online') wrongDate.set(false) })
let saidDate = false
listen('app.wrong_date', ({ connects }: { connects: boolean }) => {
  if (!connects) return wrongDate.set(true)
  if (!saidDate) say('The date or time of this device is wrong. Until you set it right, messages can disappear too early or too late.', 'error')
  saidDate = true
})
/** Something on the way to this server opens the connection, and the user hasn't said yet what then. */
export const readAlong = new Store<string | null>(null)
/** Who said no isn't asked again until the next start, or until they sign in there. */
export const refusedToday = new Set<string>()
listen('app.read_along', (server: string) => { if (!refusedToday.has(server)) readAlong.set(server) })
listen('account.absences', absences.set)
listen('account.receipts', ({ on }: { on: boolean }) => receiptsAre(on))
/** This device came later, and has asked them for a while. It comes again until somebody was there to read it. */
listen('trust.nobody_tells', () => {
  if (document.hidden || !document.hasFocus() || app.get().phase !== 'ready') return
  say('Your other devices haven’t told this one everything yet, like whom you removed or blocked. Open Nacre on one of them, in its newest version. If you have none any more, remove them in the settings, under Devices.', 'error')
  run('trust.heard_nobody_tells').catch(() => {})
})
/** One was made here that nobody has kept yet, and another device has made a newer one since. */
listen('trust.recovery_elsewhere', () => {
  // It stays on the screen: whether there's a newer one is the server's word.
  if (newRecovery.get().busy || newRecovery.get().key) return say('The server shows a newer recovery key. If another of your devices just made one, keep that one. If not, keep this one, and make a new one in the settings.', 'error')
  recoveryKept.set(true)
})

/**
 * For which sign-in that was chosen. On a device that somebody else signs in to it doesn't count for them. What the
 * page keeps isn't encrypted, so it's the device's name on the server, which says to nobody else whose app this is.
 */
const receiptsOf = kept<string | null>('read-receipts-of', null, true)
function receiptsAre(on: boolean) {
  receiptsOf.set(app.get().device_id ?? null)
  readReceipts.set(on)
  // What was read without a connection hasn't been told yet, and now it isn't for others.
  if (!on) run('timeline.hush_reads').catch(() => {})
}
export function chooseReceipts(on: boolean) {
  const before = readReceipts.get()
  receiptsAre(on)
  run('account.set_receipts', { on }).catch(async (error) => {
    // At the next start it goes by what the engine has. If it doesn't have this, nobody may think so here.
    const saved = await run<{ on: boolean | null }>('account.receipts').catch(() => null)
    if (saved?.on === on) return console.warn('The other devices don’t know yet', words(error))
    receiptsAre(before)
    say(words(error), 'error')
  })
}

/** Without a connection the engine keeps it, and the server hears of it as soon as there's one again. */
/** `upTo`: someone hasn't scrolled any further, and so many are still `left`. */
export const markRead = (room: string, upTo: { event?: string; left?: number } = {}) =>
  run('timeline.read', { room, ...upTo, quietly: !readReceipts.get() }).catch((error) => console.warn('Not marked as read', words(error)))

/** After a sleep or in another network the old connection can be dead, and nobody would notice for a while. */
const LONG = 20_000
let awake = Date.now()
let slept = { from: 0, to: 0 }
/** Milliseconds that the server's clock is ahead of this device's. It writes the times of messages. */
let ahead = 0
/** Whether a message is from the time that this device has just slept through. Nobody has seen it come. */
export const cameAsleep = (at: number) => at - ahead > slept.from && at - ahead <= slept.to && Date.now() - slept.to < 120_000
/** When the last sleep was over. */
export const lastSleep = () => slept.to
/** Told when this device wakes up, or its line comes back. */
export const awoke = new Store(0)
function wake() {
  awoke.set(Date.now())
  if (Date.now() - awake > LONG) slept = { from: awake, to: Date.now() }
  awake = Date.now()
  if (app.get().phase === 'ready') void run<{ ahead: number }>('app.wake').then((now) => void (ahead = now?.ahead ?? 0), () => {})
}
addEventListener('online', wake)
document.addEventListener('visibilitychange', () => {
  if (!document.hidden && Date.now() - awake > LONG) wake()
  // Nothing of what was deleted stays behind on the device.
  if (document.hidden && app.get().phase === 'ready') void run('app.rest').catch(() => {})
  awake = Date.now()
})
// A computer that slept shows the same page as before, only that its clock has jumped.
setInterval(() => {
  // On a computer the app goes on behind other windows. There it looks at the clock once a minute.
  if (Date.now() - awake > (document.hidden ? 5 * LONG : LONG) && !(PHONE && document.hidden)) wake()
  if (!(PHONE && document.hidden)) awake = Date.now()
}, 5000)
/** Told once for each chat and person, until the app locks or starts again. */
const told = new Set<string>()
listen('trust.unreachable', ({ room, people }: { room: string; people: string[] }) => {
  const news = people.filter((user) => !told.has(`${room} ${user}`))
  news.forEach((user) => told.add(`${room} ${user}`))
  if (news.length) say(`${news.map(shortName).join(', ')} can’t read this yet: the server didn’t hand over a key for them.`, 'error')
})
listen('timeline.not_changed', ({ room, why, message, text }: { room: string; why: string; message?: string | null; text?: string | null }) => {
  // They stood only in the change. The message shows its old words again a moment from now.
  if (message && text) keepChange(message, room, text, null)
  // By now they can be in another chat.
  const name = rooms.get()?.find((one) => one.id === room)?.name
  const there = name ? ` in ${name}` : ''
  say(why === 'left' ? `They have left this chat, so your change${there} wasn’t sent.` : why === 'refused' ? `The server didn’t take your change${there}, so the message is as it was. Your words are still there when you choose “Edit”.` : why === 'elsewhere' ? `You changed that message${there} on another device as well, later than here. That change stays, and the one from here wasn’t sent.` : `Someone has joined since that message was sent, so your change${there} wasn’t sent. Change it again if they may read it.`, 'error')
})
listen('rooms.not_sent', ({ name, waited }: { name: string; waited: number }) => say(`You deleted the chat “${name}” on another device. ${waited === 1 ? 'A message that waited here wasn’t sent' : `${waited} messages that waited here weren’t sent`}.`, 'error', () => {}))
listen('rooms.not_pictured', ({ name }: { name: string | null }) => say(`${name ? `“${name}”` : 'A group'} has its old picture again. You aren’t an admin there any more, so your new one didn’t count.`, 'error'))
listen('rooms.not_flipped', ({ name, what, on }: { name: string; what: 'pinned' | 'marked'; on: boolean }) => say(`The server didn’t take it: “${name}” is ${what === 'pinned' ? `${on ? 'not' : 'still'} pinned` : `${on ? 'not' : 'still'} marked as unread`}.`, 'error'))
listen('timeline.not_reacted', ({ room, why }: { room: string; why: string }) => {
  const name = rooms.get()?.find((one) => one.id === room)?.name
  const there = name ? ` in ${name}` : ''
  say(why === 'left' ? `They have left this chat, so your reaction${there} wasn’t sent.` : `The server didn’t take your reaction${there}.`, 'error')
})
listen('rooms.not_named', ({ name }: { name: string | null }) => say(`${name ? `The group is called “${name}” again` : 'A group has its old name again'}. You aren’t an admin there any more, so your new name didn’t count.`, 'error'))
listen('app.missed_events', () => void refresh())
/** Chats that went from this device. The text box of one goes a moment later, and keeps nothing any more. */
const gone = new Set<string>()
/** `comes`: this device has never heard of any chat, and the server hasn't answered yet. */
type List = { rooms: RoomSummary[]; order?: Order; comes?: boolean }
const lists = inOrder()
function listOf({ rooms: list, order, comes }: List) {
  if (!lists.isNews(order) || (comes && !rooms.get())) return
  const here = new Set(list.map(({ id }) => id))
  const unmarked = new Set(list.filter((room) => !room.marked_unread).map(({ id }) => id))
  for (const { id, marked_unread } of rooms.get() ?? []) {
    if (!here.has(id)) gone.add(id)
    // Read since, here or on another device. The next mark can come from there.
    if (marked_unread && unmarked.has(id)) markedHere.delete(id)
  }
  for (const id of [...gone]) {
    if (here.has(id)) gone.delete(id)
    else {
      const was = rooms.get()?.find((one) => one.id === id)
      if (was) nothingGoesThere(was)
      forgetWordsOf(id)
    }
  }
  // Those that didn't change stay the same, so that only the others are drawn again.
  const before = new Map(rooms.get()?.map((room) => [room.id, room]))
  const all = list.map((room) => {
    const was = before.get(room.id)
    return was && JSON.stringify(was) === JSON.stringify(room) ? was : room
  })
  for (const room of all) if (room.over && before.has(room.id) && !before.get(room.id)!.over) nothingGoesThere(room)
  // The server says nothing more about a chat that they're out of, so nobody would ever stop writing there.
  const talking = new Set(all.filter((room) => !room.over && !room.invited).map((room) => room.id))
  if (Object.keys(typing.get()).some((room) => !talking.has(room))) typing.set((now) => Object.fromEntries(Object.entries(now).filter(([room]) => talking.has(room))))
  const now = rooms.get()
  if (now?.length !== all.length || all.some((room, index) => room !== now[index])) rooms.set(all)
}
/** Somebody was taken out of a group, or deleted the chat on another device. What still waited there has no button any more, and the app would ask about it at each end. */
function nothingGoesThere(room: RoomSummary) {
  const voices = unsentVoices.get()[room.id]?.length ?? 0, files = unsentFiles.get(room.id)?.files.length ?? 0
  // Whoever deletes it here sees what they had begun to write.
  const begun = !leaving.has(room.id) && Boolean(draftOf(room.id).trim() || [...halfChanged.values()].some((one) => one.room === room.id))
  voicesOf(room.id, [])
  unsentFiles.delete(room.id)
  const what = [begun && 'what you had begun to write', voices && (voices === 1 ? 'a voice message' : `${voices} voice messages`), files && (files === 1 ? 'a file' : `${files} files`)].filter(Boolean).join(' and ')
  // A group goes on for the others.
  if (what) say(`${room.over ? 'You’re no longer in' : room.direct ? 'You deleted' : 'You left'} ${room.direct ? `the chat with ${room.name}` : room.name}, so this isn’t sent: ${what}.`, 'error')
}
/** What was said and written in a chat goes from the memory of this window with it. */
/** What the engine said last about the chats that were open, until the next answer is there. */
const heard = new Map<string, unknown>()
export const heardOf = (room: string, what: string) => heard.get(`${room} ${what}`)
/** Goes up with each lock and each account. An answer to a question from before is for nobody then. */
export const lifeNow = () => life
/** Each sign-in makes another one. What was chosen in one account doesn't go out from the next, but it does after a lock. */
export const deviceNow = () => app.get().device_id
export function keepHeard(room: string, what: string, answer: unknown) {
  const name = `${room} ${what}`
  heard.delete(name)
  heard.set(name, answer)
  // The lists of people can be long.
  if (heard.size > 90) heard.delete(heard.keys().next().value!)
}

function forgetWordsOf(room: string) {
  for (const name of [...heard.keys()]) if (name.startsWith(`${room} `)) heard.delete(name)
  if (saving?.room === room) {
    clearTimeout(saving.timer)
    saving = null
  }
  for (const kept of [drafts, answers, named, refused, unsentFiles, onItsWay, sessions, early]) kept.delete(room)
  voicesOf(room, [])
  halfChanged.forEach((one, item) => one.room === room && halfChanged.delete(item))
  noteLeftOver(room, '')
  if (chats.get()[room]) chats.set(({ [room]: _, ...others }) => others)
}
listen('rooms.list', listOf)
// The engine keeps only some chats open. The others open like any other the next time.
listen('timeline.closed', ({ room }: { room: string }) => {
  if (room === openRoom.get()) return
  sessions.delete(room)
  chats.set(({ [room]: _, ...others }) => others)
})
listen('timeline.changes', (changes: Changes) => {
  const waiting = early.get(changes.room)
  if (waiting) waiting.push(changes)
  else applyChanges(changes)
})
listen('media.waiting', filesAway)
listen('timeline.typing', ({ room, people }) => typing.set((all) => ({ ...all, [room]: people })))
/** Nothing tells of the end while the line is broken. */
connection.subscribe(() => { if (connection.get() === 'offline') typing.set({}) })
let asksNext: Verification | null = null
verification.subscribe(() => {
  const next = asksNext
  if (verification.get() || !next) return
  asksNext = null
  verification.set(next)
})
/** A question that nobody had answered yet was taken back a moment ago. */
let takenBack: { flow: string; at: number } | null = null
/** Comparisons that got as far as the pictures. Whoever closes their window still hears how they end. */
const begun = new Set<string>()
listen('trust.verification', (next: Verification) => {
  const now = verification.get()
  if (next.step === 'compare' || next.step === 'confirmed') begun.add(next.flow)
  const over = (one: Verification) => ['done', 'unsigned', 'cancelled'].includes(one.step)
  // A second request doesn't push away the one on the screen. But it takes its place when that one is
  // taken back: a device whose app was closed asks once more, and either can be heard of first.
  if (now && now.flow !== next.flow && !over(now)) {
    if (next.step === 'asked') asksNext = next
    else if (asksNext?.flow === next.flow) asksNext = null
    return
  }
  // What came of the last comparison stays until it was read. The next request comes after it.
  // Both asked at the same moment, and only one question stays. That it's the other one's can be heard of a little
  // later than that this one's is gone. Or somebody's app was closed, and they ask once more.
  const crossed = now?.step === 'cancelled' && takenBack?.flow === now.flow && performance.now() - takenBack.at < 5000 && now.user === next.user
  if (now && now.flow !== next.flow && next.step === 'asked' && !crossed) return void (asksNext = next)
  // Taken back before anybody saw it. If it stood here unseen, nothing could come after it, and a warning stays.
  if (next.step === 'cancelled' && next.incoming && now?.flow !== next.flow && !begun.has(next.flow)) {
    if (asksNext?.flow === next.flow) asksNext = null
    return void putAway.delete(next.flow)
  }
  if (over(next) && asksNext?.flow === next.flow) asksNext = null
  // The one that waits comes as soon as nothing stands there any more.
  if (next.step === 'cancelled' && putAway.delete(next.flow)) return now && now.flow !== next.flow ? undefined : verification.set(null)
  // After the pictures were there it's a warning, and stays until they've read it.
  if (next.step === 'cancelled' && asksNext && now?.step !== 'compare') return verification.set(null)
  // Someone pressed “Start” on another device of theirs. It goes on there, so nothing has stopped.
  if (next.step === 'cancelled' && next.elsewhere) {
    if (now?.flow !== next.flow) return
    if (now.step === 'asked') return verification.set(null)
  }
  if (next.step === 'cancelled') takenBack = now?.flow === next.flow && (now.step === 'waiting' || now.step === 'asked') ? { flow: next.flow, at: performance.now() } : null
  verification.set(next)
})
listen('trust.identities', ({ people }: { people?: string[] }) => {
  keyNews.set(people ?? [])
  identities.set((n) => n + 1)
})
// Somebody else can ring in the same chat. The first ring stays on top, or a press on it would answer the other one.
listen('calls.ringing', (ring: Ringing) => ringing.set((all) => {
  const others = all.filter((one) => one.room !== ring.room || one.from !== ring.from)
  return others.some((one) => one.room === ring.room) ? [ring, ...others] : [...others, ring]
}))
/** Stays until somebody signs in: the chats that were here are gone, and nobody asked for it on this device. */
export const signedOutByServer = kept<{ had_lock: boolean; was_deleting?: boolean; server?: string } | null>('signed-out-by-server', null)
/** Whether a window says so. It comes every minute until somebody has closed that. */
export const wentBack = new Store(false)
listen('account.went_back', () => wentBack.set(true))
listen('account.still_listed', () => say(STILL_LISTED, 'error'))
listen('account.signed_out_by_server', ({ had_lock, was_deleting }: { had_lock?: boolean; was_deleting?: boolean }) => signedOutByServer.set({ had_lock: Boolean(had_lock), was_deleting: Boolean(was_deleting), server: app.get().server }))

/** Goes up then, so that an answer to an earlier question isn't kept. */
let life = 0
/** After locking or signing out, nothing of a chat stays in memory here. */
function forget() {
  keepWrittenLast()
  notSaved.clear()
  life++
  wentBack.set(false)
  searched.set('')
  forgetNames()
  // Whoever unlocks it is reminded that there's no recovery key.
  recoveryLater.set(false)
  forgetMedia()
  if (saving) clearTimeout(saving.timer)
  saving = null
  heard.clear()
  drafts.clear()
  answers.clear()
  named.clear()
  refused.clear()
  if (shut()) for (const waiting of Object.values(unsentVoices.get())) voicesLeft += waiting.length
  unsentVoices.set({})
  if (shut()) for (const { files } of unsentFiles.values()) leftBehind(files.length)
  unsentFiles.clear()
  captionsOnTheirWay.clear()
  if (shut()) changesLeft += halfChanged.size
  halfChanged.clear()
  onItsWay.clear()
  beingSaved.clear()
  leftOver.set({})
  sessions.clear()
  early.clear()
  told.clear()
  gone.clear()
  lists.forget()
  rooms.set(null)
  chats.set({})
  openRoom.set(null)
  wantedEvent.set(null)
  typing.set({})
  asksNext = null
  verification.set(null)
  ringing.set([])
  newRecovery.set({ busy: false, key: null })
}

async function loadRooms() {
  const mine = life
  const list = await attempt(run<List>('rooms.list'))
  if (list && mine === life) listOf(list)
  if (mine === life) ofThisAccount(true)
}

/** Whose account the settings below were asked for. The list of chats can be there earlier: it comes as soon as
 *  somebody has signed in, and before they've approved the device. */
let askedFor = -1
function ofThisAccount(again = false) {
  if (askedFor === life && !again) return
  const mine = (askedFor = life)
  // What someone began to write shows in the list, also after a start or a lock.
  run<Record<string, string>>('timeline.drafts').then((kept) => mine === life && leftOver.set((all) => ({ ...kept, ...all })), () => {})
  run<Absence[]>('account.absences').then((all) => mine === life && absences.set(all), () => {})
  // Whoever switched them off here before the devices told each other means all of them.
  run<{ on: boolean | null }>('account.receipts').then(({ on }) => {
    if (mine !== life) return
    if (on !== null) return receiptsAre(on)
    const { user_id, device_id } = app.get()
    // As earlier versions wrote it.
    if (receiptsOf.get() === user_id) receiptsOf.set(device_id ?? null)
    if (receiptsOf.get() && receiptsOf.get() !== device_id) return readReceipts.set(true)
    if (!readReceipts.get()) return run('account.set_receipts', { on: false })
  }).catch(() => {})
}

/** Until the engine has heard that this page is new. It locks then, if there is a passcode. */
let newPage = true

let opensLater = 0
export async function refresh() {
  // Now, and not when the answer comes: news can show the chats before that, and someone opens one.
  openedNow.clear()
  const answer = await run<AppState>('app.start', { new_page: newPage }).catch((error) => {
    const { phase } = app.get()
    // Another desktop on this computer keeps its keys elsewhere. Everything is still here.
    if (code(error) === 'key_gone') app.set((now) => ({ ...now, phase: 'damaged', key_gone: true }))
    // The system asks for a password now, and whoever presses “Cancel” there doesn't want to be asked every
    // five seconds. A phone answers once it's unlocked.
    else if (code(error) === 'device_storage' && !PHONE && ['starting', 'closed'].includes(phase)) app.set((now) => ({ ...now, phase: 'closed', problem: words(error) }))
    // As with a disk that is full or can't be written. The logo alone would say nothing about it.
    else if (['storage', 'disk_full', 'internal', 'in_use'].includes(code(error)) && ['starting', 'closed'].includes(phase)) {
      app.set((now) => ({ ...now, phase: 'closed', problem: words(error) }))
      clearTimeout(opensLater)
      opensLater = setTimeout(() => { if (app.get().phase === 'closed') void refresh() }, 10_000)
    } else {
      say(words(error), 'error')
      // Nothing is lost: the account is still there. Perhaps the connection is back in a moment.
      if (phase === 'starting') setTimeout(() => void refresh(), 5000)
    }
    return undefined
  })
  if (!answer) return
  newPage = false
  if (!isOld(answer)) {
    const before = app.get().phase
    app.set(answer)
    isSignedOut(answer, before)
  }
  // Locked in the meantime, for example.
  const state = app.get()
  if (state.connection) connection.set(state.connection)
  if (state.user_id) {
    // Whoever starts the page again isn't in a call any more, whatever the engine remembers.
    const { inCall } = await import('./call')
    if (!inCall()) void run('calls.leave').catch(() => {})
    await loadRooms()
    // On a busy phone someone can have opened one meanwhile and be reading in it. Opened again, it
    // would start with its newest messages, and they would lose their place.
    const room = openRoom.get()
    if (room && !openedNow.has(room)) void openChat(room, wantedEvent.get())
  }
}
