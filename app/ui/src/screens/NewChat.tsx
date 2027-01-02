import { ArrowRight, Check, Search, Users, X } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { Avatar, Button, Dialog, Empty, Field, onEnter, Row } from '../parts/basics'
import { code, isForNow, run, words } from '../engine'
import { isAt, shortName } from '../format'
import { asWritten, isCalled } from '../names'
import { app, connection, isOfTheLock, openChat, rooms, say, useStore } from '../store'
import { closedByApp } from '../system'
import { CLOSED } from '../phase'
import type { Person } from '../types'

/** Who fits, or nobody known yet, and why the server didn't say. */
export function usePeople(query: string, without: Person[] = []) {
  const [people, setPeople] = useState<Person[] | null>(null)
  const [lost, setLost] = useState<string | null>(null)
  const [asks, setAsks] = useState(false)
  const [again, setAgain] = useState(0)
  const online = useStore(connection)
  const [more, setMore] = useState(false)
  /** Who else “@ann” can be, next to an Anna who stands there. */
  const [other, setOther] = useState<string | null>(null)
  const known = useStore(rooms)
  const order = useRef<string[]>([])
  const wanted = asWritten(query.replace(/[\u200e\u200f\u202a-\u202e\u2066-\u2069]/g, ''))
  /** People there's a chat with already. Whoever has two chats with someone still knows one person. */
  const friends = () => {
    const people = new Map<string, Person>()
    for (const { contact, invited, name, avatar } of known ?? []) if (contact && !invited && !people.has(contact)) people.set(contact, { user_id: contact, name, avatar })
    for (const { user_id } of without) people.delete(user_id)
    // In the order of when the window opened. Otherwise whoever writes now takes the place of another one under the finger.
    for (const id of people.keys()) if (!order.current.includes(id)) order.current.push(id)
    return order.current.flatMap((id) => people.get(id) ?? [])
  }
  useEffect(() => {
    // Nobody writes to those whom they've blocked. Who looks for one by name finds them.
    if (!wanted) setPeople(friends().filter(({ user_id }) => !known?.some((room) => room.contact === user_id && room.blocked)))
  }, [wanted, known, without.length])
  // The chats change with every message that arrives, and nobody is looked for again because of that.
  const wasOnline = useRef(online)
  /** After how long it's asked again. */
  const noAnswer = useRef(0)
  useEffect(() => {
    const isBack = wasOnline.current !== online
    wasOnline.current = online
    if (!lost || online !== 'online' || !(isBack || noAnswer.current)) return
    // The connection can be back before the request on the broken one has given up.
    const wait = setTimeout(() => setAgain((times) => times + 1), isBack ? 0 : noAnswer.current)
    return () => clearTimeout(wait)
  }, [online, lost])
  useEffect(() => {
    setLost(null)
    setOther(null)
    setAsks(!!wanted)
    if (!wanted) return
    let current = true
    // The answer can take long, or never come. Until then nobody stands here who wasn't looked for,
    // or they'd be written to by mistake.
    const sought = friends().filter(({ user_id, name }) => (name && isCalled(wanted, name)) || isAt(wanted, user_id))
    const meanwhile = sought.length ? sought : null
    setPeople(meanwhile)
    const wait = setTimeout(async () => {
      try {
        const { people, more } = await run<{ people: (Person & { guess?: boolean })[]; more?: boolean }>('people.search', { query: wanted })
        // The server only knows how a name begins, and tells accents apart.
        if (current) setMore(!!more)
        // “@zo” can be the beginning of somebody who stands there already, and then nobody guesses who else it is.
        // Whoever is in the group already doesn't count: only the guess is left then.
        const stands = [...sought, ...people.filter(({ user_id, guess }) => !guess && !sought.some((one) => one.user_id === user_id))]
        const guess = people.find((one) => one.guess && !sought.some(({ user_id }) => user_id === one.user_id))
        const others = stands.some(({ user_id }) => !without.some((one) => one.user_id === user_id))
        if (current) setPeople(guess && !others ? [...stands, guess] : stands)
        if (current) setOther(guess && others ? guess.user_id : null)
        if (current) setAsks(false)
      } catch (error) {
        // Without an answer nobody can say that nobody was found.
        if (current) setAsks(false)
        noAnswer.current = code(error) === 'offline' ? 3000 : isForNow(error) ? 15_000 : 0
        if (current) setLost(code(error) === 'offline' ? `${words(error)} The search starts again by itself once there’s a connection.` : isForNow(error) ? `${words(error).replace(/ Try again later\.$| Wait a little and try again\.$/, '')} The search starts again by itself in a moment.` : words(error))
      }
    }, 250)
    return () => {
      current = false
      clearTimeout(wait)
    }
  }, [wanted, again])
  return { people, lost, asks, more: more && !!wanted, other: wanted ? other : null }
}

