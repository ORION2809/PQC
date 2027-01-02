import { Archive, ArchiveRestore, BellOff, Bell, Check, Mail, MailOpen, Phone, Pin, PinOff, Search, Settings2, SquarePen, X } from 'lucide-react'
import { type KeyboardEvent, memo, useCallback, useDeferredValue, useEffect, useMemo, useRef, useState } from 'react'
import { Avatar, Button, composing, Confirm, Dots, Empty, IconButton, Mark, Menu, spot, useEarly, useHold } from '../parts/basics'
import { copy } from '../parts/Message'
import { Offline } from '../parts/Offline'
import { listen, run } from '../engine'
import { gist, isAt, OVER, shortName, when } from '../format'
import { around, direction, isCalled } from '../names'
import { missedCall } from '../notes'
import { passedOn } from '../notifications'
import { searched, app, asked, attempt, connection, followed, leftOver, markedHere, ofAccount, openChat, openRoom, readReceipts, rooms, stillWaits, today, typing, useOne, useStore } from '../store'
import type { Content, RoomSummary } from '../types'
import { sameNames, whose, wrote } from '../whose'
import type { Sheet } from './Home'

type Filter = 'all' | 'unread' | 'groups' | 'archived'
type Found = { room: string; room_name: string; event: string; sender: string; name?: string | null; twin?: boolean; at: number; expires_at?: number | null; content: Content }

/** What a message that was found says, with the word that was looked for in it. Once is enough: the list is drawn anew with
 *  each message that comes, and two hundred long ones take a while. */
const hits = new WeakMap<Content, { wanted: string; says: string }>()
function hit(content: Content, wanted: string, me: string | undefined) {
  const known = hits.get(content)
  if (known?.wanted === wanted) return known.says
  const says = find(content, wanted, me)
  hits.set(content, { wanted, says })
  return says
}

/** It can stand in the name of a file. */
function find(content: Content, wanted: string, me: string | undefined) {
  const { text } = content, name = content.kind === 'message' && content.type !== 'text' ? content.file?.name : undefined
  if (name && isCalled(wanted, name) && !isCalled(wanted, text)) return name
  return gist(text ? { ...content, text: around(text, wanted) } : content, me)
}

