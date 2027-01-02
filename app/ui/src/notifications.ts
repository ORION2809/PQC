import { useEffect, useRef } from 'react'
import { call } from './call'
import { gist } from './format'
import { missedCall } from './notes'
import { sameNames, whose, wrote } from './whose'
import { inApp } from './engine'
import { unmarked } from './names'
import { hasPassed } from './shown'
import { app, awoke, connection, followed, isGoneFor, notify, openOrShow, openRoom, recoveryKept, ringing, rooms, signedOutByServer, Store, usePart, verification } from './store'
import { APPLE_TOUCH, closeWindows, inView, isHere, isCovered, PHONE } from './system'
import type { AppState, RoomSummary } from './types'

/** Whether the system shows what this app reports. A phone only does once the person allowed it. */
export const permitted = new Store(true)

/** Whether Android shows calls. Somebody can have switched off this one kind. */
export const callsShown = new Store(true)

/** Looks again, because the person can allow it in the system's settings at any time. */
export async function askSystem() {
  if (inApp && PHONE) {
    const { invoke } = await import('@tauri-apps/api/core')
    // The page still believes what was true when the app started. Asked now, it learns it without a question to the person.
    const allowed = await invoke<boolean | null>('plugin:notification|is_permission_granted').catch(() => null)
    if (Notification.permission !== 'granted' && allowed) await Notification.requestPermission()
    // Nor does it learn that somebody has switched them off since.
    if (APPLE_TOUCH && allowed === false) return void permitted.set(false)
  }
  permitted.set('Notification' in window && Notification.permission === 'granted' && messagesShown())
  callsShown.set(window.NacreScreen?.shows?.('calls') !== false)
}

const messagesShown = () => window.NacreScreen?.shows?.('messages') !== false

export async function allowNotifications(): Promise<boolean> {
  if (!('Notification' in window)) return false
  const allowed = (await Notification.requestPermission()) === 'granted' && messagesShown()
  permitted.set(allowed)
  return allowed
}

/**
 * Android shows nothing until the person allowed it. The app asks once, when there's a chat that something
 * can come from. An iPhone lets no app work in the background, so there it's asked in the settings.
 */
function askOnce(expects = false) {
  if (!/Android/.test(navigator.userAgent) || !('Notification' in window) || localStorage.getItem('notifications-asked')) return
  // Whoever has just passed on their address waits for the first one.
  if (!notify.get().on || !(rooms.get()?.length || expects === true) || !recoveryKept.get() || !inView()) return
  localStorage.setItem('notifications-asked', 'true')
  void allowNotifications().catch(() => {})
}

/** The person gives somebody their address. */
export const passedOn = () => askOnce(true)

const unreadIn = (list: RoomSummary[]) => list.reduce((sum, room) => sum + (room.muted ? 0 : room.unread || Number(missedCall(room) !== null)), 0)