/** Nobody has to find out that only the whole address leads to somebody whose name begins like another one. */
export const SomebodyElse = ({ user }: { user: string | null }) => user && <p className="small-print">Somebody else? Type the whole address: {user}</p>

/** In the place of the people, while none are there. */
export function NobodyYet({ people, lost }: { people: Person[] | null; lost: string | null }) {
  if (lost && !people?.length) return <Empty title={/ is on another server\./.test(lost) ? 'You can’t write to this person' : 'The search didn’t work'}>{lost}</Empty>
  // Those who stand there are from this device. The one who is looked for may be missing.
  if (lost) return <p className="small-print">The search on the server didn’t work: {lost}</p>
  return people ? null : <span className="spinner" role="status" aria-label="Looking for people" />
}

/** For whoever can't see them come. */
export function Said({ people, lost, query, more }: { people: Person[] | null; lost: string | null; query: string; more?: boolean }) {
  const found = !query.trim() || !people ? '' : lost ?? (people.length ? `${people.length} ${people.length === 1 ? 'person' : 'people'} found${more ? ', and there are more' : ''}` : 'Nobody found')
  return <span className="unseen" role="status">{found}</span>
}

export function PersonRow({ person, end, disabled, onClick }: { person: Person; end?: React.ReactNode; disabled?: boolean; onClick?: (event: React.MouseEvent<HTMLElement>) => void }) {
  const name = person.name ?? shortName(person.user_id)
  const row = <>
    <Avatar name={name} seed={person.user_id} url={person.avatar} size={40} />
    <span><b>{name}</b><small>{person.user_id}</small></span>
    {end}
  </>
  // A button that does nothing is one that a keyboard stops at for nothing.
  return onClick ? <button type="button" className="person" disabled={disabled} onClick={onClick}>{row}</button> : <div className="person">{row}</div>
}

/** Whether the one who was found is the one who was typed, and not somebody whose name begins the same. */
const isMeant = (query: string, { user_id }: Person) => {
  const typed = query.trim().toLowerCase().replace('＠', '@')
  return typed.includes(user_id.slice(1).toLowerCase()) || typed === `@${shortName(user_id)}`.toLowerCase()
}

/** A group that somebody was putting together when the window went, and nobody had said that it's over. */
let unfinished: { group: Person[]; name: string } | null = null
// It names people, and nothing of them stays here while the app is locked.
app.subscribe(() => { if (CLOSED.includes(app.get().phase)) unfinished = null })