export function ChatList({ onSheet }: { onSheet: (sheet: Sheet) => void }) {
  const list = useStore(rooms)
  const online = useStore(connection)
  
  const state = useStore(app)
  useStore(today)
  const [filter, setFilter] = useState<Filter>('all')
  // Not only here: the whole screen can be made anew while the words stand in the field.
  const query = useStore(searched)
  const setQuery = searched.set
  const [menu, setMenu] = useState<{ room: RoomSummary; x: number; y: number } | null>(null)
  const openMenu = useCallback((room: RoomSummary, x: number, y: number) => setMenu({ room, x, y }), [])
  // A chat that somebody asked for from elsewhere opens, and this is the menu of another one.
  useEffect(() => followed.subscribe(() => setMenu(null)), [])
  const open = useStore(openRoom)
  const wanted = useDeferredValue(query.trim().toLowerCase())
  const { found, more, coming, behind, failed, short, slow } = useSearch(wanted)

  const invitation = useStore(asked)
  const allInvites = list?.filter((room) => room.invited) ?? []
  // Nobody can fill the whole list. The next ones come up as these are answered.
  const by = new Map<string | undefined, number>()
  const invites = allInvites.filter(({ id, inviter }) => by.set(inviter?.user_id, (by.get(inviter?.user_id) ?? 0) + 1).get(inviter?.user_id)! <= 3 || id === invitation?.room)
  useEffect(() => {
    if (list) for (const [id, one] of declined) one.went ||= !list.some((room) => room.id === id && room.invited)
  }, [list])
  // Somebody pressed what says that they were invited. It can stand out of sight.
  const shownOnce = useRef<unknown>(null)
  useEffect(() => {
    if (!invitation || query || shownOnce.current === invitation) return
    const row = [...pane.current?.querySelectorAll<HTMLElement>('[data-invitation]') ?? []].find((one) => one.dataset.invitation === invitation.room)
    if (!row) return
    row.scrollIntoView({ block: 'nearest' })
    shownOnce.current = invitation
  }, [invitation, query, wanted, list])
  const [blocking, setBlocking] = useState<{ user_id: string; name?: string } | null>(null)
  const hidden = list?.filter((room) => room.archived && !room.muted && isUnread(room)).length ?? 0
  const isWanted = ({ name, contact, inviter }: RoomSummary) =>
    [name, inviter?.name].some((one) => one && isCalled(wanted, one)) || [contact, inviter?.user_id].some((one) => one && isAt(wanted, one))
  /** What “Unread” showed last. */
  const stood = useRef(new Set<string>())
  const shown = useMemo(() => {
    const all = (list ?? []).filter((room) => !room.invited)
    const matching = wanted
      ? all.filter(isWanted)
      : all.filter((room) => {
          if (filter === 'archived') return room.archived
          if (room.archived) return false
          // Whoever opens one reads it. It stays until they go on, so that nothing moves under their finger.
          if (filter === 'unread') return isUnread(room) || (room.id === open && stood.current.has(room.id))
          return filter === 'groups' ? !room.direct : true
        })
    return matching.sort((a, b) => Number(b.pinned) - Number(a.pinned))
  }, [list, filter, wanted, open])
  useEffect(() => { stood.current = new Set(filter === 'unread' && !wanted ? shown.map((room) => room.id) : []) }, [shown])

  // On a busy device the list follows a moment after the typing. A chat that is about to leave it
  // would take the focus along, or the wrong one would open. Messages take longer than chats.
  const upToDate = wanted === query.trim().toLowerCase() && (shown.length > 0 || found !== null)
  const matching = allInvites.filter(isWanted).length
  const counted = (many: number, one: string) => `${many} ${one}${many === 1 ? '' : 's'}`
  const hits = shown.length + (found?.length ?? 0) + matching
    ? [...(matching ? [counted(matching, 'invitation')] : []), counted(shown.length, 'chat'), ...(short ? [] : [counted(found?.length ?? 0, 'message')])].join(', ')
    : failed ? 'The search doesn’t work right now' : short ? 'No chat has that in its name. Type one more letter, and the messages are searched too' : behind || coming ? 'Nothing found yet' : 'Nothing found'
  const goal = useRef<'focus' | 'click' | null>(null)
  const pane = useRef<HTMLElement>(null)
  const toFirst = (what: 'focus' | 'click' | null = goal.current) => {
    goal.current = upToDate ? null : what
    const row = upToDate && what ? pane.current?.querySelector<HTMLElement>('.chat-row') : null
    // Out of the search field, or the text box of the chat would leave the keyboard there.
    row?.focus()
    if (what === 'click') row?.click()
  }
  useEffect(() => toFirst(), [upToDate])
  // A row that was archived or deleted, or an invitation that was declined, goes with the keyboard's place in it.
  const had = useRef<{ one: HTMLElement; at: number } | null>(null)
  useEffect(() => {
    if (!had.current || had.current.one.isConnected) return
    const { at } = had.current
    had.current = null
    if (document.activeElement && document.activeElement !== document.body) return
    const rows = rowsOf(pane.current)
    ;(rows[Math.min(Math.max(0, at), rows.length - 1)] ?? pane.current?.querySelector('input'))?.focus({ preventScroll: true })
  })

  const same = useMemo(() => sameNames(list ?? []), [list])
  const names = useMemo(() => new Map((list ?? []).map((room) => [room.id, room])), [list])

  return (
    <section ref={pane} className="chat-list" aria-label="Chats" role={open ? 'complementary' : 'main'} onKeyDown={(event) => {
      // From a result back to the search field, and out of the search.
      if (event.key !== 'Escape' || !query || menu || blocking || composing(event)) return
      goal.current = null
      setQuery('')
      event.currentTarget.querySelector<HTMLElement>('input[type=search]')?.focus()
    }}>
      <header>
        <button type="button" className="me" onClick={() => onSheet('settings')} aria-label="Chats, open settings">
          <Mark size={30} />
          <h1>Chats</h1>
        </button>
        <IconButton icon={Settings2} label="Settings" onClick={() => onSheet('settings')} />
        <IconButton icon={SquarePen} label="New chat" look="accent" onClick={() => onSheet('new')} />
      </header>
      <div className="search">
        <Search size={17} aria-hidden />
        <input type="search" dir="auto" placeholder="Search chats and messages" aria-label="Search chats and messages" value={query} onBlur={() => (goal.current = null)} onChange={(event) => { goal.current = null; setQuery(event.target.value) }} onKeyDown={(event) => {
          if (composing(event) || (event.key !== 'ArrowDown' && (event.key !== 'Enter' || !query.trim()))) return
          event.preventDefault()
          // On a phone, Enter only puts the keyboard away.
          if (event.key === 'Enter' && matchMedia('(pointer: coarse)').matches) return event.currentTarget.blur()
          toFirst(event.key === 'Enter' ? 'click' : 'focus')
        }} />
        {query && <IconButton icon={X} label="Clear search" size={16} onClick={(event) => { goal.current = null; setQuery(''); event.currentTarget.parentElement?.querySelector('input')?.focus() }} />}
      </div>
      {!wanted && (
        <div className="chips" role="tablist" aria-label="Which chats">
          {(['all', 'unread', 'groups', 'archived'] as const).map((one) => (
            <button key={one} type="button" role="tab" aria-selected={filter === one} className="chip" onClick={() => setFilter(one)}>
              {{ all: 'All', unread: 'Unread', groups: 'Groups', archived: 'Archived' }[one]}
              {one === 'archived' && hidden > 0 && <span className="badge" aria-label={`${hidden} unread`}>{hidden}</span>}
            </button>
          ))}
        </div>
      )}
      {online === 'offline' && (
        <Offline />
      )}
      <span className="unseen" role="status">{wanted && upToDate && found ? hits : ''}</span>
      <div className="list-scroll" onKeyDown={moveInList} onFocus={(event) => { had.current = { one: event.target, at: rowsOf(pane.current).indexOf(event.target) } }}>
        {(wanted ? allInvites.filter(isWanted) : invites).map((room) => <Invite key={`${room.id} ${room.inviter?.user_id}`} room={room} onDecline={() => {
          const { user_id, name } = room.inviter ?? {}
          if (!user_id) return
          // Another try with the same one doesn't count, but one that went and came back does.
          const before = [...declined].some(([id, one]) => one.user === user_id && (id !== room.id || one.went))
          if (before || by.get(user_id)! > 1) setBlocking({ user_id, name })
          declined.set(room.id, { user: user_id, went: declined.get(room.id)?.went ?? false })
        }} />)}
        {blocking && (
          <Confirm title={`Block ${blocking.name ?? shortName(blocking.user_id)}?`} action="Block" danger onDone={async (yes) => {
            if (yes) await attempt(run('people.block', { user: blocking.user_id, on: true }))
            setBlocking(null)
          }}>
            <p>{blocking.user_id} invited you more than once. After you block them, you won’t see messages or invitations from them, they can’t call you, and the invitations that are still here go away.</p>
            <p>They aren’t told that you blocked them. You can unblock them in Settings. What they write until then doesn’t come later.</p>
          </Confirm>
        )}
        {list === null ? (
          <Skeleton />
        ) : (
          <ul>
            {shown.map((room, index) => (
              <ChatRow key={room.id} room={room} twin={same.has(room.contact ?? room.id)} me={state.user_id!} index={Math.min(index, 12)} onMenu={openMenu} />
            ))}
          </ul>
        )}
        {wanted && slow && !found && <p className="note">Searching your messages…</p>}
        {wanted && failed && (shown.length > 0 || Boolean(found?.length)) && <p className="note">Not all your messages can be searched right now. It’s tried again in a moment.</p>}
        {wanted && found && found.length > 0 && (
          <>
            <h2 className="list-heading">Messages</h2>
            <ul>
              {found.map((message) => (
                <li key={`${message.room} ${message.event}`}>
                  <button type="button" className="chat-row" onClick={() => openChat(message.room, message.event)}>
                    <Avatar name={message.room_name} seed={names.get(message.room)?.contact ?? message.room} url={names.get(message.room)?.avatar} />
                    <span className="chat-main">
                      <span className="chat-top"><b>{message.room_name}</b>{same.has(names.get(message.room)?.contact ?? message.room) && <small className="address">{whose(names.get(message.room))}</small>}<time>{when(message.at)}</time></span>
                      <span className="chat-bottom"><span className="preview" dir={direction(message.content.text)}>{wrote(names.get(message.room), message, message.sender === state.user_id, message.content.text)}{hit(message.content, wanted, state.user_id)}</span></span>
                    </span>
                  </button>
                </li>
              ))}
            </ul>
            {more && <p className="note">These are the newest ones. Add a word to find older ones.</p>}
          </>
        )}
        {list && !shown.length && !(wanted ? allInvites.some(isWanted) : invites.length) && found?.length === 0 && (
          <Nothing filter={filter} archived={Boolean(list?.some((room) => room.archived))} groups={Boolean(list?.some((room) => room.archived && !room.direct))} searching={Boolean(wanted)} short={short} coming={coming} behind={behind} failed={failed} onNew={() => onSheet('new')} />
        )}
      </div>
      {menu && <RoomMenu {...menu} onClose={() => setMenu(null)} />}
    </section>
  )
}

