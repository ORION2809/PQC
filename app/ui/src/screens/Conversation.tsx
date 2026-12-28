import { ArrowDown, ArrowLeft, Info, Phone, ShieldAlert, ShieldCheck, Shield, Video } from 'lucide-react'
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { Avatar, Button, Empty, IconButton } from '../parts/basics'
import { Composer, type Editing } from '../parts/Composer'
import { MessageRow, Note } from '../parts/Message'
import { call, joinCall } from '../call'
import { run, words } from '../engine'
import { people, day, shortName, shownState } from '../format'
import { inView } from '../system'
import { app, attempt, chats, identities, loadOlder, openRoom, readReceipts, typing, useStore, wantedEvent } from '../store'
import type { Item, RoomInfo, RoomSummary } from '../types'
import { Details } from './Details'

export function useRoomInfo(room: string) {
  const [info, setInfo] = useState<RoomInfo | null>(null)
  const seen = useStore(identities)
  const load = useCallback(async () => {
    const answer = await run<RoomInfo>('rooms.info', { room }).catch(() => null)
    if (answer) setInfo(answer)
  }, [room])
  useEffect(() => void load(), [load, seen])
  return [info, load] as const
}

type ChangedPerson = { user: string; identity: string }
/** The identity that someone was first told about. Only that one gets accepted, not one that comes after it. */
const told = new Map<string, string>()

/** People in the chat whose security identity changed and wasn't looked at yet. */
function useChanged(room: string) {
  const [changed, setChanged] = useState<ChangedPerson[]>([])
  const seen = useStore(identities)
  useEffect(() => {
    run<{ people: ChangedPerson[] }>('trust.changed', { room }).then(({ people }) => setChanged((before) => {
      before.filter(({ user }) => !people.some((one) => one.user === user)).forEach(({ user }) => told.delete(user))
      people.filter(({ user }) => !told.has(user)).forEach(({ user, identity }) => told.set(user, identity))
      return people
    }), () => {})
  }, [room, seen])
  return changed
}

export function Conversation({ room }: { room: RoomSummary }) {
  const chat = useStore(chats)[room.id]
  const me = useStore(app).user_id!
  const writing = (useStore(typing)[room.id] ?? []).filter((person) => person !== me)
  const [info, reload] = useRoomInfo(room.id)
  const inThisCall = useStore(call)?.room === room.id
  const changed = useChanged(room.id)
  const [details, setDetails] = useState(false)
  const [editing, setEditing] = useState<Editing>(null)
  const names = useMemo(() => new Map(info?.people.map((person) => [person.user_id, person.name ?? shortName(person.user_id)])), [info])
  const nameOf = useCallback((user: string) => names.get(user) ?? shortName(user), [names])
  const contact = info?.direct ? info.people.find((person) => !person.me) : undefined

  // Who joined or left changes what the header and the member list say. So does what others change,
  // and a chat that was accepted a moment ago isn't known as one for two yet.
  const memberEvents = chat?.items.filter((item) => item.kind === 'membership' || item.kind === 'state').length
  useEffect(() => void reload(), [memberEvents, room.direct, room.people, room.name, room.avatar, details, reload])

  const status = writing.length
    ? writing.length === 1 ? `${room.direct ? '' : `${nameOf(writing[0])} is `}typing…` : `${writing.length} people are typing…`
    : room.direct ? (contact?.verified ? 'Verified' : (contact?.user_id ?? '')) : people(info?.people.length ?? room.people)

  return (
    <>
      <main className="conversation" aria-label={`Chat with ${room.name}`}>
        <header>
          <IconButton icon={ArrowLeft} label="Back to chats" look="back" onClick={() => (history.state?.chat ? history.back() : openRoom.set(null))} />
          <h1><button type="button" className="conversation-title" onClick={() => setDetails(!details)}>
            <Avatar name={room.name} seed={room.contact ?? room.id} url={room.avatar} size={40} />
            <span>
              <b>{room.name}</b>
              <small className={writing.length ? 'writing' : ''}>
                {!writing.length && (changed.length ? <ShieldAlert size={13} aria-hidden /> : contact?.verified ? <ShieldCheck size={13} aria-hidden /> : <Shield size={13} aria-hidden />)}
                {status}
              </small>
            </span>
          </button></h1>
          <IconButton icon={Phone} label="Voice call" onClick={() => attempt(joinCall(room, false))} />
          <IconButton icon={Video} label="Video call" onClick={() => attempt(joinCall(room, true))} />
          <IconButton icon={Info} label="Chat details" aria-pressed={details} onClick={() => setDetails(!details)} />
        </header>
        {room.in_call && !inThisCall && <OngoingCall room={room} />}
        {!chat || chat.loading ? (
          <div className="timeline loading"><span className="spinner" aria-label="Loading messages" /></div>
        ) : chat.problem ? (
          <div className="timeline"><Empty title="This chat didn’t open">{chat.problem}</Empty></div>
        ) : (
          <Timeline room={room} items={chat.items} atStart={chat.atStart} me={me} nameOf={nameOf} onEdit={setEditing} />
        )}
        {changed.length > 0 ? (
          <Changed people={changed} nameOf={nameOf} />
        ) : !room.encrypted ? (
          <p className="blocked">This chat isn’t encrypted, so Nacre doesn’t send anything to it.</p>
        ) : (
          chat && !chat.loading && <Composer key={room.id} room={room} info={info} draft={chat.draft} editing={editing} onEditing={setEditing} nameOf={nameOf} />
        )}
      </main>
      {details && <Details room={room} info={info} onChange={reload} onClose={() => setDetails(false)} />}
    </>
  )
}