export function NewChat({ onClose }: { onClose: () => void }) {
  const [query, setQuery] = useState('')
  const [group, setGroup] = useState<Person[] | null>(unfinished?.group ?? null)
  const [naming, setNaming] = useState(false)
  const [name, setName] = useState(unfinished?.name ?? '')
  const [busy, setBusy] = useState<string | null>(null)
  const [problem, setProblem] = useState<string | null>(null)
  const { people, lost, asks, more, other } = usePeople(query)
  const me = useStore(app).user_id
  const server = useStore(app).user_id?.split(':').slice(1).join(':')

  const closed = useRef(false)
  useEffect(() => {
    closed.current = false
    unfinished = null
    return () => void (closed.current = true)
  }, [])
  const keep = () => { unfinished = group && group.length > 1 ? { group, name } : null }
  /** A press beside the window, “Back”, a call or a notification. What was picked is there again the next time. */
  const aside = () => {
    if (naming && !closedByApp() && !busy) return setNaming(false)
    if (!busy) keep()
    onClose()
  }
  async function go(id: string, command: string, args: object) {
    if (busy) return
    setBusy(id)
    setProblem(null)
    try {
      const { room } = await run<{ room: string }>(command, args)
      // The chat is in the list then.
      if (closed.current) return
      onClose()
      void openChat(room)
    } catch (error) {
      const said = code(error) === 'not_found' ? 'Nobody has that address.' : words(error)
      if (closed.current) {
        if (app.get().phase === 'ready' && id === 'group') keep()
        return isOfTheLock(error) ? undefined : say(said, 'error')
      }
      setProblem(said)
      setBusy(null)
    }
  }
  /** For whoever can't see the names above the list. */
  const [told, setTold] = useState('')
  const toggle = (person: Person) => {
    if (person.user_id === me) return setProblem('That’s your own address. You’re in the group anyway.')
    setProblem(null)
    setQuery('')
    const out = group!.some((one) => one.user_id === person.user_id), many = group!.length + (out ? -1 : 1)
    setTold(`${person.name ?? shortName(person.user_id)} ${out ? 'taken out' : 'added'}, ${many} chosen`)
    if (!matchMedia('(pointer: coarse)').matches) document.querySelector<HTMLElement>('.dialog input[type=search]')?.focus()
    setGroup((all) => (all!.some((one) => one.user_id === person.user_id) ? all!.filter((one) => one.user_id !== person.user_id) : [...all!, person]))
  }
  /** With the keyboard, when it's clear who is meant. */
  const only = (before = false) => {
    // Whoever pastes an address and presses Enter at once doesn't wait for the answer.
    // A name can bring up somebody else, and they'd be written to without having stood there.
    early.current = asks && !people?.length && /[@＠:]/.test(query) ? query : null
    if (!query.trim() || busy || lost || more || people?.length !== 1) return
    const [person] = people
    // Of other words somebody has to see first who was found.
    if (before && !isMeant(query, person)) return
    void (group ? toggle(person) : go(person.user_id, 'rooms.start_chat', { user: person.user_id }))
  }
  const early = useRef<string | null>(null)
  useEffect(() => { if (!asks && early.current !== null) (early.current === query ? only(true) : (early.current = null)) }, [asks, query])
  const create = () => name.trim() && !busy && go('group', 'rooms.start_group', { name, people: group!.map((one) => one.user_id) })

  if (group && naming) {
    return (
      <Dialog title="Name the group" onClose={onClose} onAside={aside} footer={
        <>
          <Button look="plain" disabled={!!busy} onClick={() => setNaming(false)}>Back</Button>
          <Button look="main" disabled={!name.trim()} busy={busy === 'group'} onClick={create}>Create group</Button>
        </>
      }>
        <Field label="Group name" hint="The server can see the name and who is in the group, but no message." error={problem}>
          {(id) => <input id={id} value={name} onChange={(event) => { setProblem(null); setName(event.target.value) }} onKeyDown={onEnter(create)} maxLength={80} autoFocus />}
        </Field>
      </Dialog>
    )
  }
  return (
    <Dialog title={group ? 'New group' : 'New chat'} onClose={onClose} onAside={aside} footer={group && (
      <Button look="main" wide disabled={!group.length || !!busy} onClick={() => { setProblem(null); setNaming(true) }}>Next <ArrowRight size={17} aria-hidden /></Button>
    )}>
      <div className="search">
        <Search size={17} aria-hidden />
        <input type="search" value={query} onChange={(event) => { setProblem(null); setQuery(event.target.value) }} onKeyDown={onEnter(only)} placeholder={`Name or @name:${server ?? 'server'}`} aria-label="Find people" autoFocus autoCapitalize="none" autoCorrect="off" spellCheck={false} />
      </div>
      {group && group.length > 0 && (
        <div className="picked">
          {group.map((person) => {
            // Two with the same name look the same here.
            const name = person.name && group.some((one) => one !== person && one.name === person.name) ? `${person.name} (${shortName(person.user_id)})` : person.name ?? shortName(person.user_id)
            return (
              <button key={person.user_id} type="button" onClick={() => toggle(person)} aria-label={`Remove ${name}`}>
                {name} <X size={14} aria-hidden />
              </button>
            )
          })}
        </div>
      )}
      {problem && <p className="field-error" role="alert">{problem}</p>}
      {!group && <Row icon={Users} title="New group" onClick={busy ? undefined : () => { setProblem(null); setGroup([]) }} />}
      <Said people={people} lost={lost} query={query} more={more} />
      {group && <span className="unseen" role="status">{told}</span>}
      <div className="people">
        {people?.map((person) => (
          <PersonRow
            key={person.user_id}
            person={person}
            // A second one would be made without a word, or thrown away when the first is there.
            disabled={!!busy && busy !== person.user_id}
            onClick={() => (group ? toggle(person) : go(person.user_id, 'rooms.start_chat', { user: person.user_id }))}
            end={busy === person.user_id ? <span className="spinner" /> : group?.some((one) => one.user_id === person.user_id) ? <Check size={18} className="accent-text" aria-label="Chosen" /> : null}
          />
        ))}
        {more && !!people?.length && <p className="small-print">There are more. Type more of the name to see them.</p>}
        <SomebodyElse user={other} />
        <NobodyYet people={people} lost={lost} />
        {people?.length === 0 && !lost && (query.trim() ? <Empty title="Nobody found">Only people you share a chat with are found by name. For anybody else, type @ and their username, or paste the full address.</Empty> : <Empty title="Who do you want to write to?">Type @ and their username, or paste an address like @name:{server}. Names only find people you already share a chat with.</Empty>)}
      </div>
    </Dialog>
  )
}