const MONTH = 30 * 86_400_000
/** Somebody wrote their name with an @. A message can be changed to that after it was read. */
const isNamed = (room: RoomSummary) => !room.direct && !room.muted && (room.mentions ?? 0) > Number(room.missed ?? false)
const isUnread = (room: RoomSummary) => room.unread > 0 || room.marked_unread || isNamed(room) || missedCall(room) !== null

/** `null` as long as nobody knows. Then nobody can say that nothing was found. */
function useSearch(query: string): { found: Found[] | null; more: boolean; coming: boolean; behind: boolean; failed: boolean; short: boolean; slow: boolean } {
  const [answer, setAnswer] = useState<{ query: string; results: Found[]; more?: boolean; coming?: boolean; behind?: boolean; failed?: boolean }>({ query: '', results: [] })
  const [tick, again] = useState(0)
  const list = useStore(rooms)
  /** The newest words, when the engine may be asked for them next (not by the clock, which can be set), and whether it's still looking. */
  const words = useRef({ query, due: 0, busy: false, again: false, tries: 0 })
  // On a narrow screen an open chat covers the list, and nobody sees what is found.
  const opened = useStore(openRoom)
  const covered = opened !== null && (!list || list.some(({ id }) => id === opened)) && matchMedia('(max-width: 760px)').matches
  if (words.current.query !== query) words.current = { query, due: 0, busy: false, again: false, tries: 0 }
  const [round, nextRound] = useState(0)
  // One letter finds everything, but one Chinese character is a word, and so is an emoji.
  // Signs aren't in the index, so “c++” is one letter, and would find each word that begins with it.
  const letters = query.replace(/(?![\p{Extended_Pictographic}\p{Regional_Indicator}])[\p{P}\p{S}]/gu, '').trim()
  const short = letters.length < 2 && letters < '\u0900'
  // What is deleted or changed further up, and what still comes from the server, changes nothing in the list of chats.
  const [news, setNews] = useState(0)
  useEffect(() => {
    if (short || covered) return
    const stop = [listen('search.news', () => setNews((n) => n + 1)), listen('people.blocked', () => setNews((n) => n + 1))]
    return () => stop.forEach((one) => one())
  }, [short, covered])
  useEffect(() => {
    if (short || covered) return
    const mine = words.current
    // One after the other: with many chats on a slow phone a search takes longer than the next message.
    if (mine.busy) return void (mine.again = true)
    mine.due ||= performance.now() + 220
    // Messages come, are changed and deleted while the words still stand in the field.
    const wait = setTimeout(async () => {
      mine.busy = true
      const found = await run<{ results: Found[]; more?: boolean; behind?: boolean; coming?: boolean; failed?: boolean }>('timeline.search', { query, typed: true }).catch(() => null)
      mine.busy = false
      // Not at each message: whoever leaves a word standing in the field would keep the device at work.
      mine.due = performance.now() + 5000
      if (words.current !== mine) return
      // The newest messages aren't in the index yet, or after an update many. “Nothing found” would be wrong.
      if (found?.behind) {
        // After an update all messages are looked through once more, and in a large account that takes its time.
        const soon = ++mine.tries < 20
        if (soon) mine.due = performance.now() + 1500
        nextRound((n) => n + 1)
        if (soon && !found.results.length) return void (mine.again = false)
      }
      setAnswer((before) => (found ? { query, ...found } : { ...(before.query === query ? before : { query, results: [] }), failed: true }))
      if (!found) mine.due = performance.now() + 5000
      if (mine.again || !found) nextRound((n) => n + 1)
      mine.again = false
    }, Math.max(0, mine.due - performance.now()))
    return () => clearTimeout(wait)
  }, [query, short || covered ? null : list, round, covered, news])
  // Those that disappear go at their time, also when nothing else happens.
  const now = Date.now()
  // And those of a chat that was deleted go with it.
  const here = useMemo(() => new Set(list?.map(({ id }) => id)), [list])
  const results = useMemo(() => answer.results.filter(({ room, expires_at }) => here.has(room) && (!expires_at || expires_at > now)), [answer, tick, here])
  const next = Math.min(...results.map(({ expires_at }) => expires_at || Infinity))
  useEffect(() => {
    if (next === Infinity) return
    const wait = setTimeout(() => again((n) => n + 1), Math.min(next - Date.now() + 50, 2 ** 31 - 1))
    return () => clearTimeout(wait)
  }, [next, tick])
  const open = !short && answer.query !== query
  const [slow, setSlow] = useState(false)
  useEffect(() => {
    setSlow(false)
    if (!open) return
    const wait = setTimeout(() => setSlow(true), 1000)
    return () => clearTimeout(wait)
  }, [query, open])
  return useMemo(() => ({ short, slow, found: short ? [] : answer.query === query ? results : null, more: Boolean(!short && answer.more), coming: Boolean(!short && answer.coming), behind: Boolean(!short && answer.behind), failed: Boolean(!short && answer.query === query && answer.failed) }), [query, answer, results, slow])
}

