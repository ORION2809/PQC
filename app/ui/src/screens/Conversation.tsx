import { ArrowDown, ArrowLeft, Info, Phone, ShieldAlert, ShieldCheck, Shield, Video } from 'lucide-react'
import { memo, type ReactNode, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { Avatar, Button, Dots, Empty, holdsWindow, IconButton, layers, Mark, measured, useEarly, useMatches } from '../parts/basics'
import { Boundary } from '../parts/Boundary'
import { Offline } from '../parts/Offline'
import { Composer, type Editing } from '../parts/Composer'
import { Busy, type Called, copy, MessageRow, Note } from '../parts/Message'
import { isThereToo, call, joinCall, pressesCall, setCamera } from '../call'
import { code, listen, run, words } from '../engine'
import { countsAsUnread, gist, inOneLine, isBubble, people, day, keysOf, withDays, OVER, shortName, shownState, exactly, counted } from '../format'
import { twins } from '../names'
import { goesInOrOut, howCallsEnded } from '../ended'
import { inView, isCovered, isHere, OPEN_WINDOWS, PHONE, RETURNED } from '../system'
import { type Absence, absences, heardOf, keepHeard, lifeNow, answerOf, answersNothing, app, attempt, cameAsleep, chats, connection, draftOf, followed, identities, isGoneFor, keepAnswer, keyNews, keepDraft, lastSleep, leftOver, loadOlder, markedHere, markRead, NEW_AT_MOST, notToBeSent, openChat, openRoom, say, shorten, stillWaits, today, typing, useOne, usePart, useStore, waitingVoice, waitsThere, wantedEvent, rooms } from '../store'
import type { Item, RoomInfo, RoomSummary } from '../types'
import { Details } from './Details'

/** On a slow line the answer to an earlier question can come later, and knows less. To be called before
 *  asking; what it gives says whether the answer is newer than all that were taken before. */
function useInOrder() {
  const asked = useRef(0), taken = useRef(0)
  return useCallback(() => {
    const mine = ++asked.current
    return () => mine > taken.current && Boolean((taken.current = mine))
  }, [])
}

/** Asks the engine once more whenever it's called, but one question at a time: each answer looks at everyone
 *  in the chat, and in a large group the news come in crowds. It's done when the answer to a question is
 *  here that was asked after the call. */
function useAsking<Answer>(question: () => Promise<Answer>, take: (answer: Answer) => void, fails?: (error: unknown) => void) {
  const inOrder = useInOrder()
  const newest = useRef({ question, take, fails })
  newest.current = { question, take, fails }
  const now = useRef<{ running?: Promise<void>; next?: Promise<void> }>({}).current
  return useCallback((): Promise<void> => {
    const ask = () => {
      const isNews = inOrder()
      const running = newest.current.question()
        .then((answer) => { if (isNews()) newest.current.take(answer) }, (error) => { if (isNews()) newest.current.fails?.(error) })
        .finally(() => { if (now.running === running) now.running = undefined })
      return (now.running = running)
    }
    if (!now.running) return ask()
    // One that takes very long isn't waited for.
    const over = new Promise<void>((done) => setTimeout(done, 5000))
    return (now.next ??= Promise.race([now.running, over]).then(() => { now.next = undefined; return ask() }))
  }, [inOrder, now])
}

/** Goes up when there's news about the keys or names of somebody in this chat. What it leads to asks about
 *  everyone in it, and with two thousand people that takes seconds on a phone. */
function useKeyNews(info: RoomInfo | null) {
  const [seen, setSeen] = useState(0)
  const there = useRef<Set<string> | null>(null)
  there.current = useMemo(() => info && new Set(info.people.map((person) => person.user_id)), [info])
  /** Somebody who has just come can be heard of before the list of people has them. */
  const early = useRef(new Set<string>())
  useEffect(() => identities.subscribe(() => {
    const about = keyNews.get()
    if (!about.length || !there.current || about.some((user) => there.current!.has(user))) setSeen((n) => n + 1)
    else if (early.current.size < 1000) for (const user of about) early.current.add(user)
  }), [])
  useEffect(() => {
    if (![...early.current].some((user) => there.current?.has(user))) return
    early.current.clear()
    setSeen((n) => n + 1)
  }, [info])
  return seen
}

/** Begins with what was said when the chat was open the last time. On a slow phone the text box would be there
 *  first and go away again, under the fingers of whoever began to write, each time that somebody's keys are in doubt. */
function useHeard<Answer>(room: string, what: string, first: Answer, asOld = (answer: Answer) => answer) {
  const [answer, setAnswer] = useState<Answer>(() => {
    const heard = heardOf(room, what) as Answer | undefined
    return heard === undefined ? first : asOld(heard)
  })
  const mine = useRef(lifeNow()).current
  const take = (answer: Answer) => {
    if (mine !== lifeNow()) return
    keepHeard(room, what, answer)
    setAnswer(answer)
  }
  return [answer, take] as const
}

export function useRoomInfo(room: string) {
  const [info, setInfo] = useHeard<RoomInfo | null>(room, 'info', null, (info) => info && { ...info, old: true })
  const seen = useKeyNews(info)
  const [problem, setProblem] = useState('')
  const load = useAsking(() => run<RoomInfo>('rooms.info', { room }), (info) => { setProblem(''); setInfo(info) }, (error) => setProblem(words(error)))
  useEffect(() => void load(), [room, load, seen])
  useEffect(() => listen('people.blocked', () => void load()), [load])
  return [info, load, seen, problem] as const
}

/** `again`: it isn't the identity that the user was told about before, and maybe asked them about.
 *  `otherwise`: it didn't change here, but others in the group know this person with another one, or
 *  with `own_device` another device of this user does. */
type ChangedPerson = { user: string; identity: string; again: boolean; otherwise?: boolean; own_device?: boolean }

/** People in the chat whose security identity changed and wasn't looked at yet. */
function useChanged(room: string, seen: number) {
  const [changed, setChanged] = useHeard<ChangedPerson[]>(room, 'changed', [])
  const ask = useAsking(() => run<{ people: ChangedPerson[] }>('trust.changed', { room }), ({ people }) => setChanged(people))
  useEffect(() => void ask(), [room, seen, ask])
  return changed
}

/** People in a group whom nobody let in who belongs there. Only the server says that they’re in it. */
function useStrangers(room: string, seen: number, newest?: string) {
  const [strangers, setStrangers] = useHeard<{ people: string[]; out: string[]; by: Record<string, string> }>(room, 'strangers', { people: [], out: [], by: {} })
  const ask = useAsking(() => run<{ people: string[]; out?: string[]; by?: Record<string, string> }>('rooms.strangers', { room }), ({ people, out = [], by = {} }) => setStrangers({ people, out, by }))
  useEffect(() => void ask(), [room, seen, newest, ask])
  return strangers
}

/** News from all other chats come by here as well, and this one stays as it is. */
export const Conversation = memo(OpenChat)
function OpenChat({ room }: { room: RoomSummary }) {
  const chat = useOne(chats, room.id)
  const me = useStore(app).user_id!
  const writing = (useOne(typing, room.id) ?? []).filter((person) => person !== me && !room.over)
  const [info, reload, seen, problem] = useRoomInfo(room.id)
  const inThisCall = usePart(call, (now) => now?.room === room.id)
  /** Whoever is in the call already wants to see it again, or to show themselves, and not to hang up. */
  function callHere(video: boolean) {
    if (!inThisCall) {
      const isNewest = pressesCall()
      // Two microphones and two speakers of one call in the same room howl.
      const there = room.in_call ? run<{ members: { user: string; device: string }[] }>('calls.members', { room: room.id }) : Promise.resolve({ members: [] })
      return void attempt(there.catch(() => ({ members: [] })).then(({ members }) => (isNewest() ? joinCall(room, video, { mic: !isThereToo(members) }) : undefined)))
    }
    call.set((now) => now && { ...now, small: false })
    const now = call.get()
    if (video && now && !now.camera && now.status !== 'connecting') void attempt(setCamera(true))
  }
  const online = useStore(connection)
  const changed = useChanged(room.id, seen)
  const [details, setDetails] = useState(false)
  // Someone pressed the notification of this chat, and on a phone its details cover it.
  useEffect(() => followed.subscribe(() => { if (isCovered()) setDetails(false) }), [])
  // On a narrow screen the details lie over the whole chat, and the keyboard would go on in what nobody sees.
  const narrow = useMatches('(max-width: 760px)')
  const covering = details && narrow
  const page = useRef<HTMLElement>(null)
  useLayoutEffect(() => {
    const look = () => { page.current?.toggleAttribute('inert', covering && !holdsWindow(page.current)) }
    look()
    // The window got narrow while somebody wrote: what has the focus now can't be reached any more.
    const { activeElement: at } = document
    if (covering && (at === document.body || page.current?.contains(at))) page.current?.parentElement?.querySelector<HTMLElement>('.details')?.focus({ preventScroll: true })
    return layers.subscribe(look)
  }, [covering])
  const [editing, setEditing] = useState<Editing>(null)
  // One that waited gets another name on its way, and it's known by both only for a moment.
  const sentAs = useRef<Item | undefined>(undefined)
  const its = editing?.item
  const asItIs = itemNow(its && !its.event && sentAs.current?.transaction === its.transaction ? sentAs.current : its, chat?.items)
  if (its && !its.event && asItIs?.event && asItIs.transaction === its.transaction) sentAs.current = asItIs
  useEffect(() => notToBeSent.subscribe(() => setEditing((now) => (now && !now.item.event && now.item.transaction === notToBeSent.get() ? null : now))), [])
  const [cut, setCut] = useState(0)
  const itsGone = () => {
    if (editing!.kind === 'edit') setCut(Date.now())
    setEditing(null)
    if (editing!.kind === 'reply' && editing!.item.event) answersNothing(room.id, editing!.item.event)
    if (editing!.kind === 'edit') say('The message that you were changing isn’t here any more, so there’s nothing to change.')
    else if (!editing!.quiet || draftOf(room.id).trim()) say('The message that you answer isn’t here any more. Your words go without it.')
  }
  useWhenGone(editing?.item, asItIs, itsGone)
  useGoneAside(room.id, () => (its && !asItIs ? [its] : []), itsGone)
  // A half-written answer is still one when its writer comes back.
  const answers = editing?.kind === 'reply' ? editing.item.event : null
  const changing = editing?.kind === 'edit'
  const cameBack = useRef(false)
  const loaded = Boolean(chat && !chat.loading)
  useEffect(() => {
    if (!loaded) return
    if (!cameBack.current) {
      cameBack.current = true
      const was = draftOf(room.id).trim() ? answerOf(room.id) : waitingVoice(room.id)?.reply_to
      // One from long ago isn't loaded yet. It's an answer to it all the same.
      const item = was && (chat!.items.find((one) => one.event === was) ?? { id: was, event: was, kind: 'text', text: '', sender: '' } as unknown as Item)
      if (item) return setEditing((now) => now ?? { kind: 'reply', item, quiet: true })
    }
    // While a message is being changed, what was half written before waits, and so does what it answers.
    if (!changing) keepAnswer(room.id, answers)
  }, [loaded, answers, changing])
  const itsMessage = editing && !editing.item.sender ? chat?.items.find((one) => one.event === answers) : undefined
  useEffect(() => { if (itsMessage) setEditing((now) => now && { ...now, item: itsMessage }) }, [itsMessage])
  // The same map for as long as the names are the same, or every message would be drawn again.
  const said = JSON.stringify(info?.people.map((person) => [person.user_id, person.name ?? shortName(person.user_id)]) ?? [])
  const names = useMemo(() => new Map<string, string>(JSON.parse(said)), [said])
  // Whoever wrote here under somebody's name and left is one of them, or their words would stand there as that person's.
  const wrote = useMemo(() => JSON.stringify([...new Map((chat?.items ?? []).flatMap(({ sender, name, person, person_name }) => [[sender, name], [person, person_name]]).filter(([user, name]) => user && name) as [string, string][])]), [chat?.items])
  /** Those who left still have their name in reactions, under “Read by” and where somebody named them. */
  const known = useMemo(() => new Map<string, string>([...(JSON.parse(wrote) as [string, string][]), ...names]), [names, wrote])
  const nameOf = useCallback((user: string) => known.get(user) ?? shortName(user), [known])
  /** Somebody in a group can take the name of a person whom they know from elsewhere. */
  const contacts = usePart(rooms, (list) => JSON.stringify((list ?? []).filter((one) => one.contact && !one.invited).map((one) => [one.contact, one.name]).sort(([one], [other]) => (one! < other! ? -1 : 1))))
  const same = useMemo(() => twins([...names, ...(JSON.parse(wrote) as [string, string][]), ...(JSON.parse(contacts) as [string, string][])].map(([user, name]) => ({ user, name }))), [names, wrote, contacts])
  /** With the address, if someone could take them for another person. */
  const called = useCallback((user: string, name?: string | null) => `${names.get(user) ?? name ?? nameOf(user)}${same.has(user) ? ` (${user})` : ''}`, [names, nameOf, same])
  const contact = info?.direct ? info.people.find((person) => !person.me) : undefined

  const keys = keysOf(info?.people ?? [], room.direct, nameOf)
  const wary = changed.length > 0 || keys.nobody

  // Perhaps the keys are there by now. If so, `identities` says it.
  useEffect(() => {
    if (keys.nobody) info?.people.filter((person) => !person.me).forEach(({ user_id: user }) => run('trust.contact', { user }).catch(() => {}))
  }, [keys.nobody, room.id])

  // Who joined or left changes what the header and the member list say. So does what others change,
  // and a chat that was accepted a moment ago isn't known as one for two yet.
  // Who goes in or out of a call changes nothing there.
  const memberEvents = newestNote(chat?.items)
  const { people: strangers, out: takenOut, by: invitedBy } = useStrangers(room.id, seen, memberEvents)
  /** Whether the text box is there, and not one of the lines that stand in its place below. */
  const writable = !room.over && !(room.contact && (room.blocked || room.left)) && !changed.length && !strangers.length && room.encrypted && !keys.nobody
  const begun = useRef(false)
  // What the chat begins with is asked for already.
  useEffect(() => void (begun.current ? reload() : (begun.current = true)), [memberEvents, room.direct, room.people, room.name, room.avatar, details, reload])

  const status = writing.length
    ? writing.length === 1 ? `${!room.direct ? `${called(writing[0])} is ` : room.contact && (room.twin || same.has(room.contact)) ? `${room.contact} · ` : ''}typing` : `${writing.length} people are typing`
    : room.direct ? `${contact?.different ? 'Not verified · ' : contact?.invited ? 'Hasn’t accepted yet · ' : contact?.verified ? 'Verified · ' : ''}${contact?.user_id ?? room.contact ?? ''}` : people(!info ? room.people : info.complete === false ? Math.max(room.people, info.people.length) : info.people.length, room.over)
  const tone = wary ? 'wary' : writing.length ? 'writing' : contact?.verified ? 'safe' : ''

  return (
    <>
      <main ref={page} className="conversation" aria-label={`Chat with ${room.name}`}>
        <header>
          <IconButton icon={ArrowLeft} label="Back to chats" look="back" onClick={() => (history.state?.chat ? history.back() : openRoom.set(null))} />
          <h1><button type="button" className="conversation-title" onClick={() => setDetails(!details)}>
            <Avatar name={room.name} seed={room.contact ?? room.id} url={room.avatar} size={40} />
            <span>
              <b>{room.name}</b>
              <small className={tone}>
                {wary ? <ShieldAlert size={13} aria-hidden /> : writing.length ? null : contact?.verified ? <ShieldCheck size={13} aria-hidden /> : <Shield size={13} aria-hidden />}
                {status}
                {writing.length > 0 && <Dots />}
              </small>
            </span>
          </button></h1>
          {!room.over && !room.left && !room.blocked && <IconButton icon={Phone} label="Voice call" onClick={() => callHere(false)} />}
          {!room.over && !room.left && !room.blocked && <IconButton icon={Video} label="Video call" onClick={() => callHere(true)} />}
          <IconButton icon={Info} label="Chat details" aria-pressed={details} onClick={() => setDetails(!details)} />
        </header>
        {online === 'offline' && <Offline inChat />}
        {room.in_call && !inThisCall && !room.blocked && <OngoingCall room={room} me={me} many={(info?.people.length ?? 0) > 100} nameOf={called} />}
        {!chat || chat.loading ? (
          <div className="timeline loading"><span className="spinner" aria-label="Loading messages" /></div>
        ) : chat.problem ? (
          <div className="timeline" role="alert"><Empty title="This chat didn’t open" action={<Button onClick={() => void openChat(room.id)}>Try again</Button>}>{chat.problem}</Empty></div>
        ) : (
          <Timeline room={room} details={details} items={chat.items} sure={chat.sure} told={chat.told ?? 0} atStart={chat.atStart || Boolean(chat.refused)} refused={chat.refused} writable={writable} me={me} nameOf={nameOf} called={called} same={same} timer={info?.disappearing} onEdit={setEditing} />
        )}
        {room.over ? (
          <Over room={room.id} />
        ) : room.blocked && room.contact ? (
          <Blocked name={room.name} user={room.contact} />
        ) : room.left && room.contact ? (
          <Left room={room} contact={room.contact} declined={chat?.items.findLast((item) => item.kind === 'membership' && item.person === room.contact)?.change === 'InvitationRejected'} />
        ) : changed.length > 0 ? (
          <Changed key={changed[0].user + changed[0].identity} people={changed} nameOf={nameOf} />
        ) : strangers.length > 0 ? (
          <Strangers room={room.id} people={strangers} out={takenOut} by={invitedBy} nameOf={nameOf} mayRemove={!!info?.can.remove} />
        ) : !room.encrypted ? (
          <p ref={measured} className="blocked">This chat isn’t encrypted, so Nacre doesn’t send anything to it.</p>
        ) : keys.nobody ? (
          <p ref={measured} className="blocked" role="alert" data-testid="keys-missing">{keys.lines.join(' ')}</p>
        ) : (
          // Beside “didn’t open” its draft isn’t known, and an empty box would be kept over it.
          chat && !chat.loading && !chat.problem && (
            <>
              {keys.lines.map((line) => <p key={line} className="keys-line">{line}</p>)}
              <Composer cut={cut} key={room.id} room={room} info={info} editing={editing} asItIs={asItIs} onEditing={setEditing} nameOf={nameOf} called={called} />
            </>
          )
        )}
      </main>
      {details && <Details room={room} info={info} problem={problem} onChange={reload} onClose={() => setDetails(false)} />}
    </>
  )
}

/** Nothing goes to them, and nothing of theirs shows here. */
function Blocked({ name, user }: { name: string; user: string }) {
  const [busy, setBusy] = useState(false)
  return (
    <div ref={measured} className="blocked">
      <span>You blocked {name}.</span>
      <Button busy={busy} onClick={async () => {
        setBusy(true)
        await attempt(run('people.block', { user, on: false }))
        setBusy(false)
      }}>Unblock</Button>
    </div>
  )
}

/** Nobody would read what is written here. It goes along into the new chat. */
/** What somebody had begun to write goes nowhere any more, and it can have been a lot. */
function Over({ room }: { room: string }) {
  useOne(leftOver, room)
  const words = draftOf(room).trim()
  return (
    <p ref={measured} className="blocked">{OVER} You can read it until you delete it.{words && <> <button type="button" className="link" onClick={() => copy(words)}>Copy what you had begun to write</button></>}</p>
  )
}

function Left({ room, contact, declined }: { room: RoomSummary; contact: string; declined: boolean }) {
  const [busy, setBusy] = useState(false)
  return (
    <div ref={measured} className="blocked">
      <span>{room.name} {declined ? 'declined your invitation' : 'left this chat'}.</span>
      <Button busy={busy} onClick={async () => {
        setBusy(true)
        const waits = stillWaits()
        const made = await attempt(run<{ room: string }>('rooms.start_chat', { user: contact }))
        setBusy(false)
        if (!made || !waits()) return
        const words = draftOf(room.id)
        // What waits there from before a lock is only known to the list so far.
        if (words && !draftOf(made.room) && !leftOver.get()[made.room]?.trim()) {
          keepDraft(made.room, words, 0)
          keepDraft(room.id, '', 0)
        }
        waitsThere(room.id, made.room)
        void openChat(made.room)
      }}>Start a new one</Button>
    </div>
  )
}

const Away = ({ from, days }: Absence) => (
  <div className="note" data-testid="away">Messages may be missing here, and some above may have been changed or deleted since. This device was away since {day(from)}, and the server deletes messages after {counted(days, 'day')}.</div>
)

function Day({ at, away }: { at: number; away?: Absence }) {
  useStore(today)
  return (
    <>
      {away && <Away {...away} />}
      <div className="day"><span>{day(at)}</span></div>
    </>
  )
}

type Missing = { from: string; at: number }
/** What isn't here, what was written at another time than the server says or long before what stands above, and what stands behind something that was sent later.
 *  Then what others may see in other words: two messages with one name, and one that somebody reacted to who had another one. And new names that only the message says. */
type Withheld = {
  missing: Missing[]
  late: { event: string; written: number; disagrees: boolean; changes?: string | null }[]
  moved: string[]
  not_the_only_one: { event: string; changes?: string | null }[]
  other_words: { event: string; by: string }[]
  renamed: { user: string; before: string; now: string; at: number }[]
}

/** Where the server kept something to itself, or for a while. Asked a little after the last news, when what belongs together is here. */
function useWithheld(room: string, items: Item[]) {
  const [withheld, setWithheld] = useState<Withheld>({ missing: [], late: [], moved: [], not_the_only_one: [], other_words: [], renamed: [] })
  const inOrder = useInOrder()
  const newest = items.at(-1)?.id
  const many = items.length
  /** Each time the newest 500 messages are looked through, or all that are loaded. In a lively group that would never stop. */
  const asked = useRef({ room, at: 0 })
  useEffect(() => {
    const isNews = inOrder()
    const wait = window.setTimeout(() => {
      asked.current = { room, at: performance.now() }
      run<Withheld>('timeline.missing', { room }).then((said) => isNews() && setWithheld(said), () => {})
    }, Math.max(4000, asked.current.room === room ? asked.current.at + 12_000 - performance.now() : 0))
    return () => clearTimeout(wait)
  }, [room, newest, many, inOrder])
  return withheld
}

/** The message above which it stands, or the number of messages for the end. Nothing if that part isn't on the screen. */
function leftOutBefore(shown: Item[], atStart: boolean, { at }: Missing) {
  const index = shown.findIndex((item) => isBubble(item) && item.at >= at)
  if (index < 0) return shown.length
  const isAbove = !atStart && !shown.slice(0, index + 1).some((item) => item.at < at)
  return isAbove && shown[index].at > at ? undefined : index
}

/** New names that the server has no line for. */
function Renamed({ all }: { all: Withheld['renamed'] }) {
  return all.map(({ user, before, now }) => <div key={user} className="note" data-testid="renamed"><bdi>{before}</bdi> is now called <bdi>{now}</bdi> ({user})</div>)
}

function LeftOut({ all, me, called }: { all: Missing[]; me: string; called: Called }) {
  return [...new Set(all.map(({ from }) => from))].map((from) => (
    <div key={from} className="note" data-testid="missing">Something {from === me ? 'you sent from here or another device' : `from ${called(from)}`} is missing here. {from === me ? 'The server didn’t pass it on' : 'Either the server kept it back, or it was never sent'}.</div>
  ))
}

/** What doesn't fit about a message, said above it. Who is right isn't known: the server or an app of somebody's own can be wrong. */
function Doubts({ about, late, moved, not_the_only_one, other_words, me, called }: Withheld & { about: Item; me: string; called: Called }) {
  const event = about.event!
  const who = about.sender === me ? 'Your app' : `The app of ${called(about.sender, about.name)}`
  const time = late.find((one) => one.event === event)
  const change = late.find((one) => one.changes === event && one.disagrees)
  const others = [...new Set(other_words.filter((one) => one.event === event).map(({ by }) => by))]
  const twice = not_the_only_one.filter((one) => one.event === event || one.changes === event)
  return <>
    {twice.length > 0 && <div className="note" data-testid="not-the-only-one">{who} sent two different {twice.some((one) => one.event === event) ? 'messages in place of this one' : 'changes of the next message in place of one'}. Others may have got only the other one.</div>}
    {others.map((by) => <div key={by} className="note" data-testid="other-words">{by === me ? 'Your app' : `The app of ${called(by)}`} says that {by === me ? 'you' : 'they'} reacted to other words than those in the next message. You may not have got the same one.</div>)}
    {time && <div className="note" data-testid="late">{who} says that the next message was written on {exactly(time.written)}. The server {time.disagrees ? 'gives another time' : 'passed it on late'}.</div>}
    {!time && moved.includes(event) && <div className="note" data-testid="moved">{who} says that the next message was sent before one that stands above it.</div>}
    {change && <div className="note" data-testid="late">{who} says that the next message was changed on {exactly(change.written)}. The server gives another time.</div>}
  </>
}

/** The time that this device was away and the server didn't keep messages for it, if it lies between these two. */
const between = (all: Absence[], before?: Item, after?: Item) =>
  before && after && before.kind !== 'start' ? all.find(({ to }) => before.at < to && after.at >= to) : undefined
/** The same when nothing was written since. */
const sinceThen = (all: Absence[], last?: Item) => (last ? all.findLast(({ to }) => last.at < to) : undefined)

function OngoingCall({ room, me, many, nameOf }: { room: RoomSummary; me: string; many: boolean; nameOf: (user: string) => string }) {
  const [there, setThere] = useState<string[]>([])
  const [already, setAlready] = useState(false)
  useEffect(() => {
    // Without this device, which is still listed for a moment after hanging up.
    const look = () => run<{ members: { user: string; device: string }[] }>('calls.members', { room: room.id }).then(({ members }) => {
      const others = members.filter(({ user, device }) => user !== me || device !== app.get().device_id)
      setThere([...new Set(others.map(({ user }) => user))])
      setAlready(isThereToo(members))
    }, () => {})
    void look()
    // Everyone in the group is looked at for that.
    const again = setInterval(() => document.hidden || void look(), many ? 20_000 : 4000)
    return () => clearInterval(again)
  }, [room.id, many, me])
  const names = there.slice(0, 2).map((user) => nameOf(user)).join(there.length > 2 ? ', ' : ' and ')
  return (
    <div className="ongoing">
      <Phone size={16} aria-hidden /> <span>{already ? 'You’re in this call on another device.' : !there.length ? 'There’s a call in this chat.' : there.length > 2 ? `${names} and ${there.length - 2} more are in a call.` : `${names} ${there.length > 1 ? 'are' : 'is'} in a call.`}</span>
      <Button look="main" onClick={() => attempt(joinCall(room, false, { mic: !already, joins: true }))}>{already ? 'Join here too, muted' : 'Join'}</Button>
    </div>
  )
}

function Changed({ people: all, nameOf }: { people: ChangedPerson[]; nameOf: (user: string) => string }) {
  const { busy, act } = useActs()
  // The next one's question stands under the finger that answered the first.
  const early = useEarly(true)
  // One after the other: whoever has asked the first hasn't asked the rest.
  const people = all.slice(0, 1)
  const names = people.map(({ user }) => `${nameOf(user)} (${user})`).join(', ')
  const again = people.some((one) => one.again)
  const otherwise = !again && people.every((one) => one.otherwise)
  return (
    <section ref={measured} className="changed" role="alert" data-testid="identity-changed">
      <ShieldAlert size={22} aria-hidden />
      <div>
        <b>{otherwise ? `${people.every((one) => one.own_device) ? 'Your other device knows' : 'Others in this group know'} ${names} with another security identity.` : `The security identity of ${names} changed${again ? ' again' : ''}.`}</b>
        <p>{again
          ? 'It isn’t the one that you were told about before. Ask them once more, or better, compare pictures.'
          : people.some((one) => one.otherwise && !one.own_device) ? 'It would look like this if someone got in between you, or if one of the others is wrong. Nothing is sent until you decide. What is written in their name still shows here, and may not be from them.'
          : 'That happens when someone starts over with a new account identity. It would also happen if someone got in between you. Ask them in person or on the phone. Nothing is sent until you decide, and what they write now stays closed.'}{all.length > 1 && ` ${all.length === 2 ? 'One more person' : `${all.length - 1} more people`} changed too, and you’re asked about them next.`}</p>
        <div className="pair" inert={early}>
          {again
            ? <Button busy={busy === 'say'} onClick={() => act('say', people.map(({ user, identity }) => run('trust.ask_again', { user, identity })))}>I’ll ask again</Button>
            : <Button busy={busy === 'say'} onClick={() => act('say', people.map(({ user, identity }) => run('trust.accept_identity', { user, identity })))}>I asked them, it’s fine</Button>}
          <Button look="main" busy={busy === 'do'} onClick={() => act('do', [run('trust.verify', { user: people[0].user })])}>Compare pictures</Button>
        </div>
      </div>
    </section>
  )
}

/** The buttons of a warning show that they're at it: on a slow line that takes a while. */
function useActs() {
  const [busy, setBusy] = useState<'say' | 'do' | null>(null)
  const act = async (which: 'say' | 'do', all: Promise<unknown>[]) => {
    setBusy(which)
    await Promise.all(all.map((one) => attempt(one)))
    setBusy(null)
  }
  return { busy, act }
}

function Strangers({ room, people, out, by, nameOf, mayRemove }: { room: string; people: string[]; out: string[]; by: Record<string, string>; nameOf: (user: string) => string; mayRemove: boolean }) {
  const { busy, act } = useActs()
  const names = people.map((user) => `${nameOf(user)} (${user})`).join(', ')
  const one = people.length === 1
  // Without a connection each of them is out here all the same, and it's said once.
  const removeAll = async () => {
    let later = false
    await Promise.all(people.map((user) => attempt(run('rooms.remove', { room, user }).catch((error) => {
      if (code(error) !== 'removed_later') throw error
      later = true
    }))))
    if (later) say(`${one ? 'They get' : 'They all get'} nothing from you any more. The others still send to them until you have a connection.`)
  }
  // They were in it, and somebody whom the group trusts took them out, or they left. That's no question for the group.
  const wereIn = people.every((user) => out.includes(user))
  // Anybody in a group can hold it up with people whom only their app invites.
  const hosts = [...new Set(people.flatMap((user) => by[user] ?? []))].map((user) => `${nameOf(user)} (${user})`).join(', ')
  return (
    <section ref={measured} className="changed" role="alert" data-testid="strangers">
      <ShieldAlert size={22} aria-hidden />
      <div>
        <b>{wereIn ? `${names} ${one ? 'isn’t' : 'aren’t'} in this group any more.` : `Nobody you know let ${names} into this group.`}</b>
        {wereIn ? <p>{one ? 'They were' : 'They were all'} taken out or left, but the server still shows them here. That can be over in a moment. Nothing is sent until it is, or until you decide. Only say that they belong here if someone from the group told you so in person or on the phone.</p> : <p>The server says that {one ? 'they’re' : 'they are all'} in it, but no member’s app confirms it, or their own app said that they left. It would also look like this if the server had put someone in. {hosts && `The server says that ${hosts} invited them. `}Nothing is sent until you decide. Ask someone from the group in person or on the phone.</p>}
        <div className="pair">
          <Button busy={busy === 'say'} onClick={() => act('say', [run('rooms.they_belong', { room, people })])}>I asked, {one ? 'they belong' : 'they all belong'} here</Button>
          {mayRemove && <Button look="main" busy={busy === 'do'} onClick={() => act('do', [removeAll()])}>Remove {one ? 'them' : 'them all'}</Button>}
        </div>
      </div>
    </section>
  )
}

/** Not how many: those that load from earlier are no news, and each look asks about everyone in the chat. */
const newestNote = (items: Item[] | undefined) => {
  const note = items?.findLast((item) => NOTES.includes(item.kind) && !goesInOrOut(item))
  return note && (note.event ?? note.id)
}

/** A message as the chat shows it by now. */
const itemNow = (item: Item | undefined, items: Item[] | undefined) =>
  item && items?.find(({ event, transaction }) => (item.event ? event === item.event : transaction === item.transaction))

/** A message that is being answered or changed stands above the text box too. When it goes from the
 *  chat, it goes from there. */
function useWhenGone(item: Item | undefined, its: Item | undefined, then: () => void) {
  const deleted = its?.kind === 'deleted'
  const end = its?.expires_at ?? item?.expires_at
  // The same message can be answered first and changed then.
  const now = useRef(then)
  now.current = then
  useEffect(() => {
    if (!item || (!deleted && !end)) return
    let wait = 0
    const look = () => {
      const left = deleted ? 0 : end! - Date.now()
      if (left <= 0) now.current()
      else wait = window.setTimeout(look, Math.min(left, 60_000))
    }
    look()
    return () => clearTimeout(wait)
  }, [item, deleted, end])
}

/** After a break only the newest messages are loaded, and nothing says so when one of the others is deleted. So whoever
 *  is still busy with one asks now and then. */
function useGoneAside(room: string, aside: () => Item[], then: (event: string) => void) {
  const now = useRef({ aside, then })
  now.current = { aside, then }
  useEffect(() => {
    const timer = setInterval(() => {
      for (const { event } of now.current.aside()) {
        if (event) void isGoneFor(room, event).then((gone) => { if (gone && now.current.aside().some((one) => one.event === event)) now.current.then(event) })
      }
    }, 5000)
    return () => clearInterval(timer)
  }, [room])
}

const visible = (now: number, direct: boolean) => (item: Item) =>
  item.kind !== 'hidden' &&
  // The words at the beginning stand for it, and nothing is above them.
  item.kind !== 'start' &&
  // Another app of the same account can have left this mark. Where the new ones begin is said here.
  item.kind !== 'unread' &&
  item.kind !== 'day' &&
  // Two people asked the same person in. Nothing changed by the second.
  !(item.kind === 'membership' && item.change === 'None') &&
  // Your own you know, and in a group the pictures of others aren't news.
  !(item.kind === 'profile' && (item.own || (item.change === 'picture' && !direct))) &&
  !(item.kind === 'state' && !shownState(item.type)) &&
  // A chat for two is called after the other one, whatever name the server puts there.
  !(direct && ['m.room.name', 'm.room.avatar', 'm.room.topic'].includes(item.type ?? '')) &&
  !(item.expires_at && item.expires_at <= now)

/** What the app does by itself while a chat is made isn't news to anyone. */
/**
 * Whoever leaves loses their role, or gives it back a moment before. The app does that by itself. As a note it would
 * say that somebody took it from them.
 */
function withoutTheirRoles(items: Item[]) {
  const out = new Set<string>()
  const goes = (item: Item) => item.kind === 'membership' && ['Left', 'Kicked', 'Banned', 'KickedAndBanned', 'InvitationRejected', 'InvitationRevoked'].includes(item.change ?? '')
  return items.filter((item, at) => {
    if (item.kind === 'membership' && item.person) void (goes(item) ? out.add(item.person) : out.delete(item.person))
    const { admins = [], not_admins = [] } = item.detail ?? {}
    if (item.type !== 'm.room.power_levels' || admins.length || !not_admins.length) return true
    const next = items.slice(at + 1, at + 6).filter((one) => goes(one) && one.at - item.at < 60_000).map((one) => one.person)
    return !not_admins.every((user) => out.has(user) || (user === item.sender && next.includes(user)))
  })
}

function withoutSetup(items: Item[], direct: boolean) {
  const start = items.find((item) => item.kind === 'state' && item.type === 'm.room.create')
  if (!start) return items
  return items.filter((item) => {
    const setup = (item.kind === 'state' || ['Joined', 'Invited'].includes(item.change ?? '')) && item.sender === start.sender && item.at - start.at < 10_000
    return !setup || (item === start ? !direct : item.change === 'Invited' && !direct)
  })
}

/** When somebody types, or another chat gets a message, nothing in here changes. */
const Timeline = memo(AllOfIt)
function AllOfIt({ room, details, items, sure, told, atStart, refused, writable, me, nameOf, called, same, timer, onEdit }: { room: RoomSummary; details: boolean; items: Item[]; sure: boolean; told: number; atStart: boolean; refused?: boolean; writable: boolean; me: string; nameOf: (user: string) => string; called: Called; same: Set<string>; timer?: number | null; onEdit: (editing: Editing) => void }) {
  const box = useRef<HTMLDivElement>(null)
  const inCall = usePart(call, (now) => now?.small === false)
  // Looked at right after everything is drawn, and again when a window opens or closes.
  const layer = useStore(layers)
  const [behind, setBehind] = useState(isCovered)
  /** What is said beside a window isn't heard. It's said when that closes. */
  const [hasWindow, setHasWindow] = useState(false)
  /** The message that a quote or the search led to. */
  const [found, setFound] = useState('')
  useEffect(() => {
    const look = () => {
      setBehind(isCovered())
      setHasWindow(Boolean(document.querySelector('dialog:modal')))
    }
    look()
    const narrow = matchMedia('(max-width: 760px)')
    narrow.addEventListener('change', look)
    return () => narrow.removeEventListener('change', look)
  }, [layer, details])
  const covered = inCall || behind
  const [missed, setMissed] = useState(0)
  const [, tick] = useState(0)
  /** A row stays the same one, with the window that is open on it or the sound that it plays, when it gets another
   *  `id`: a message that was sent just now, or all of them when the chat is loaded anew. */
  const rows = useRef(new Map<string, string>())
  const rowOf = ({ event, id }: Item) => {
    if (event && !rows.current.has(event)) rows.current.set(event, id)
    return event ? rows.current.get(event)! : id
  }
  const inUse = useRef(new Map<string, { item: Item; count: number }>())
  const busy = useCallback((item: Item, by: 1 | -1) => {
    if (!item.event) return
    const count = (inUse.current.get(item.event)?.count ?? 0) + by
    if (count > 0) inUse.current.set(item.event, { item, count })
    else if (inUse.current.delete(item.event)) tick((n) => n + 1)
  }, [])
  // One time for the whole page. A message is either still shown and has a wake-up ahead, or it's gone:
  // with two looks at the clock it could be neither, and stayed until something else happened.
  const now = Date.now()
  useStore(today)
  const [goneAside, setGoneAside] = useState<string[]>([])
  useGoneAside(room.id, () => [...inUse.current.values()].map(({ item }) => item).filter(({ event }) => event && !goneAside.includes(event) && !items.some((one) => one.event === event)), (event) => setGoneAside((all) => [...all, event]))
  const shown = withDays(withoutTheirRoles(withoutSetup(items.filter(visible(now, room.direct)), room.direct)), (id, at) => ({ id, at, kind: 'day', event: null }) as Item)
  // Whoever comes back wants to go on where they stopped. If all that is new fits on the screen, that
  // is the end. Otherwise it's the first of the new ones, and the chat counts as read at its end.
  const [begin] = useState(() => firstNew(shown, room.unread))
  // Whoever comes for an older message is taken there. What is new still waits further down.
  const [sought] = useState(() => wantedEvent.get() !== null)
  const [atEnd, setAtEnd] = useState(sought || begin < 0)
  /** Nobody has been taken anywhere yet, neither to that message nor to the new ones. */
  const [fresh, setFresh] = useState(sought && begin >= 0)
  const wanted = useStore(wantedEvent)
  const began = useRef<{ event: string; at: number } | null>(null)
  const [newFrom, setNewFrom] = useState<string | undefined>(shown[begin] && keyOf(shown[begin]))
  const newAt = useRef(0)
  /** The newest one when the line got its place. What came while somebody was looking isn't new to them. */
  const newUntil = useRef({ from: newFrom, at: shown.at(-1)?.at ?? 0 })
  if (newUntil.current.from !== newFrom) newUntil.current = { from: newFrom, at: shown.at(-1)?.at ?? 0 }
  /** The first of the new ones can go, when its time is over. Then the next one is where they begin. */
  const newLine = useMemo(() => {
    const one = newFrom && shown.find((item) => keyOf(item) === newFrom)
    if (one) newAt.current = one.at
    if (one || !newFrom || !newAt.current) return newFrom
    const next = shown.find((item) => item.event && !item.own && item.at >= newAt.current && item.at <= newUntil.current.at)
    return next && keyOf(next)
  }, [shown, newFrom])
  // Everything that was loaded stays loaded, but only a part of a long chat is drawn: the newest
  // messages, or for someone who scrolled back, all from `top` on. Each new message would take
  // longer to show otherwise.
  // A hundred people who come in take one line, so this counts lines and not what is in them. Otherwise
  // they could be all that is drawn, with nothing to scroll.
  const sameNotes = inOneLine(shown, me)
  /** So many lines further up. Never in the middle of what stands in one line. */
  const above = (from: number, lines: number) => {
    let at = Math.min(from, shown.length)
    while (at > 0 && (lines > 0 || sameNotes.others.has(at))) if (!sameNotes.others.has(--at)) lines--
    return at
  }
  // Marks, because the message itself can go: its time is over, or its writer is blocked now.
  const [top, setTop] = useState<Mark | undefined>(shown[begin] && markOf(shown[above(begin, MORE)]))
  /** The same further down, for someone who was taken to a message thousands of others ago. */
  const [bottom, setBottom] = useState<Mark | undefined>(undefined)
  const newest = above(shown.length, DRAWN)
  const start = atEnd || !top ? newest : Math.min(above(Math.max(0, placeOf(shown, top)), 0), newest)
  const cut = atEnd ? -1 : placeOf(shown, bottom)
  const until = cut < start ? shown.length : cut + 1
  const drawn = shown.slice(start, until)
  const topNow = useRef<Mark | undefined>(undefined)
  topNow.current = markOf(drawn[0])
  const first = drawn.find((item) => item.event)?.event
  const last = shown.at(-1)
  // One of their own that wasn't sent stays at the end, and what comes stands before it.
  const arrived = shown.findLast((item) => item.event)
  const anchor = useRef<Place>({ height: 0, top: 0, rows: [] })

  /** To the line above the first new one, or to the end if all that is new fits on the screen. */
  const toLine = () => {
    const view = box.current!
    view.scrollTop = view.scrollHeight
    const above = (view.querySelector('.new-line') ?? view).getBoundingClientRect().top - view.getBoundingClientRect().top
    if (above >= 0) return setAtEnd(true)
    view.scrollTop += above - 16
    setMissed(room.unread)
  }
  useLayoutEffect(() => {
    if (begin >= 0 && !sought) toLine()
  }, [])
  // The list of chats can be behind the messages, so the engine says once more how many are new.
  // On a slow line the first new ones aren't here yet, or a hole is still being filled between them and what was here
  // before. Whoever does nothing meanwhile is taken to the first one as soon as it's there. Until then nothing counts as read.
  const opened = useRef({ unread: room.unread, last: last && keyOf(last), had: shown.filter(countsAsUnread).length, asked: false, got: -1, tries: 0 }).current
  const [unsure, setUnsure] = useState(() => !sought && opened.unread <= NEW_AT_MOST && (opened.unread > 0 || !sure))
  const [lacks, setLacks] = useState(() => unsure && (!sure || (!atStart && opened.had < opened.unread)))
  const [comes, setComes] = useState(0)
  useEffect(() => {
    if (!unsure) return
    const view = box.current!
    const done = () => setUnsure(false)
    const wait = setTimeout(done, NEW_COMES_WITHIN)
    const kinds = ['wheel', 'touchmove', 'keydown', 'pointerdown'] as const
    for (const kind of kinds) view.addEventListener(kind, done, { passive: true })
    // Nor is whoever writes already, below the messages. Not at once: everything would be drawn anew before the text
    // box hears of it, and what they typed would be gone.
    const whole = view.closest('.conversation')
    let writes = 0
    const wrote = () => void (writes ||= window.setTimeout(done))
    whole?.addEventListener('input', wrote)
    return () => {
      clearTimeout(wait)
      clearTimeout(writes)
      whole?.removeEventListener('input', wrote)
      for (const kind of kinds) view.removeEventListener(kind, done)
      setLacks(false)
    }
  }, [unsure])
  useEffect(() => {
    if (!unsure || !sure) return
    const at = shown.findIndex((item) => keyOf(item) === opened.last)
    if (at < 0) return setUnsure(false)
    const then = shown.slice(0, at + 1)
    // Once: what is written from here on counts in the list of chats too, and it can be there before it is here.
    const more = opened.asked ? 0 : Math.max(0, told - shown.slice(at + 1).filter(countsAsUnread).length - opened.unread)
    opened.asked = true
    opened.unread += more
    if (!opened.unread) return setUnsure(false)
    const has = then.filter(countsAsUnread).length
    if (has < opened.unread && !atStart) {
      // Something can count that doesn't show. Whoever reads the last ones meanwhile has read them.
      if (has > opened.got) Object.assign(opened, { got: has, tries: 0 })
      else if (++opened.tries > 3) setLacks(false)
      return void loadOlder(room.id)
    }
    setLacks(false)
    if (has <= opened.had && !more) return
    opened.had = has
    const place = firstNew(then, opened.unread)
    if (place < 0 || keyOf(shown[place]) === newFrom) return
    gotTo.current = markOf(shown[place - 1]) ?? { key: '', at: 0 }
    setNewFrom(keyOf(shown[place]))
    setTop(markOf(shown[above(place, MORE)]))
    setAtEnd(false)
    setComes((n) => n + 1)
  }, [items, atStart, unsure, sure])
  useLayoutEffect(() => {
    if (!comes) return
    toLine()
    // More is drawn above now, and what keeps the place would go back to the old one.
    Object.assign(anchor.current, placeIn(box.current!))
  }, [comes])

  // Keep the place: stay at the end for new messages, and don't jump when older ones are added
  // above, or the words at the beginning of the chat. Whatever comes there moves the first message.
  const stays = useRef(atEnd)
  /** Where someone was reading when the messages were loaded anew. */
  const back = useRef<{ event: string; above: number } | null>(null)
  /** So much is missing above for them to stand where they stood, and nobody can scroll further up than to the top. Older
   * messages or the words at the beginning can come a moment later. */
  const short = useRef(0)
  const fills = (moved: number) => {
    const some = Math.min(short.current, Math.max(moved, 0))
    short.current -= some
    return moved - some
  }
  useLayoutEffect(() => {
    const view = box.current!
    stays.current = atEnd
    const { rows, top, height, first: before } = anchor.current
    const row = rows.find(isIn)
    const moved = row ? row.row.offsetTop - row.at : before && before !== first ? view.scrollHeight - height : 0
    // After a longer break the engine begins again with the newest messages. Whoever was reading further up goes on there.
    const lost = !atEnd && !row && rows.some(({ event }) => event) && !wantedEvent.get() && !items.some((item) => item.event && rows.some(({ event }) => event === item.event))
    if (lost) {
      const { event, at } = rows.find(({ event }) => event)!
      back.current = { event: event!, above: at - top }
      wantedEvent.set(event!)
    }
    if (atEnd) view.scrollTop = view.scrollHeight
    else if (moved && !lost) view.scrollTop = top + fills(moved)
    anchor.current = { ...placeIn(view), first }
  }, [items, shown.length, first, atEnd, atStart, start, until])

  // Pictures that load make the content taller.
  useEffect(() => {
    const view = box.current!
    // It can hear of older messages that are drawn above before React runs the next effect. Someone
    // who has just left the end would be thrown back there.
    const observer = new ResizeObserver(() => {
      if (stays.current) return void (view.scrollTop = view.scrollHeight)
      // The phone was turned, or the window is narrower now: everything above has another height.
      const row = anchor.current.rows.find(isIn)
      const moved = row ? row.row.offsetTop - row.at : 0
      if (!moved) return
      view.scrollTop += fills(moved)
      Object.assign(anchor.current, placeIn(view))
    })
    observer.observe(view)
    observer.observe(view.firstElementChild!)
    return () => observer.disconnect()
  }, [])

  const connected = useStore(connection) === 'online'
  const [asked, askAgain] = useState(0)
  // Where messages disappear, the oldest part of what is loaded can be nothing else than those that did, for months.
  // The app doesn't go through all of them by itself. Whoever pulls further gets the next ones.
  const [pulls, setPulls] = useState(0)
  const oldestShown = items.findIndex(visible(now, room.direct))
  const goneAbove = (oldestShown < 0 ? items : items.slice(0, oldestShown)).filter((item) => item.expires_at && item.expires_at <= now).length
  const pauses = goneAbove >= GONE_AT_ONCE * (pulls + 1)
  useEffect(() => {
    if (!pauses) return
    const view = box.current!
    const pull = (event: Event) => {
      const up = event instanceof WheelEvent ? event.deltaY < 0 : event instanceof KeyboardEvent ? ['ArrowUp', 'PageUp', 'Home'].includes(event.key) : true
      if (up && view.scrollTop < 700) setPulls((n) => n + 1)
    }
    for (const kind of ['wheel', 'touchmove', 'keydown']) view.addEventListener(kind, pull, { passive: true })
    return () => { for (const kind of ['wheel', 'touchmove', 'keydown']) view.removeEventListener(kind, pull) }
  }, [pauses])
  // When most of what is loaded doesn't show, like who came and went, there's nothing to scroll, and scrolling
  // is what asks for older messages. Nor does somebody scroll who waits at the top until the line is back.
  useEffect(() => {
    const view = box.current!
    if (!atStart && !pauses && start === 0 && connected && view.clientHeight && (view.scrollHeight <= view.clientHeight + 1 || (view.scrollTop < 700 && !stays.current))) {
      // The server can be in trouble while everything else still comes. Nothing here changes then.
      let wait = 0
      let gone = false
      void loadOlder(room.id).then((worked) => {
        // What came can have been drawn while it was still loading. Nothing here would look again whether that's enough.
        if (!gone) wait = window.setTimeout(() => askAgain((n) => n + 1), worked ? 0 : 8000)
      })
      return () => { gone = true; clearTimeout(wait) }
    }
  }, [items, atStart, start, connected, room.id, asked, pauses])

  // What came can begin with the same day, and that line stands where it stood: nothing moves, and nobody can scroll up at the top.
  useEffect(() => {
    if (start > 0 && !atEnd && !stays.current && box.current!.scrollTop < 1) setTop(markOf(shown[above(start, MORE)]))
  }, [items, start, atEnd])

  useEffect(() => {
    if (!atEnd) return
    setBottom(undefined)
    // Not at once: whoever has only just come here may go up again. What someone looks for would go, too.
    const timer = setInterval(() => { if (!wantedEvent.get() && !document.querySelector(`${OPEN_WINDOWS}, .menu`)) shorten(room.id) }, 4000)
    return () => clearInterval(timer)
  }, [atEnd, room.id])

  // A chat that's left open further up draws everything that comes, for days. Far below, nobody sees it. It's
  // drawn when somebody scrolls there, as after a jump to an old message.
  const below = useRef(() => {})
  below.current = () => {
    const view = box.current
    if (atEnd || !view || until - start < 500) return
    const end = view.getBoundingClientRect().bottom
    const row = [...view.querySelectorAll<HTMLElement>('.message[data-event]')].findLast((one) => one.getBoundingClientRect().top < end)
    const at = shown.findIndex((item) => item.event && item.event === row?.dataset.event)
    if (at >= start && until - at > 400) setBottom(markOf(shown[at + 200]))
  }
  useEffect(() => {
    const timer = setInterval(() => below.current(), 10_000)
    return () => clearInterval(timer)
  }, [])

  // Whoever reads further up and leaves goes on from there the next time.
  const saidRead = useRef<string | undefined>(undefined)
  const gotTo = useRef<Mark | undefined>(begin < 0 ? markOf(arrived) : (markOf(shown[begin - 1]) ?? { key: '', at: 0 }))
  const waiting = (from: number) => shown.slice(from + 1).filter((item) => !item.own && isBubble(item) && item.kind !== 'deleted').length
  const readHere = useRef(() => {})
  readHere.current = () => {
    const view = box.current
    if (!view || covered || !inView() || !isHere() || wantedEvent.get() || lacks) return
    const end = view.getBoundingClientRect().bottom
    const row = [...view.querySelectorAll<HTMLElement>('.message[data-event]')].findLast((one) => one.getBoundingClientRect().bottom <= end + 4)
    const at = shown.findIndex((item) => item.event === row?.dataset.event)
    if (at < 0 || at <= placeOf(shown, gotTo.current)) return
    gotTo.current = markOf(shown[at])
    const left = waiting(at)
    setMissed(left)
    void markRead(room.id, { event: shown[at].event!, left })
  }
  const rests = useRef(0)
  useEffect(() => () => clearTimeout(rests.current), [])
  const newestBefore = useRef(markOf(arrived))
  const lastBefore = useRef(last && keyOf(last))
  const saidLast = useRef<string | null | undefined>('')
  const away = useRef(false)
  /** What came meanwhile wasn't on the screen either. */
  const unseen = useRef(false)
  /** About to be taken to the line. The window tells of its return more than once. */
  const goes = useRef(false)
  useEffect(() => void (goes.current = false), [comes])
  const slept = useRef(0)
  useEffect(() => {
    // Several can come at once, after the connection was away.
    const news = shown.slice(placeOf(shown, newestBefore.current) + 1).filter((item) => !item.own && isBubble(item))
    // Someone was away with the chat open, or the device slept. The first one that came meanwhile gets the line.
    // When the last one has disappeared, an older one of theirs can be the last now. One that isn't sent yet has the time of this device.
    const wrote = last?.own && keyOf(last) !== lastBefore.current && (last.state !== 'sent' || last.at >= (newestBefore.current?.at ?? 0))
    if (wrote) {
      // Whoever answers the first of many still finds the line above the ones they haven't got to.
      // It gets another name once the server has it, and is the same message all the same.
      if (last.transaction !== saidLast.current && !waiting(placeOf(shown, gotTo.current))) setNewFrom(undefined)
      saidLast.current = last.transaction
      setUnsure(false)
    }
    else if (newestBefore.current && news.length && !away.current && (!inView() || !isHere() || covered || (cameAsleep(news[0].at) && slept.current !== lastSleep()))) {
      away.current = true
      // In a window beside another one they can have seen it all the same.
      unseen.current ||= covered || PHONE || document.visibilityState === 'hidden' || cameAsleep(news[0].at)
      // What came meanwhile can arrive in parts, and the first one has the line.
      slept.current = lastSleep()
      setNewFrom(keyOf(news[0]))
    }
    // They came while someone reads further up, and the arrow goes to the first of them.
    else if (!atEnd && newestBefore.current && news.length && !missed) setNewFrom(keyOf(news[0]))
    newestBefore.current = markOf(arrived)
    lastBefore.current = last && keyOf(last)
    if (atEnd) return
    // Whoever writes wants to see it.
    if (wrote && last.state !== 'sent') {
      wantedEvent.set(null)
      onceBack.current = null
      jumping.current?.abort()
      setAtEnd(true)
    } else if (news.length) setMissed((count) => count + news.length)
  }, [last && keyOf(last), arrived && keyOf(arrived)])
  // What was deleted or has disappeared before anyone got to it isn't waiting further down.
  useEffect(() => {
    const left = waiting(placeOf(shown, gotTo.current))
    setMissed((count) => Math.min(count, left))
  }, [items, shown.length])
  // Whoever was at the end has seen them, also when nothing new came since.
  useEffect(() => { if (atEnd) setMissed(0) }, [atEnd])
  // Read on another device of theirs, to the end.
  const unreadBefore = useRef(room.unread)
  useEffect(() => {
    const were = unreadBefore.current
    unreadBefore.current = room.unread
    if (!were || room.unread || atEnd) return
    gotTo.current = markOf(arrived)
    setMissed(0)
  }, [room.unread])

  // What waited to be sent can come first, and what others wrote meanwhile then goes above it.
  // And an older one can name this person since it was changed.
  /** Marked as unread on another device while nobody looked at this one. Whoever comes back reads it. The news of it can come a moment after them. */
  const marked = useRef(false)
  const cameBack = useRef(0)
  const wasAway = useRef(false)
  const [markCame, setMarkCame] = useState(0)
  useEffect(() => {
    if (!room.marked_unread) return void (marked.current = false)
    if (markedHere.has(room.id)) return
    marked.current = !inView() || Date.now() - cameBack.current < 6000
    if (marked.current && inView()) setMarkCame((n) => n + 1)
  }, [room.marked_unread])
  const both = arrived && [...[arrived, shown.findLast((item) => item.event && countsAsUnread(item))].map((item) => item && keyOf(item)), room.mentions ?? 0].join(' ')
  useEffect(() => {
    if (lacks) return
    const read = () => {
      // Nobody reads a chat under a call that covers it, or behind a photo or the settings.
      if (covered) return
      if (!inView() || !isHere()) return
      // They want to see an older message, and are about to be taken there.
      if (wanted || fresh || goes.current) return
      away.current = false
      const cameUnseen = unseen.current
      unseen.current = false
      if (!atEnd) return readHere.current()
      // More than fits on the screen: they go on where the line stands, and the rest waits further down.
      const line = newLine ? shown.findIndex((item) => keyOf(item) === newLine) : -1
      const drawnLine = box.current!.querySelector('.new-line')
      if (cameUnseen && line >= 0 && (!drawnLine || drawnLine.getBoundingClientRect().top < box.current!.getBoundingClientRect().top)) {
        gotTo.current = markOf(shown[line - 1]) ?? { key: '', at: 0 }
        setTop(markOf(shown[above(line, MORE)]))
        setAtEnd(false)
        goes.current = true
        return setComes((n) => n + 1)
      }
      gotTo.current = markOf(arrived)
      saidRead.current = both
      marked.current = false
      void markRead(room.id)
    }
    // Whoever marks the open chat as unread and comes back to the window later, or closes the settings
    // that lay over it, hasn't read it once more.
    const back = () => {
      // Whoever only opens the chat was here all the time.
      if (!inView()) wasAway.current = true
      else if (wasAway.current) (wasAway.current = false, cameBack.current = Date.now())
      if (marked.current || !(atEnd && !covered && !wanted && !fresh && inView() && arrived && saidRead.current === both)) return read()
      away.current = false
    }
    back()
    addEventListener('focus', back)
    addEventListener('blur', back)
    addEventListener(RETURNED, read)
    document.addEventListener('visibilitychange', back)
    return () => {
      removeEventListener(RETURNED, read)
      removeEventListener('focus', back)
      removeEventListener('blur', back)
      document.removeEventListener('visibilitychange', back)
    }
  }, [both, atEnd, room.id, covered, Boolean(wanted), fresh, lacks, markCame])

  // Messages that disappear go when their time comes, also without news.
  const nextEnd = Math.min(...[...shown, ...[...inUse.current.values()].map(({ item }) => item)].flatMap((item) => [item.expires_at, item.reply?.expires_at]).filter((at): at is number => !!at && at > now))
  useEffect(() => {
    if (nextEnd === Infinity) return
    const wait = setTimeout(() => tick((n) => n + 1), Math.min(Math.max(nextEnd - Date.now(), 250), 60_000))
    return () => clearTimeout(wait)
  })

  const onScroll = () => {
    const view = box.current!
    const below = view.scrollHeight - view.scrollTop - view.clientHeight
    const end = below < 60 && until === shown.length
    if (below < 1500 && until < shown.length) setBottom(markOf(shown[until + MORE]))
    if (atEnd && !end) setTop(topNow.current)
    setAtEnd(end)
    stays.current = end
    Object.assign(anchor.current, placeIn(view))
    clearTimeout(rests.current)
    if (!end) rests.current = window.setTimeout(() => readHere.current(), 400)
    if (view.scrollTop < 700 && !end && start > 0) setTop(markOf(shown[above(start, MORE)]))
    else if (view.scrollTop < 700) void loadOlder(room.id)
  }
  const reply = useCallback((item: Item) => onEdit({ kind: 'reply', item }), [onEdit])
  const edit = useCallback((item: Item) => onEdit({ kind: 'edit', item }), [onEdit])
  const shownNow = useRef(shown)
  shownNow.current = shown
  const show = (event: string, behavior: ScrollBehavior) => {
    const target = box.current!.querySelector(`[data-event="${CSS.escape(event)}"]`)
    if (!target) return false
    // Of a long one the beginning, with the day or the line above it, and not its middle.
    const isLong = target.clientHeight > box.current!.clientHeight * 0.8
    ;(target as HTMLElement).style.scrollMarginTop = isLong ? '4rem' : ''
    target.scrollIntoView({ block: isLong ? 'start' : 'center', behavior })
    target.classList.add('found')
    // For whoever can't see it. Who writes goes on writing.
    const item = shownNow.current.find((one) => one.event === event)
    setFound(item ? `${called(item.sender, item.name)}: ${gist(item, me)}` : '')
    setTimeout(() => setFound(''), 4000)
    if (!document.activeElement?.matches('textarea, input') && !matchMedia('(pointer: coarse)').matches) {
      ;(target as HTMLElement).tabIndex = -1
      ;(target as HTMLElement).focus({ preventScroll: true })
    }
    setTimeout(() => target.classList.remove('found'), 1600)
    return true
  }
  // An answer can point to a message that isn't drawn, or one that isn't loaded yet.
  const jumping = useRef<AbortController | null>(null)
  const jump = useCallback((event: string) => {
    // Only the last one that was pressed counts.
    wantedEvent.set(null)
    jumping.current?.abort()
    if (!show(event, matchMedia('(prefers-reduced-motion: reduce)').matches ? 'instant' : 'smooth')) return wantedEvent.set(event)
    // What comes on the way, a message or a picture, ends the scrolling, and the place at the end would be kept.
    const view = box.current!
    const own = (jumping.current = new AbortController())
    for (const kind of ['wheel', 'touchstart', 'pointerdown', 'keydown']) view.addEventListener(kind, () => own.abort(), { signal: own.signal, passive: true })
    setTimeout(() => {
      if (own.signal.aborted) return
      own.abort()
      const [row, screen] = [view.querySelector(`[data-event="${CSS.escape(event)}"]`)?.getBoundingClientRect(), view.getBoundingClientRect()]
      if (view.isConnected && !(row && row.bottom > screen.top && row.top < screen.bottom)) wantedEvent.set(event)
    }, 1000)
  }, [])
  // As soon as it's drawn, before the browser tells of a place at the end of the chat.
  const goTo = useRef<string | null>(null)
  useLayoutEffect(() => {
    if (!goTo.current) return
    const before = back.current?.event === goTo.current ? back.current : null
    if (before) {
      const row = box.current!.querySelector<HTMLElement>(`[data-event="${CSS.escape(goTo.current)}"]`)
      if (!row) return
      const to = row.offsetTop - before.above
      box.current!.scrollTop = to
      short.current = Math.max(-to, 0)
    } else if (!show(goTo.current, 'instant')) return
    goTo.current = back.current = null
    if (!before) short.current = 0
    // The browser tells of the new place only later. More messages above can come before that.
    const view = box.current!
    Object.assign(anchor.current, placeIn(view))
    // Near the end, or in a chat that fits on the screen, nothing moves, and then it tells nothing.
    if (until === shown.length && view.scrollHeight - view.scrollTop - view.clientHeight < 60) onScroll()
  })
  /** To the first new one that nobody has got to yet, or else to the end. */
  const down = () => {
    wantedEvent.set(null)
    onceBack.current = null
    // The press before this one, or a quote that was tapped just now, would take them back up. So would older ones that come.
    jumping.current?.abort()
    setUnsure(false)
    // Whoever went to an older message first hasn't seen where the new ones begin.
    const line = shown.findIndex((item) => keyOf(item) === newLine)
    const row = line < 0 ? null : box.current!.querySelector(`[data-event="${CSS.escape(shown[line].event ?? '')}"]`)
    const further = !row || row.getBoundingClientRect().top > box.current!.getBoundingClientRect().bottom
    if (further && line > placeOf(shown, gotTo.current) && shown[line].event && waiting(line - 1) > 1) return jump(shown[line].event)
    setAtEnd(true)
    // The button goes, and the keyboard would start again at the top.
    box.current?.focus({ preventScroll: true })
  }
  // They pressed the notification of this very chat, and stand somewhere further up in it.
  const comeDown = useRef(down)
  comeDown.current = () => { if (!atEnd && missed && !wantedEvent.get()) down() }
  useEffect(() => followed.subscribe(() => comeDown.current()), [])
  /** It lies in a part that isn't on this device, and there was no connection. Whoever goes somewhere else meanwhile stays there. */
  const onceBack = useRef<string | null>(null)
  useEffect(() => connection.subscribe(() => {
    if (connection.get() !== 'online' || !onceBack.current || wantedEvent.get()) return
    wantedEvent.set(onceBack.current)
  }), [])
  /** Somebody was told already that it's being looked for. */
  const slowly = useRef(false)
  // Loading can take long, and whoever does something else meanwhile doesn't want to be taken away from it.
  useEffect(() => {
    const view = box.current!
    // A window that is open on a message stands in its row.
    const stop = (event: Event) => {
      if ((event.target as Element).closest('dialog')) return
      onceBack.current = null
      short.current = 0
      if (!wantedEvent.get()) return
      if (slowly.current) say('Stopped looking for that message.')
      wantedEvent.set(null)
    }
    for (const kind of ['wheel', 'touchmove', 'keydown']) view.addEventListener(kind, stop, { passive: true })
    return () => { for (const kind of ['wheel', 'touchmove', 'keydown']) view.removeEventListener(kind, stop) }
  }, [])
  useEffect(() => {
    // It can have been found and not be drawn yet.
    if (!wanted) return void (goTo.current || (back.current = null))
    if (back.current?.event === wanted) return
    // One from months ago takes a while, and what was said goes from the screen after some seconds.
    const looks = () => { slowly.current = true; say('Looking for that message…') }
    const [first, on] = [setTimeout(looks, 1500), setInterval(looks, 6000)]
    return () => { clearTimeout(first); clearInterval(on); slowly.current = false }
  }, [wanted])
  // They don't look for it any more, or it can't be had. The chat opens as it does for everybody else then, or
  // all that is new would count as read, far above what they see.
  useLayoutEffect(() => {
    if (wanted || !fresh) return
    setFresh(false)
    setAtEnd(false)
    setComes((n) => n + 1)
  }, [wanted, fresh])
  const [looked, setLooked] = useState(0)
  useEffect(() => {
    if (!wanted) return void (began.current = null)
    onceBack.current = null
    // A quote that was tapped a moment ago would take them back, and so would the line above what is new.
    jumping.current?.abort()
    setUnsure(false)
    const quietly = back.current?.event === wanted
    const at = shown.findIndex((item) => item.event === wanted)
    if (at >= 0) {
      const far = shown.length - at > DRAWN + MORE
      setTop(markOf(shown[far ? above(at, MORE) : Math.min(above(at, MORE), start)]))
      setBottom(far ? markOf(shown[at + DRAWN]) : undefined)
      setAtEnd(false)
      setFresh(false)
      setMissed(waiting(placeOf(shown, gotTo.current)))
      goTo.current = wanted
      tick((n) => n + 1)
      wantedEvent.set(null)
    } else if (items.some((item) => item.event === wanted)) {
      wantedEvent.set(null)
      if (!quietly) say('That message isn’t shown any more.')
    } else if (atStart) {
      // That this is the beginning can be known before the messages that came with it are here.
      // In a lively chat something changes all the time, and each time this begins anew.
      if (began.current?.event !== wanted) began.current = { event: wanted, at: performance.now() }
      const wait = setTimeout(() => {
        wantedEvent.set(null)
        if (!quietly) say('That message isn’t on this device.')
      }, began.current.at + 6000 - performance.now())
      return () => clearTimeout(wait)
    } else {
      // Look again afterwards. The messages can come before the loading is over, and then nothing
      // else changes that would start the next part.
      let current = true
      void loadOlder(room.id).then((through) => {
        if (!current) return
        if (through) setLooked((n) => n + 1)
        else {
          wantedEvent.set(null)
          if (!quietly && connection.get() !== 'online') onceBack.current = wanted
          if (!quietly) say(connection.get() === 'online' ? 'Older messages can’t be loaded right now.' : navigator.onLine ? 'The server can’t be reached. That message shows once it can.' : 'You’re offline. That message shows once you’re back.', 'error')
        }
      })
      return () => void (current = false)
    }
  }, [wanted, items, atStart, looked])

  const calls = useMemo(() => howCallsEnded(items, me, room.in_call, room.direct), [items, me, room.in_call, room.direct])

  // Whoever has read a message, or written one, has read those before it. Without the second,
  // the marks would go away as soon as someone answers: a mark stands at one message only.
  // It can be one that isn't shown any more: its time was over, or it's from someone who is blocked.
  // Its readers stand at the one before it then.
  const places = new Map(shown.map((item, index) => [item.id, index]))
  const readers = new Map<number, string[]>()
  let place = -1
  /** From where up to where: whoever came later never saw what stood there before. */
  const reads = new Map<number, number>()
  const cameAt = new Map<string, number>()
  for (const item of items) {
    const at = places.get(item.id)
    if (at !== undefined && isBubble(item)) place = at
    if (item.kind === 'membership' && item.person && ['Joined', 'Invited'].includes(item.change ?? '')) cameAt.set(item.person, place)
    // What someone wrote who is blocked says nothing about what they have read.
    // Nor does what was passed on from another chat, or waited for a connection.
    const wrote = item.own === false && !item.apart && !!item.event && !NOTES.includes(item.kind) && item.kind !== 'hidden'
    for (const user of [...(item.read_by ?? []), ...(wrote ? [item.sender] : [])]) reads.set(cameAt.get(user) ?? -1, Math.max(place, at ?? -1))
    if (!item.read_by?.length || place < 0) continue
    const others = readers.get(place)
    // The same list as before, or each row would be drawn again. Nobody counts as a reader of their own words.
    const its = at === place ? item.read_by : item.read_by.filter((user) => user !== shown[place].sender)
    readers.set(place, others ? [...new Set([...others, ...its])] : its)
  }

  const absent = useStore(absences)
  // Nothing came there any more after they left.
  const quietSince = room.over ? undefined : sinceThen(absent, shown.at(-1))
  const withheld = useWithheld(room.id, items)
  const { missing } = withheld
  // Once for all rows: each look goes through the messages from the beginning.
  const gaps = new Map<number | undefined, Missing[]>()
  for (const one of missing) {
    const at = leftOutBefore(shown, atStart, one)
    gaps.set(at, [...(gaps.get(at) ?? []), one])
  }
  const names = new Map<number | undefined, Withheld['renamed']>()
  for (const one of withheld.renamed) {
    const at = leftOutBefore(shown, atStart, { from: one.user, at: one.at })
    names.set(at, [...(names.get(at) ?? []), one])
  }
  const outOfSight = (atEnd && shown.length > 0) || start > 0

  // A screen reader says what comes from others, and nothing else that changes: the whole list would be
  // read out again when older messages load. It goes with the message.
  const [heard, setHeard] = useState(() => ({ old: arrived?.at ?? 0, id: '', several: 0 }))
  if (arrived && countsAsUnread(arrived) && arrived.at > heard.old && arrived.id !== heard.id) {
    // Several can come at once, after a break.
    setHeard({ old: arrived.at, id: arrived.id, several: shown.filter((item) => item.at > heard.old && countsAsUnread(item)).length })
  }
  const says = heard.id ? shown.find((item) => item.id === heard.id) : undefined
  /** Said before a window opened. When that closes, it isn't news any more. */
  const [spoken, setSpoken] = useState('')
  const silent = covered || hasWindow
  const isSaying = useRef('')
  useEffect(() => {
    if (silent) setSpoken(isSaying.current)
    else isSaying.current = heard.id
  }, [silent, heard.id])

  /** The server could say that somebody switched the timer off, while it goes on by what people signed. */
  const lastTimer = shown.findLast((item) => item.kind === 'state' && item.detail?.seconds !== undefined)
  /** Puts what somebody is busy with between the rows, where it stood: a row that the browser has to move stops its
   *  sound, and its window no longer lies over the others. It's one list, or the row would be made anew when its
   *  message comes back. */
  const withThoseAside = (list: ReactNode[]) => {
    for (const { item: before } of [...inUse.current.values()].sort((a, b) => b.item.at - a.item.at)) {
      // It can have been deleted meanwhile.
      // Its windows close by that, and say why.
      const item: Item = items.find((one) => one.event === before.event) ?? (goneAside.includes(before.event!) ? { ...before, kind: 'deleted' } : before)
      if (item.kind === 'hidden') continue
      if ((item.expires_at && item.expires_at <= now) || drawn.some((one) => one.event === item.event)) continue
      const day = new Date(item.at).toDateString()
      const next = drawn.findIndex((one) => one.at > item.at && (one.kind !== 'day' || new Date(one.at).toDateString() !== day))
      list.splice(next < 0 ? drawn.length : next, 0, (
        <Boundary key={rowOf(item)} instead={() => null}>{false}{false}{false}{false}<MessageRow item={item} aside room={room.id} direct={room.direct} over={Boolean(room.over)} writable={writable} me={me} nameOf={nameOf} called={called} firstOfGroup={false} lastOfGroup={false} twin={false} early={false} readBy={NOBODY} read quoteOver={Boolean(item.reply?.expires_at && item.reply.expires_at <= now)} onReply={reply} onEdit={edit} onJump={jump} /></Boundary>
      ))
    }
    return list
  }

  /** When this person was invited and came in. */
  const came = shown.filter((item) => item.kind === 'membership' && item.person === me && ['Invited', 'Joined', 'InvitationAccepted'].includes(item.change ?? '')).map((item) => item.at)
  return (
    <>
      <span className="unseen" role="status">{says && !silent && spoken !== heard.id && <span key={heard.id}>{`${heard.several > 1 ? `${heard.several} new messages. ` : ''}${called(says.sender, says.name)}: ${gist(says, me)}`}</span>}</span>
      <span className="unseen" role="status">{found}</span>
      <Busy.Provider value={busy}><div className="timeline" ref={box} onScroll={onScroll} tabIndex={0} role="log" aria-live="off" aria-label="Messages">
        <div className="timeline-inner">
          {/* It turns only while someone can see it: an animation costs battery, also out of sight. */}
          {atStart && start === 0 ? refused ? <p className="day"><span>The server doesn’t give this device what was written before.</span></p> : <Beginning room={room} /> : <span className={`older ${outOfSight || pauses ? 'spinner still' : 'spinner'}`} role="status" aria-label={outOfSight ? undefined : pauses ? 'Scroll up for older messages' : 'Loading older messages'} />}
          {withThoseAside(drawn.map((item, place) => {
            const index = start + place
            if (item.kind === 'day') return <Day key={item.id} at={item.at} away={between(absent, shown[index - 1], shown[index + 1])} />
            if (sameNotes.others.has(index)) return null
            if (NOTES.includes(item.kind)) return <Note key={item.id} item={item} all={sameNotes.first.get(index)} me={me} nameOf={nameOf} called={called} title={room.name} timer={item === lastTimer ? timer : undefined} />
            const before = shown[index - 1]
            const after = shown[index + 1]
            const together = (other?: Item) => Boolean(other && other.sender === item.sender && isBubble(other) && Math.abs(other.at - item.at) < 300_000)
            const begins = keyOf(item) === newLine
            const leftOut = gaps.get(index) ?? []
            return (
              <Boundary key={rowOf(item)} instead={() => <div className="note">A message that can’t be shown</div>}>{names.has(index) && <Renamed all={names.get(index)!} />}{leftOut.length > 0 && <LeftOut all={leftOut} me={me} called={called} />}{item.event && isBubble(item) && <Doubts about={item} {...withheld} me={me} called={called} />}{begins && <div className="new-line"><span>New</span></div>}<MessageRow
                item={item}
                room={room.id}
                direct={room.direct}
                over={Boolean(room.over)}
                writable={writable}
                me={me}
                nameOf={nameOf}
                called={called}
                firstOfGroup={begins || !together(before)}
                lastOfGroup={!together(after)}
                twin={same.has(item.sender)}
                early={item.kind === 'undecryptable' && came.some((at) => item.at > at - 3000 && item.at < at + 30_000)}
                readBy={readers.get(index) ?? NOBODY}
                read={[...reads].some(([from, to]) => index > from && index <= to)}
                ended={calls.get(item.id)}
                quoteOver={Boolean(item.reply?.expires_at && item.reply.expires_at <= now)}
                onReply={reply}
                onEdit={edit}
                onJump={jump}
              /></Boundary>
            )
          }))}
          {until === shown.length && <>
            {quietSince && <Away {...quietSince} />}
            <Renamed all={names.get(shown.length) ?? []} />
            <LeftOut all={gaps.get(shown.length) ?? []} me={me} called={called} />
          </>}
        </div>
      </div></Busy.Provider>
      {!atEnd && (
        <button type="button" className="to-end" onClick={down} aria-label={missed ? `${missed === 1 ? '1 new message' : `${missed} new messages`}, go to the end` : 'Go to the end'}>
          <ArrowDown size={18} aria-hidden />{missed > 0 && <span className="badge">{missed}</span>}
        </button>
      )}
    </>
  )
}

/** Where the messages begin that nobody has read here, or -1. The oldest can be missing on this device, or
 *  still be loading on a slow one. Then it's the first one that's there: at the end, all would count as read. */
function firstNew(shown: Item[], unread: number) {
  if (!unread || unread > NEW_AT_MOST) return -1
  let left = unread
  const first = shown.findLastIndex((item) => countsAsUnread(item) && !--left)
  return first < 0 ? shown.findIndex(countsAsUnread) : first
}

/** How many messages that have disappeared the app loads in a row while it looks for older ones to show. */
const GONE_AT_ONCE = 200
/** How long a chat that has begun at its end waits for the first of the new messages. */
const NEW_COMES_WITHIN = 15_000

/** What a message is called for good. Its `id` is another one after the chat was loaded anew. */
const keyOf = (item: Item) => item.event ?? item.id
type Mark = { key: string; at: number }
const markOf = (item?: Item): Mark | undefined => item && { key: keyOf(item), at: item.at }
/** Where a message stands, or the one before it when it isn't shown any more. */
function placeOf(shown: Item[], mark?: Mark) {
  if (!mark) return -1
  const at = shown.findLastIndex((item) => keyOf(item) === mark.key)
  return at < 0 ? shown.findLastIndex((item) => item.event && item.at <= mark.at) : at
}

type Row = { row: HTMLElement; at: number; event?: string }
type Place = { height: number; top: number; rows: Row[]; first?: string | null }
/** Where someone reads: the messages at the top of what they see. The first can go, when its time is over. */
/** One that is only kept for the window on it stands nowhere. */
const isIn = ({ row }: { row: HTMLElement }) => row.isConnected && !row.classList.contains('aside')
function placeIn(view: HTMLElement): Place {
  const all = view.querySelectorAll<HTMLElement>('.message:not(.aside)')
  const top = view.scrollTop
  // Where a row stands is counted from whatever is placed around both.
  const sees = top + (all[0]?.offsetParent === view ? 0 : view.offsetTop)
  let [from, to] = [0, all.length]
  while (from < to) {
    const middle = (from + to) >> 1
    if (all[middle].offsetTop + all[middle].offsetHeight > sees) to = middle
    else from = middle + 1
  }
  const rows = [...all].slice(from, from + 6).map((row) => ({ row, at: row.offsetTop, event: row.dataset.event }))
  return { height: view.scrollHeight, top, rows }
}

/** How many messages are drawn at the end of a chat, and how many more at a time while scrolling back. */
const DRAWN = 120
const MORE = 60
const NOBODY: string[] = []
const NOTES = ['membership', 'state', 'profile']

function Beginning({ room }: { room: RoomSummary }) {
  const keys = useStore(app).protection?.key_exchange
  return (
    <div className="beginning">
      <Avatar name={room.name} seed={room.contact ?? room.id} url={room.avatar} size={76} />
      <h2>{room.name}</h2>
      {room.encrypted && <p>Only the people in this chat can open its messages and calls. The server can’t. Keeping them now to break them with a quantum computer later isn’t expected to work either.</p>}
      {room.encrypted && <span className="seal"><Mark size={16} /> {keys ? `Keys from ${keys}` : 'Post-quantum encrypted'}</span>}
    </div>
  )
}