function OngoingCall({ room }: { room: RoomSummary }) {
  return (
    <div className="ongoing">
      <Phone size={16} aria-hidden /> <span>There’s a call in this chat.</span>
      <Button look="main" onClick={() => attempt(joinCall(room, false))}>Join</Button>
    </div>
  )
}

function Changed({ people, nameOf }: { people: ChangedPerson[]; nameOf: (user: string) => string }) {
  const [, askedAgain] = useState(0)
  const names = people.map(({ user }) => nameOf(user)).join(', ')
  const again = people.some(({ user, identity }) => told.get(user) !== identity)
  return (
    <section className="changed" role="alert" data-testid="identity-changed">
      <ShieldAlert size={22} aria-hidden />
      <div>
        <b>The security identity of {names} changed{again && ' again'}.</b>
        <p>{again
          ? 'It isn’t the one that you were told about before. Ask them once more, or better, compare pictures.'
          : 'That happens when someone starts over with a new account identity. It would also happen if someone got in between you. Nothing is sent until you decide.'}</p>
        <div className="pair">
          {again
            ? <Button onClick={() => { people.forEach(({ user, identity }) => told.set(user, identity)); askedAgain((n) => n + 1) }}>I’ll ask again</Button>
            : <Button onClick={() => people.forEach(({ user }) => void attempt(run('trust.accept_identity', { user, identity: told.get(user) })))}>I asked them, it’s fine</Button>}
          <Button look="main" onClick={() => attempt(run('trust.verify', { user: people[0].user }))}>Compare pictures</Button>
        </div>
      </div>
    </section>
  )
}

const visible = (item: Item) =>
  item.kind !== 'hidden' &&
  !(item.kind === 'state' && !shownState(item.type)) &&
  !(item.expires_at && item.expires_at < Date.now())

/** What the app does by itself while a chat is made isn't news to anyone. */
function withoutSetup(items: Item[], direct: boolean) {
  const start = items.find((item) => item.kind === 'state' && item.type === 'm.room.create')
  if (!start) return items
  return items.filter((item) => {
    const setup = ['state', 'membership'].includes(item.kind) && item.sender === start.sender && item.at - start.at < 10_000
    return !setup || (item === start ? !direct : item.change === 'Invited' && !direct)
  })
}