/** Shows what's new while the app runs. Nothing about it leaves the device. */
export function useNotifications(state: AppState) {
  const me = state.user_id
  useEffect(() => {
    if (!me) return
    // The list can be here before this is, and then the next one has news already.
    const known = rooms.get(), started = Date.now()
    let before = known && new Map(known.map((room) => [room.id, room]))
    if (known && PHONE && inApp) knowOlder(known)
    if (known) showUnread(unreadIn(known))
    for (const { id, at } of known ?? []) since.set(id, { at, seen: 0, told: false })
    const asking = [rooms, recoveryKept].map((store) => store.subscribe(() => askOnce()))
    askOnce()
    const passesOn = () => { if (String(getSelection()).includes(me)) askOnce(true) }
    document.addEventListener('copy', passesOn)
    asking.push(() => void document.removeEventListener('copy', passesOn))
    const stop = rooms.subscribe(() => {
      const list = rooms.get()
      if (!list) return
      if (!before && PHONE && inApp) knowOlder(list)
      // Words that were deleted, or read on another device, don't stay on the screen.
      for (const [id, one] of shown) {
        const room = list.find((room) => room.id === id)
        if (!hasPassed(one.at, room)) {
          // Something else can be the newest by now, a call for example, and the one that it shows was deleted.
          const { event } = one
          if (event && room?.preview?.event !== event) void isGoneFor(id, event).then((gone) => { if (gone && shown.get(id) === one) takeBack(id) })
          continue
        }
        // The newest was deleted, and the one before it still waits to be read.
        const ended = room?.preview?.content.kind === 'disappeared'
        // Its time was over, and what was written before it, with more time or without an end, isn't read yet.
        if (ended && one.ended && room.unread > 0) continue
        const older = room && !room.invited && room.unread > 0 && (ended || ((room.at ?? 0) < one.at && room.preview?.content.kind === 'message')) && isForNow(room, false, ended)
        // The new one takes its place.
        // On a phone it would make itself heard, also when the person has just wiped the other one away.
        if (!older || (PHONE && notify.get().show_content)) takeBack(id)
        else if (notify.get().show_content && !SYSTEM_KEEPS_THEM) show(room, me, true)
        // “New message” is still true.
        else Object.assign(one, { at: room.at ?? 0, event: room.preview?.event })
        if (ended && shown.has(id)) shown.get(id)!.ended = true
      }
      for (const [id, one] of calls) {
        const room = list.find((room) => room.id === id)
        // It counts as new a moment after it was shown, and until it was seen on any device.
        if (room?.mentions) one.counted = true
        // “A call goes on” says what isn't true any more.
        if (one.goesOn && room?.in_call) one.wasOn = true
        if (one.goesOn && one.wasOn && room && !room.in_call && !ringing.get().some((ring) => ring.room === id)) {
          endCall(id)
          if (missedCall(room)) showCall(room, 'Missed call')
          continue
        }
        // The caller can have written since, and then the last thing there isn't the call any more.
        if (((one.counted && !room?.mentions && !room?.unread) || !room) && !ringing.get().some((ring) => ring.room === id)) endCall(id)
      }
      showUnread(unreadIn(list))
      // One person’s invitations make themselves heard once, until they’re answered.
      const waiting = (user?: string) => !!user && [...before!.values()].some((room) => room.invited && room.inviter?.user_id === user)
      for (const room of list) if (since.get(room.id)?.at !== room.at) since.set(room.id, { at: room.at, seen: before ? Date.now() : 0, told: false })
      // What came after the start, and before the first list, is news too. With a clock that is far behind, nothing tells it apart.
      const isFresh = ({ invited, unread, at }: RoomSummary) => !invited && unread > 0 && (at ?? 0) > started && at! < Date.now() + 60_000
      if (!before && !(PHONE && inApp)) before = new Map(list.map((room) => [room.id, isFresh(room) ? { ...room, unread: 0, at: null } : room]))
      for (const room of before ? list : []) {
        const old = before!.get(room.id)
        // The number alone isn't enough: reading one message and getting the next can arrive as one change.
        const newer = room.unread > 0 && (room.at ?? 0) > (old?.at ?? 0) && room.preview?.content.kind === 'message' && !room.preview.content.edited
        const isNew = room.invited ? !old?.invited && !waiting(room.inviter?.user_id) && !oftenInvited(room.inviter?.user_id) : room.unread > (old?.unread ?? 0) || newer
        const { at } = shown.get(room.id) ?? {}
        // What was missed comes in parts after a break, and each makes the number higher. The newest message is the same.
        // The first news after a break come while the person looks at the list, and the numbers in it say it all.
        const words = since.get(room.id)!
        // It was announced when it couldn't be opened yet, and now it can. That's no other message.
        const known = opened.get(room.id)
        if (known !== undefined && newer && room.unread <= known) {
          opened.delete(room.id)
          const one = shown.get(room.id)
          if (one && !PHONE && !SYSTEM_KEEPS_THEM && notify.get().show_content && isForNow(room)) show(room, me, true)
          else if (one) one.at = room.at ?? 0
          continue
        }
        if (!room.unread || room.unread > (known ?? Infinity)) opened.delete(room.id)
        // A call that came while this device was out of reach, or slept. It never rang here.
        if (missedCall(room) && !(old && missedCall(old))) missedOne(room.id, me)
        const quiet = isNew && inView() && performance.now() - online < CATCHES_UP
        // Of an account that was just opened here, the older chats come after the first ones. Nothing in them is news.
        const older = !old && !room.invited && Date.now() - (room.at ?? 0) > 600_000
        if (quiet || older) words.told = !room.invited
        // What else was missed comes in parts, and makes the number higher.
        if (quiet || (words.told && !room.invited)) continue
        // More are unread, and the newest words are the old ones: there's one that can't be opened, or not yet.
        const closed = isNew && !room.invited && performance.now() - begun > BEGINS && old?.at === room.at && Math.abs(Date.now() - words.seen) > 3000
        if (closed && (at === undefined || shown.get(room.id)?.older)) lookAgain(room.id, me, room.at)
        // After a break, others that were over before they came are still counted for a moment.
        else if (isNew && !room.invited && room.preview?.content.kind === 'disappeared') lookAgain(room.id, me)
        else if (isNew && (room.invited || at !== (room.at ?? 0)) && isForNow(room)) announce(room, me)
        else if (isNew && room.preview?.own && room.unread > (old?.unread ?? 0)) lookAgain(room.id, me)
        // A correction makes no sound. A phone would make one, so there the first words stay.
        // Windows and a Mac would show a second one beside the first.
        else if (!PHONE && !SYSTEM_KEEPS_THEM && !later.has(room.id) && at !== undefined && (shown.get(room.id)?.changed ?? at) < (room.preview?.changed_at ?? 0) && room.preview?.content.edited && notify.get().show_content && isForNow(room)) show(room, me, true)
      }
      before = new Map(list.map((room) => [room.id, room]))
    })
    return () => {
      stop()
      for (const one of asking) one()
      showUnread(0)
    }
  }, [me])
  // Somebody knows the password, and nobody may look at the app for days.
  const signIns = state.sign_ins?.map((one) => one.id).join()
  const warned = useRef('')
  const isNewOne = () => signIns!.split(',').some((id) => !warned.current.split(',').includes(id))
  const warn = () => post({ id: SIGNED_IN, name: 'Nacre' } as RoomSummary, 'Somebody signed in to your account on another device.', SIGNED_IN)
  useEffect(() => {
    if (signIns) {
      if (isNewOne() && !inView()) warn()
      warned.current = signIns
    } else if (['ready', 'signed_out'].includes(state.phase)) {
      // A locked app doesn't know of them, and that says nothing.
      warned.current = ''
      if (inApp) void remove([SIGNED_IN])
    }
  }, [signIns, state.phase])
  // Somebody waits for an answer, and their request ends by itself after some minutes.
  const asks = usePart(verification, (now) => (now?.step === 'asked' && now.incoming && !now.own_device ? now.user : null))
  useEffect(() => {
    const one = asks && rooms.get()?.find((room) => room.direct && room.contact === asks)
    if (!one || inView() || state.phase !== 'ready' || oftenInvited(asks, comparesAt)) return
    return post(one, 'Wants to compare pictures with you, to check that it’s really you.', COMPARES)
  }, [asks])
  const replaced = state.phase === 'needs_approval' && state.replaced
  useEffect(() => {
    if (replaced && !inView()) post({ id: SIGNED_IN, name: 'Nacre' } as RoomSummary, 'Your security keys were replaced. Open Nacre to check.', SIGNED_IN)
  }, [replaced])
  useEffect(() => {
    // What is read on another device meanwhile doesn't get here, and the old number would stand there for days.
    if (['locked', 'needs_password'].includes(state.phase)) showUnread(0)
    // Nothing arrives any more, and whoever looks at something else wouldn't know.
    if (['signed_out', 'needs_password'].includes(state.phase)) setTimeout(() => {
      const { phase } = app.get()
      if (inView() || !(phase === 'needs_password' || (phase === 'signed_out' && signedOutByServer.get()))) return
      post({ id: SIGN_IN, name: 'Nacre' } as RoomSummary, 'Sign in again to get messages and calls.', SIGN_IN)
    }, 1500)
    if (state.phase === 'ready' && inApp) void remove([SIGN_IN])
    if (state.phase !== 'locked') waiting = void waiting?.()
    // While it's locked the page doesn't hear that it rings no longer, and the notice would stand there for good. Once it's
    // open again, what rang shows as a missed call, or not at all.
    if (state.phase === 'locked') {
      for (const [id, { until }] of calls) if (until) setTimeout(() => app.get().phase === 'locked' && calls.get(id)?.until === until && endCall(id), Math.max(600, until - Date.now()))
    } else if (state.phase === 'ready') {
      for (const [id, { until }] of [...calls]) if (until && !ringing.get().some((ring) => ring.room === id)) endCall(id)
    }
    // Whoever has the device could read there what the lock hides in the app.
    if (!['signed_out', 'needs_password'].includes(state.phase) && !(state.phase === 'locked' && notify.get().show_content)) return
    // What nobody has seen yet would be forgotten with the words: a locked app says nothing more by itself.
    // What was there already when the app was opened has been seen in the list.
    const waits = state.phase !== 'locked' ? '' : [...calls.values()].some(({ until, older }) => !until && !older) ? 'Missed call' : [...shown.values()].some(({ older }) => !older) ? 'New message' : ''
    for (const room of [...shown.keys()]) takeBack(room)
    for (const [id, { room, body, until }] of [...calls]) {
      endCall(id)
      // It still rings, and this is all that says so. But not who it is.
      if (state.phase === 'locked' && until && until > Date.now()) setTimeout(() => showCall({ ...room, name: 'Nacre' }, body, until), 300)
    }
    // Without any names it means all of them, also those from before the app was started.
    if (PHONE && inApp) void remove([])
    // Not who and not what. It goes when the app is opened.
    if (waits && !SYSTEM_KEEPS_THEM && !inView()) setTimeout(() => { if (app.get().phase === 'locked') waiting = post({ id: WAITS, name: 'Nacre' } as RoomSummary, waits, WAITS) }, 300)
    if (PHONE && state.phase === 'locked' && warned.current && !inView()) setTimeout(warn, 300)
  }, [state.phase])
}