const rowsOf = (pane: HTMLElement | null) => [...(pane?.querySelectorAll<HTMLElement>('.list-scroll .chat-row') ?? [])]

function moveInList(event: KeyboardEvent<HTMLElement>) {
  // From the chats it goes on into the messages that were found. What else stands there has keys of its own.
  const all = [...event.currentTarget.querySelectorAll<HTMLElement>('.chat-row')], from = all.indexOf(document.activeElement as HTMLElement)
  if (from < 0) return
  // Not every keyboard has a key for the menu, and pinning, muting and archiving stand only there.
  if (event.key === 'F10' && event.shiftKey) {
    event.preventDefault()
    const { left, bottom } = (document.activeElement ?? event.currentTarget).getBoundingClientRect()
    return void document.activeElement?.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: left + 40, clientY: bottom - 10 }))
  }
  if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return
  if (event.altKey) return
  const next = all[from + (event.key === 'ArrowDown' ? 1 : -1)]
  if (next) {
    event.preventDefault()
    next.focus()
  }
}

const ChatRow = memo(function ChatRow({ room, twin, me, index, onMenu }: { room: RoomSummary; twin: boolean; me: string; index: number; onMenu: (room: RoomSummary, x: number, y: number) => void }) {
  const open = useStore(openRoom) === room.id
  useStore(today)
  const writing = useOne(typing, room.id)?.length
  const { preview } = room
  const draft = useOne(leftOver, room.id)?.trim()
  const unread = isUnread(room)
  const named = isNamed(room)
  const hold = useHold(({ x, y }) => (!room.over || room.pinned || room.archived) && onMenu(room, x, y))
  const who = preview?.own || preview?.content.kind === 'message' ? wrote(room, preview, preview.own, preview.content.text) : ''
  return (
    <li>
      <button
        type="button"
        className="chat-row"
        data-room={room.id}
        style={{ ['--i' as string]: index }}
        aria-current={open ? 'true' : undefined}
        data-unread={unread}
        data-call={room.in_call}
        onClick={() => {
          // The chat that's already open: back to writing.
          if (openRoom.get() === room.id && !matchMedia('(pointer: coarse)').matches) document.querySelector<HTMLElement>('.composer textarea')?.focus()
          void openChat(room.id)
        }}
        onContextMenu={(event) => {
          event.preventDefault()
          if (room.over && !room.pinned && !room.archived) return
          const { x, y } = spot(event)
          onMenu(room, x, y)
        }}
        {...hold}
      >
        <Avatar name={room.name} seed={room.contact ?? room.id} url={room.avatar} />
        <span className="chat-main">
          <span className="chat-top">
            <b>{room.name}</b>
            {twin && <small className="address">{whose(room)}</small>}
            {room.at && <time>{when(room.at)}</time>}
          </span>
          <span className="chat-bottom">
            <span className="preview" dir={room.over || writing ? undefined : direction(draft && !open ? draft : preview?.content.text)}>
              {room.over ? OVER : writing ? <i className="writing">{room.direct ? 'typing' : 'someone is typing'}<Dots /></i> : draft && !open ? <><i className="draft">Draft:</i> {draft}</> : preview ? <>{['message', 'deleted'].includes(preview.content.kind) ? who : ''}{missedCall(room) ?? gist(preview.content, me, preview.sender, preview.name)}</> : room.at && !room.quiet ? '' : room.at && room.at < Date.now() - MONTH ? 'No messages lately' : 'No messages yet'}
            </span>
            {preview?.state === 'failed' && <span className="failed-dot" title="Not sent" role="img" aria-label="Not sent">!</span>}
            {room.in_call && <Phone size={14} className="in-call" aria-label="Call going on" />}
            {room.muted && <BellOff size={14} aria-label="Muted" />}
            {room.pinned && <Pin size={14} aria-label="Pinned" />}
            {unread && <span className={`badge ${room.muted ? 'quiet' : ''}`} aria-label={`${room.unread ? `${room.unread} unread` : 'Unread'}${named ? ', you’re mentioned' : ''}`}>{named && '@ '}{room.unread > 99 ? '99+' : room.unread || ''}</span>}
          </span>
        </span>
      </button>
    </li>
  )
})