function Timeline({ room, items, atStart, me, nameOf, onEdit }: { room: RoomSummary; items: Item[]; atStart: boolean; me: string; nameOf: (user: string) => string; onEdit: (editing: Editing) => void }) {
  const box = useRef<HTMLDivElement>(null)
  const [atEnd, setAtEnd] = useState(true)
  const [missed, setMissed] = useState(0)
  const [, tick] = useState(0)
  const shown = withoutSetup(items.filter(visible), room.direct)
  const first = shown.find((item) => item.event)?.id
  const last = shown.at(-1)
  const anchor = useRef<{ height: number; top: number; first?: string }>({ height: 0, top: 0 })

  // Keep the place: stay at the end for new messages, and don't jump when
  // older ones are added above.
  useLayoutEffect(() => {
    const view = box.current!
    if (atEnd) view.scrollTop = view.scrollHeight
    else if (anchor.current.first && anchor.current.first !== first) view.scrollTop = anchor.current.top + (view.scrollHeight - anchor.current.height)
    anchor.current = { height: view.scrollHeight, top: view.scrollTop, first }
  }, [items, first, atEnd])

  // Pictures that load make the content taller.
  useEffect(() => {
    const view = box.current!
    const observer = new ResizeObserver(() => {
      if (atEnd) view.scrollTop = view.scrollHeight
    })
    observer.observe(view)
    observer.observe(view.firstElementChild!)
    return () => observer.disconnect()
  }, [atEnd])

  useEffect(() => {
    if (atEnd) setMissed(0)
    else if (last && !last.own) setMissed((count) => count + 1)
  }, [last?.id])

  useEffect(() => {
    const read = () => {
      if (atEnd && inView() && readReceipts.get()) run('timeline.read', { room: room.id }).catch((error) => console.warn('Not marked as read', words(error)))
      else if (atEnd && inView()) run('rooms.mark_unread', { room: room.id, on: false }).catch(() => {})
    }
    read()
    addEventListener('focus', read)
    document.addEventListener('visibilitychange', read)
    return () => {
      removeEventListener('focus', read)
      document.removeEventListener('visibilitychange', read)
    }
  }, [last?.event, atEnd, room.id])

  // Messages that disappear go when their time comes, also without news.
  const nextEnd = Math.min(...shown.flatMap((item) => [item.expires_at, item.reply?.expires_at]).filter((at): at is number => !!at && at > Date.now()))
  useEffect(() => {
    if (nextEnd === Infinity) return
    const wait = setTimeout(() => tick((n) => n + 1), Math.min(Math.max(nextEnd - Date.now(), 250), 60_000))
    return () => clearTimeout(wait)
  })

  const onScroll = () => {
    const view = box.current!
    setAtEnd(view.scrollHeight - view.scrollTop - view.clientHeight < 60)
    anchor.current.top = view.scrollTop
    anchor.current.height = view.scrollHeight
    if (view.scrollTop < 700) void loadOlder(room.id)
  }
  const jump = (event: string) => {
    const target = box.current!.querySelector(`[data-event="${CSS.escape(event)}"]`)
    if (!target) return
    target.scrollIntoView({ block: 'center', behavior: 'smooth' })
    target.classList.add('found')
    setTimeout(() => target.classList.remove('found'), 1600)
  }
  const wanted = useStore(wantedEvent)
  useEffect(() => {
    if (!wanted) return
    if (shown.some((item) => item.event === wanted)) {
      setAtEnd(false)
      requestAnimationFrame(() => jump(wanted))
      wantedEvent.set(null)
    } else if (atStart) wantedEvent.set(null)
    else void loadOlder(room.id)
  }, [wanted, items, atStart])

  // The last own message that each person has read.
  const readBy = new Map<string, string[]>()
  shown.forEach((item) => item.read_by?.length && readBy.set(item.id, item.read_by))
  // Whoever has read a message, or written one, has read those before it. Without the second,
  // the marks would go away as soon as someone answers: a mark stands at one message only.
  const readTo = shown.findLastIndex((item) => item.read_by?.length || (item.own === false && !!item.event && !['membership', 'state'].includes(item.kind)))

  return (
    <>
      <div className="timeline" ref={box} onScroll={onScroll} tabIndex={0} role="log" aria-label="Messages">
        <div className="timeline-inner">
          {atStart ? <Beginning room={room} /> : <span className="spinner older" aria-label="Loading older messages" />}
          {shown.map((item, index) => {
            if (item.kind === 'day') return <div key={item.id} className="day"><span>{day(item.at)}</span></div>
            if (item.kind === 'unread') return <div key={item.id} className="new-line"><span>New</span></div>
            if (item.kind === 'start') return null
            if (['membership', 'state'].includes(item.kind)) return <Note key={item.id} item={item} me={me} nameOf={nameOf} />
            const before = shown[index - 1]
            const after = shown[index + 1]
            const together = (other?: Item) => Boolean(other && other.sender === item.sender && isBubble(other) && Math.abs(other.at - item.at) < 300_000)
            return (
              <MessageRow
                key={item.id}
                item={item}
                room={room}
                me={me}
                nameOf={nameOf}
                firstOfGroup={!together(before)}
                lastOfGroup={!together(after)}
                readBy={readBy.get(item.id) ?? NOBODY}
                read={index <= readTo}
                onReply={() => onEdit({ kind: 'reply', item })}
                onEdit={() => onEdit({ kind: 'edit', item })}
                onJump={jump}
              />
            )
          })}
        </div>
      </div>
      {!atEnd && (
        <button type="button" className="to-end" onClick={() => setAtEnd(true)} aria-label={missed ? `${missed} new messages, go to the end` : 'Go to the end'}>
          <ArrowDown size={18} aria-hidden />{missed > 0 && <span className="badge">{missed}</span>}
        </button>
      )}
    </>
  )
}

const NOBODY: string[] = []
const isBubble = (item: Item) => ['message', 'deleted', 'undecryptable', 'unprotected', 'unsupported'].includes(item.kind)

function Beginning({ room }: { room: RoomSummary }) {
  return (
    <div className="beginning">
      <Avatar name={room.name} seed={room.contact ?? room.id} url={room.avatar} size={76} />
      <h2>{room.name}</h2>
      <p>Messages and calls here can only be opened by the people in this chat. Keys are agreed with X25519 and ML-KEM together, so recording them now and breaking them later with a quantum computer isn’t expected to work.</p>
    </div>
  )
}