const SIGN_IN = 'sign in'
const SIGNED_IN = 'signed in'
const WAITS = 'waits'
let waiting: (() => void) | undefined
const COMPARES = 'compare pictures'
// Who doesn't want them any more, or not with names, means those that stand there too.
let before = notify.get()
notify.subscribe(() => {
  const now = notify.get()
  const less = (before.on && !now.on) || (before.show_content && !now.show_content)
  before = now
  if (!less) return
  for (const room of [...shown.keys()]) takeBack(room)
  if (ringing.get().length) return
  for (const room of [...calls.keys()]) endCall(room)
  if (PHONE && inApp) void remove([])
})

/** Someone pressed a notification. The chat isn't to open behind the settings, or behind a call. */
function follow(room: string) {
  if ([SIGN_IN, SIGNED_IN, COMPARES].includes(room)) return
  // Another app on the phone can say that one was pressed. Nothing closes for a chat that isn't here.
  if (rooms.get()?.every(({ id }) => id !== room)) return
  closeWindows()
  call.set((now) => now && { ...now, small: true })
  // In a chat that is open already, they're taken to what is new. That is a wish of its own, and opening it takes wishes away.
  const isOpen = openRoom.get() === room
  if (isOpen) openOrShow(room)
  followed.set((n) => n + 1)
  if (!isOpen) openOrShow(room)
}