/** Whose invitations were declined since the app started. */
const declined = new Map<string, { user: string; went: boolean }>()
ofAccount.push(() => declined.clear())

function Invite({ room, onDecline }: { room: RoomSummary; onDecline: () => void }) {
  const [busy, setBusy] = useState<'no' | 'yes' | null>(null)
  // It comes in above the chats, and whoever wanted to open one of those presses on it.
  const early = useEarly(true)
  const from = room.inviter?.name ?? shortName(room.inviter?.user_id ?? '')
  return (
    <div className="invite" data-testid="invite" data-invitation={room.id}>
      <Avatar name={room.direct ? from : room.name} seed={(room.direct && room.inviter?.user_id) || room.id} />
      <div>
        <b>{room.direct ? from : room.name}</b>
        <small>{!room.inviter ? 'Someone invited you' : room.direct ? `${room.inviter.user_id} wants to chat` : `${from} (${room.inviter.user_id}) invited you`}</small>
        <div className="pair">
          <Button busy={busy === 'no'} disabled={busy !== null} aria-disabled={early || undefined} onClick={async () => {
            if (early) return
            setBusy('no')
            // At once: on a slow line the answer comes when they're doing something else already.
            onDecline()
            await attempt(run('rooms.leave', { room: room.id }))
            setBusy(null)
          }}>Decline</Button>
          <Button look="main" busy={busy === 'yes'} disabled={busy !== null} aria-disabled={early || undefined} onClick={async () => {
            if (early) return
            setBusy('yes')
            const waits = stillWaits()
            // Both asked each other at once: then it's the chat where they are together already.
            const done = await attempt(run<{ room?: string }>('rooms.accept', { room: room.id, from: room.inviter?.user_id, seen: true }))
            if (done && waits()) void openChat(done.room ?? room.id)
            setBusy(null)
          }}><Check size={16} aria-hidden /> Accept</Button>
        </div>
      </div>
    </div>
  )
}