/** A call fills the screen, and says only what is written in its own chat. */
const behindCall = (room: RoomSummary) => call.get()?.small === false && call.get()!.room !== room.id
/** A message that is over already says nothing. But others can wait to be read before it. */
const isOver = (room: RoomSummary) => room.preview?.content.kind === 'blocked' || (room.preview?.content.kind === 'disappeared' && room.unread < 2)
const isForNow = (room: RoomSummary, own = false, ended = false) => !room.muted && (own || !room.preview?.own) && (ended || !isOver(room)) && !(inView() && isHere() && openRoom.get() === room.id && !isCovered() && !behindCall(room))

/** How long a chat that was just heard keeps still. After that the newest message speaks for all that came meanwhile. */
const PAUSE = 4000
const heard = new Map<string, number>()
const later = new Set<string>()

/** The last words that could be opened, in a chat with a newer message that can't be. They aren't the news. */
const closedAfter = new Map<string, number | null | undefined>()
/** Since when each chat's newest words are the ones that they are. */
const since = new Map<string, { at?: number | null; seen: number; told: boolean }>()

/** After a break it takes a moment until everything is here that came meanwhile. */
const CATCHES_UP = 4000
/** Not by the clock, which can be set back. */
let online = -Infinity
const back = () => { online = performance.now() }
connection.subscribe(() => { if (connection.get() === 'online') back() })
awoke.subscribe(back)
/** When the person signed in here. What is counted in the first minutes was there before. */
let begun = -Infinity
const BEGINS = 180_000
let signsIn = false
let phase = app.get().phase
app.subscribe(() => {
  const now = app.get().phase
  if (now === 'signed_out') signsIn = true
  if (now === 'ready' && signsIn) [begun, signsIn] = [performance.now(), false]
  if (now === 'ready' && phase !== now) back()
  phase = now
})

/** Chats in which a message was announced that couldn't be opened yet, and how many were unread then. */
const opened = new Map<string, number>()

/** What rang here says so itself, when it's over. And an answer on another device can come a moment later. */
function missedOne(id: string, me: string) {
  setTimeout(() => {
    const now = rooms.get()?.find((one) => one.id === id)
    if (!now || !missedCall(now) || app.get().user_id !== me || (calls.has(id) && !calls.get(id)!.older) || ringing.get().some((ring) => ring.room === id)) return
    showCall(now, 'Missed call')
  }, 3000)
}

/** Something new came, and the list still shows this person's own words: they have one there that couldn't be sent.
 *  Mostly the new words are in the list a moment later. */
function lookAgain(id: string, me: string, closed?: number | null) {
  setTimeout(() => {
    const now = rooms.get()?.find((one) => one.id === id)
    if (closed !== undefined) closedAfter.set(id, closed)
    if (now && now.unread > 0 && app.get().user_id === me && isForNow(now, true) && (shown.get(id)?.older || shown.get(id)?.at !== (now.at ?? 0))) {
      if (closed !== undefined) opened.set(id, now.unread)
      announce(now, me)
    }
  }, 1200)
}

/** When each person's invitations made themselves heard. Whoever takes one back and sends it again could do that all day. */
const invitedAt = new Map<string, number[]>()
const comparesAt = new Map<string, number[]>()
function oftenInvited(user = '', times = invitedAt) {
  const at = (times.get(user) ?? []).filter((one) => Date.now() - one < 6 * 3_600_000)
  const often = at.length >= 3
  if (!often) at.push(Date.now())
  times.set(user, at)
  return often
}

/** Whoever writes five short messages, or a device that is back after a day, makes one or two sounds and not fifty. */
function announce(room: RoomSummary, me: string) {
  const wait = (heard.get(room.id) ?? -PAUSE) + PAUSE - performance.now()
  if (wait <= 0 || wait > PAUSE) {
    heard.set(room.id, performance.now())
    return show(room, me)
  }
  if (later.has(room.id)) return
  later.add(room.id)
  setTimeout(() => {
    later.delete(room.id)
    const now = rooms.get()?.find((one) => one.id === room.id)
    if (now && (now.unread > 0 || now.invited) && app.get().user_id === me && isForNow(now) && shown.get(now.id)?.at !== (now.at ?? 0)) announce(now, me)
  }, wait + 10)
}

function show(room: RoomSummary, me: string, quiet = false) {
  // The engine can take some seconds to lock, and until then messages still come.
  if (app.get().phase === 'locked') return
  const { show_content } = notify.get()
  const body = room.invited
    ? 'New invitation'
    : show_content && !room.preview?.own && !(closedAfter.has(room.id) && closedAfter.get(room.id) === room.at)
      // A call can have come after the message. It rings for itself, and nobody would know that somebody wrote.
      && !['call', 'disappeared'].includes(room.preview?.content.kind ?? '')
      ? `${room.preview?.content.kind === 'message' ? wrote(room, room.preview, false, room.preview.content.text) : ''}${gist(room.preview?.content, me, room.preview?.sender, room.preview?.name)}`
      : 'New message'
  const close = post(room, body, room.id, quiet)
  if (close) shown.set(room.id, { at: room.at ?? 0, changed: room.preview?.changed_at, event: room.preview?.event, close })
}