function RoomMenu({ room, x, y, onClose }: { room: RoomSummary; x: number; y: number; onClose: () => void }) {
  const flip = (command: string, on: boolean) => () => void attempt(run(command, { room: room.id, on }))
  const mark = () => {
    markedHere.add(room.id)
    void attempt(run('rooms.mark_unread', { room: room.id, on: true }).catch((error) => { markedHere.delete(room.id); throw error }))
  }
  const unread = isUnread(room)
  return (
    <Menu
      at={{ x, y }}
      onClose={onClose}
      entries={[
        // Nothing comes into a chat that is over.
        room.over ? null : unread
          ? { icon: MailOpen, label: 'Mark as read', run: async () => {
              // A missed call isn't counted, and goes only when it was read.
              if (!room.unread && !isNamed(room) && !missedCall(room)) return void attempt(run('rooms.mark_unread', { room: room.id, on: false }))
              // The list stays on the screen: nobody asked to see the chat.
              await attempt(run('timeline.need', { room: room.id }).then(() => run('timeline.read', { room: room.id, quietly: !readReceipts.get() })))
            } }
          : { icon: Mail, label: 'Mark as unread', run: mark },
        room.pinned ? { icon: PinOff, label: 'Unpin', run: flip('rooms.pin', false) } : room.over ? null : { icon: Pin, label: 'Pin', run: flip('rooms.pin', true) },
        room.over ? null : room.muted ? { icon: Bell, label: 'Unmute', run: flip('rooms.mute', false) } : { icon: BellOff, label: 'Mute', run: flip('rooms.mute', true) },
        room.archived ? { icon: ArchiveRestore, label: 'Take out of the archive', run: flip('rooms.archive', false) } : room.over ? null : { icon: Archive, label: 'Archive', run: flip('rooms.archive', true) },
      ]}
    />
  )
}