/** The last notification of each chat, and when what it says was written. */
const shown = new Map<string, { at: number; changed?: number; event?: string; older?: boolean; /** It says that there's something, and not what. */ ended?: boolean; close: () => void }>()

function takeBack(room: string) {
  shown.get(room)!.close()
  shown.delete(room)
}

/** What the service shows, and that the app was closed, see CallService.kt. */
const OF_THE_SERVICE = [1, 2]
/** What the app showed before it was closed still stands there on a phone. It goes like the others, once it's read or taken back. */
function knowOlder(list: RoomSummary[]) {
  const passed = list.filter((room) => !shown.has(room.id) && hasPassed(0, room)).map((room) => room.id)
  if (passed.length) void remove(passed)
  // What says “Missed call” there goes with it, as soon as that was seen on any device.
  const seen = list.filter((room) => !calls.has(room.id) && !room.mentions && !room.unread && !ringing.get().some((ring) => ring.room === room.id))
  if (seen.length) void remove(seen.map((room) => `call ${room.id}`))
  for (const room of list) if (!calls.has(room.id) && (room.mentions || room.unread)) calls.set(room.id, { close: () => {}, counted: true, room, body: 'Missed call', older: true })
  // Nothing in the list tells of a chat that went meanwhile. What its notification says would stand there for weeks.
  if (/Android/.test(navigator.userAgent)) void import('@tauri-apps/api/core').then(async ({ invoke }) => {
    const stay = new Set([...OF_THE_SERVICE, number(SIGNED_IN), ...list.flatMap(({ id }) => [number(id), number(`call ${id}`)])])
    const there = await invoke<{ id: number }[]>('plugin:notification|get_active')
    const notifications = there.filter(({ id }) => !stay.has(id)).map(({ id }) => ({ id }))
    if (notifications.length) await invoke('plugin:notification|remove_active', { notifications })
  }).catch(() => {})
  for (const { id, at } of list) if (!shown.has(id) && !passed.includes(id)) shown.set(id, { at: at ?? 0, older: true, close: () => void remove([id]) })
}

/** Windows and Macs keep theirs until the person takes them away. */
async function remove(tags: string[]) {
  const notifications = tags.map((tag) => ({ id: number(tag) }))
  await import('@tauri-apps/api/core').then(({ invoke }) => invoke('plugin:notification|remove_active', { notifications })).catch(() => {})
}

/** Someone calls, or called and nobody answered. */
/** Says whether anybody can see it. */
/** `until`: it rings, and how long that can go on. */
export function showCall(room: RoomSummary, body: string, until?: number): boolean {
  if (inView()) return true
  if (room.muted) return false
  // Turned off in Android's settings: it would ring, and nothing would say why.
  if (window.NacreScreen?.shows?.('calls') === false) return false
  const close = post(room, body, `call ${room.id}`, false, Boolean(until))
  // It can be counted already, and the next thing that is heard of it is that it was read elsewhere.
  if (close) calls.set(room.id, { close, counted: Boolean(room.mentions), room, body, goesOn: body === GOES_ON, wasOn: room.in_call, until })
  return Boolean(close)
}
const calls = new Map<string, { close: () => void; counted: boolean; room: RoomSummary; body: string; older?: boolean; goesOn?: boolean; wasOn?: boolean; until?: number }>()
export const GOES_ON = 'A call goes on. You can still join it.'

/** Someone answered or declined, here or on another device. Then nothing rings any more. */
export function endCall(room: string) {
  // An app that started again doesn't know what it showed before.
  if (inApp) void remove([`call ${room}`])
  else calls.get(room)?.close()
  calls.delete(room)
}

let unreadShown = -1
/** Beside the name of the app in the taskbar too, for whoever doesn't see the window. */
function showUnread(count: number) {
  document.title = count ? `(${count}) Nacre` : 'Nacre'
  if (!inApp || PHONE || count === unreadShown) return
  unreadShown = count
  void import('@tauri-apps/api/core').then(({ invoke }) => invoke('show_unread', { count })).catch(() => {})
}