function Skeleton() {
  return (
    <div aria-label="Loading chats" className="skeleton">
      {Array.from({ length: 7 }, (_, index) => <div key={index}><i /><span><i /><i /></span></div>)}
    </div>
  )
}

function Nothing({ filter, archived, groups, searching, short, coming, behind, failed, onNew }: { filter: Filter; archived: boolean; groups: boolean; searching: boolean; short: boolean; coming: boolean; behind: boolean; failed: boolean; onNew: () => void }) {
  const me = useStore(app).user_id
  if (searching && failed) return <Empty icon={Search} title="The search doesn’t work right now">It’s tried again in a moment.</Empty>
  if (searching && short) return <Empty icon={Search} title="No chat has that in its name">Type one more letter, and the messages are searched too.</Empty>
  if (searching && behind) return <Empty icon={Search} title="Nothing found yet">Your messages are still being prepared for the search.</Empty>
  if (searching && coming && connection.get() === 'online') return <Empty icon={Search} title="Nothing found yet">Older messages are still coming onto this device.</Empty>
  if (searching) return <Empty icon={Search} title="Nothing found">Search looks through the messages on this device.</Empty>
  if (filter === 'unread') return <Empty title="You’ve read everything" />
  if (filter === 'archived') return <Empty icon={Archive} title="The archive is empty">Right-click a chat, or hold it, to put it here.</Empty>
  if (filter === 'groups' && groups) return <Empty icon={Archive} title="All your groups are in the archive" />
  if (filter === 'groups') return <Empty title="No groups yet">A chat with more than one other person stands here.</Empty>
  if (archived) return <Empty icon={Archive} title="All your chats are in the archive" />
  return (
    <Empty icon={SquarePen} title="Start your first chat" action={<>
      <Button look="main" onClick={onNew}>New chat</Button>
      {me && <button type="button" className="link" onClick={() => { passedOn(); void copy(me) }}>Copy your address</button>}
    </>}>
      You need the other person’s address, or they need yours{me ? <>: <span className="mono selectable">{me}</span></> : '. It looks like @name:server.'}
    </Empty>
  )
}