/** Shows it, and gives back what takes it away again. */
function post(room: RoomSummary, body: string, tag: string, quiet = false, stays = false): (() => void) | undefined {
  const { on, show_content } = notify.get()
  if (!on || !('Notification' in window) || Notification.permission !== 'granted') return
  // Somebody can take the name of a person or a group that's in the list already.
  const twin = show_content && sameNames(rooms.get() ?? []).has(room.contact ?? room.id)
  // Nobody has said yes to whoever invites, so their name alone says nothing.
  const from = room.invited ? room.inviter?.user_id : twin ? whose(room) : undefined
  const title = !show_content ? 'Nacre' : from ? `${room.name} (${from})` : room.name
  // Without a name for the sound, Windows and a Mac show it in silence.
  // On Linux it's the name of a sound that most desktops have.
  const sound = !quiet && inApp && !PHONE && LINUX ? { sound: 'message-new-instant' } : !quiet && inApp && !PHONE && { sound: /Windows/.test(navigator.userAgent) ? 'Default' : 'NSUserNotificationDefaultSoundName' }
  const words = { body: LINUX ? unmarked(body) : body, ...(PHONE && !APPLE_TOUCH && { largeBody: body }), tag, silent: quiet, ...sound }
  if (!inApp) {
    const note = new Notification(title, { ...words, icon: './icon.svg' })
    note.onclick = () => {
      window.focus()
      follow(room.id)
      note.close()
    }
    return () => note.close()
  }
  // The system knows it by a number, and gives the chat back when someone presses it. A phone wants a drawing of one color.
  const phone = PHONE && { icon: 'ic_stat_nacre', ...(APPLE_TOUCH && { sound: 'default' }), ...(sorted && { channelId: tag === room.id ? 'messages' : 'calls' }) }
  // While it rings, it can't be wiped away: nothing would be left there to end it with.
  const show = () => void new Notification(title, { ...words, id: number(tag), extra: { room: room.id }, ...phone, ...(PHONE && stays && { ongoing: true }) } as NotificationOptions)
  // On Linux the older one of the same chat would stay next to it.
  if (LINUX) void remove([tag]).then(show)
  else show()
  return () => void remove([tag])
}

/** Many desktops on Linux read the text of a notification as a little page, with links and pictures. */
const LINUX = inApp && !PHONE && navigator.userAgent.includes('Linux')
/** Nothing takes a notification back on Windows and a Mac. */
export const SYSTEM_KEEPS_THEM = inApp && !PHONE && !LINUX

/** The same number for the same words, so that a newer notification takes the place of an older one. */
const number = (text: string) => [...text].reduce((sum, letter) => (Math.imul(sum, 31) + letter.codePointAt(0)!) | 0, 7)

/** Android knows the two kinds below. It shows nothing of a kind that it doesn't know. */
let sorted = false
if (inApp && /Android/.test(navigator.userAgent)) {
  // Without a kind of its own, a notification only waits in the list up there, and someone who looks at
  // another app never sees that it rings. The person can change each of them in Android's settings.
  void import('@tauri-apps/api/core').then(async ({ invoke }) => {
    for (const [id, name] of [['messages', 'Messages'], ['calls', 'Calls']]) {
      await invoke('plugin:notification|create_channel', { id, name, importance: 4, vibration: true, lights: true })
    }
    sorted = true
  }).catch(() => {})
}

const pressed = new Set<string>()
const MAC = /Macintosh/.test(navigator.userAgent) && navigator.maxTouchPoints < 2
if (inApp) {
  void import('@tauri-apps/api/core').then(({ addPluginListener }) => {
    // See the shell's lib.rs for why not on a Mac.
    if (!MAC) void addPluginListener('notification', 'actionPerformed', ({ notification, press }: { notification?: { extra?: { room?: string } }; press?: string }) => {
      // An iPhone says it more than once when the press started the app.
      if (press && pressed.has(press)) return
      if (press) pressed.add(press)
      if (notification?.extra?.room) follow(notification.extra.room)
    })
    // It started the app, and nobody listened yet.
    const first = window.NacreScreen?.pressed?.()
    if (first) follow(first)
    // What was read needs no notification any more.
    const seen = () => {
      const room = openRoom.get()
      if (!room || !inView()) return
      void remove([room, `call ${room}`])
    }
    openRoom.subscribe(seen)
    document.addEventListener('visibilitychange', seen)
    document.addEventListener('visibilitychange', () => void (inView() && askSystem()))
  })
}
