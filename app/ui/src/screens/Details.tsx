import { Ban, Camera, Crown, Hourglass, LogOut, MessageCircle, Pencil, ShieldAlert, ShieldCheck, ShieldQuestion, UserPlus, UserMinus, X } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { arrows, Avatar, Button, Confirm, Dialog, Empty, Field, IconButton, Menu, NotLoaded, onEnter, Row, useChooser } from '../parts/basics'
import { call, leaveCall } from '../call'
import { code, isForNow, run, words } from '../engine'
import { CLOSED } from '../phase'
import { people, disappearChoices, keysMissing, disappearWords, exactly, shortName } from '../format'
import { portrait } from '../media'
import { byName, folded } from '../names'
import { app, attempt, identities, inviteLeft, isGoingOut, isOfTheLock, leaving, openChat, openRoom, say, underWay, stillWaits, useStore } from '../store'
import type { Keys, Person, RoomInfo, RoomSummary } from '../types'
import { NobodyYet, PersonRow, Said, SomebodyElse, usePeople } from './NewChat'

/** Each brings its picture along, and in a group of two thousand that's a day's worth of data. */
const MANY = 60

export function useContact(user: string | undefined) {
  const [contact, setContact] = useState<{ known: boolean; verified: boolean; different?: boolean; changed: boolean; keys: Keys | null; compared_before: boolean; confirmed_at?: number | null } | null>(null)
  const seen = useStore(identities)
  useEffect(() => {
    if (!user) return
    // An answer from before the last news knows less.
    let current = true
    run('trust.contact', { user }).then((now) => { if (current) setContact(now) }, () => {})
    return () => { current = false }
  }, [user, seen])
  return contact
}

export function Details({ room, info, problem, onChange, onClose }: { room: RoomSummary; info: RoomInfo | null; /** Why there’s nothing to show. */ problem?: string; onChange: () => Promise<void>; onClose: () => void }) {
  const [asked, setAsked] = useState(false)
  const [all, setAll] = useState(false)
  /** Who is looked for in a large group. */
  const [wanted, setWanted] = useState('')
  const [asking, show] = useState<null | 'leave' | Person | { blocks: Person } | { steps: Person } | 'block' | 'rename' | 'invite' | 'timer'>(null)
  /** Counts the windows, because the same one can be opened twice. */
  const opened = useRef(0)
  const setAsking = (window: typeof asking) => {
    opened.current++
    show(window)
  }
  const [menu, setMenu] = useState<{ person: Person; x: number; y: number } | null>(null)
  const picture = useRef<HTMLInputElement>(null)
  const [looksFor, found] = useChooser()
  /** What is on its way to the server. A picture can take a minute, and the time for messages doesn't wait for that. */
  const [picturing, setPicturing] = useState(false)
  const [timing, setTiming] = useState<number | null>(null)
  // Whoever wrote something and left can still be blocked.
  const other = info?.direct ? (info.people.find((person) => !person.me) ?? (room.contact ? { user_id: room.contact, name: room.name } as Person : undefined)) : undefined
  const contact = useContact(other?.user_id)
  // The keyboard goes where the eyes go, and back again.
  const panel = useRef<HTMLElement>(null)
  const [before] = useState(() => document.activeElement as HTMLElement | null)
  useEffect(() => {
    panel.current?.focus()
    return () => void (before?.isConnected && document.activeElement === document.body && before.focus())
  }, [Boolean(info)])
  // Whoever was just removed had it, and their row is gone.
  useEffect(() => { if (!asking && !menu && document.activeElement === document.body) panel.current?.focus() }, [asking, menu])
  if (!info) {
    return (
      <aside ref={panel} tabIndex={-1} className="details" aria-label="Chat details" onKeyDown={(event) => event.key === 'Escape' && onClose()}>
        <header><h2>{room.direct ? 'Contact' : 'Group'}</h2><IconButton icon={X} label="Close details" onClick={onClose} /></header>
        {problem ? <NotLoaded problem={problem} again={() => void onChange()} /> : <span className="spinner" role="status" aria-label="Loading details" />}
      </aside>
    )
  }

  const gone = info.direct || room.over
  const isWanted = (person: Person) => wanted.trim().split(/\s+/).every((word) => ` ${folded(person.name ?? '')} ${folded(person.user_id)}`.includes(folded(word)))
  const everyone = info.people.filter(isWanted).sort((a, b) => Number(b.admin) - Number(a.admin) || byName(a.name ?? shortName(a.user_id), b.name ?? shortName(b.user_id)))
  const change = async (args: object) => {
    const changed = await attempt(run('rooms.change', { room: room.id, ...args }).then(() => true))
    await onChange()
    return changed
  }
  /** An answer that comes late closes its own window, and not the one that was opened after it. */
  const mine = opened.current
  const over = () => void (opened.current === mine && setAsking(null))
  const heir = info.people.find((one) => one.user_id === info.heir)
  const leave = async (blocked = false) => {
    leaving.add(room.id)
    // The server can take minutes, and they would be heard there until then.
    if (call.get()?.room === room.id) void leaveCall()
    let later = false, tried = false
    const left = await attempt(run('rooms.leave', { room: room.id, ...(blocked || info.direct || gone ? {} : { heir: heir?.user_id ?? null }) }).then(() => true, (error) => {
      // What the window says isn’t right any more.
      if (code(error) === 'heir_changed') void onChange()
      // It can go long after this, and then it was still this person who wanted it.
      const goes = code(error) === 'leaves_later'
      tried = code(error) === 'offline' || (blocked && isForNow(error))
      later = goes || (blocked && tried)
      if (!later) throw error
      // The engine deletes it as soon as it can.
      say(blocked ? `${info.name} is blocked. This chat goes as soon as there’s a connection.` : `You leave “${info.name}” as soon as there’s a connection.`)
      if (goes && openRoom.get() === room.id) openRoom.set(null)
      return false
    }))
    // It can have got through with its answer lost. After a minute they stayed, and hear of it when somebody removes them.
    if (!later) setTimeout(() => leaving.delete(room.id), tried ? 60_000 : 5000)
    // On a bad line they can be in another chat by now.
    if (left && openRoom.get() === room.id) openRoom.set(null)
    over()
  }
  const setRole = async (person: Person, admin: boolean) => {
    await underWay('Changing who is an admin…', run('rooms.set_role', { room: room.id, user: person.user_id, admin }))
    await onChange()
  }

  return (
    <aside ref={panel} tabIndex={-1} className="details" aria-label="Chat details" onKeyDown={(event) => event.key === 'Escape' && !asking && !menu && onClose()}>
      <header><h2>{info.direct ? 'Contact' : 'Group'}</h2><IconButton icon={X} label="Close details" onClick={onClose} /></header>
      <div className="details-scroll">
        <div className="details-head">
          <span className="with-camera" data-verified={Boolean(other && contact?.verified)}>
            <Avatar name={info.name} seed={room.contact ?? room.id} url={room.avatar} size={96} />
            {!info.direct && info.can.rename && <IconButton icon={Camera} label="Change the picture" look="camera" size={16} busy={picturing} onClick={() => looksFor(picture.current)} />}
            <input ref={picture} type="file" accept="image/*" hidden onChange={async (event) => {
              const file = event.target.files?.[0]
              found()
              // Or choosing the same one again, after it didn't work out, would say nothing.
              event.target.value = ''
              if (!file) return
              setPicturing(true)
              const ready = await attempt(portrait(file))
              if (ready) await change(ready)
              setPicturing(false)
            }} />
          </span>
          {!info.direct && info.can.rename && room.avatar && <button type="button" className="link" disabled={picturing} onClick={async () => { setPicturing(true); await change({ picture: '' }); setPicturing(false) }}>Remove the picture</button>}
          <h3>{info.name}{!info.direct && info.can.rename && <IconButton icon={Pencil} label="Rename" size={15} onClick={() => setAsking('rename')} />}</h3>
          {other && <p className="mono">{other.user_id}</p>}
        </div>

        {other && (
          <section className="card">
            <Checked contact={contact} verified={other.verified} different={other.different} name={other.name ?? shortName(other.user_id)} asked={asked} compare={async () => { setAsked(true); await attempt(run('trust.verify', { user: other.user_id })); setAsked(false) }} />
          </section>
        )}
        <section className="card">
          <Row icon={Hourglass} title="Disappearing messages" hint={disappearWords(info.disappearing)} onClick={info.can.set_disappearing ? () => setAsking('timer') : undefined} />
        </section>

        {!info.direct && (
          <section>
            <h4>{people(info.complete === false ? Math.max(room.people, info.people.length) : info.people.length, room.over)}</h4>
            {info.complete === false && <p className="small-print" role="status">Not everybody is shown yet. The others are still on their way.</p>}
            {info.can.invite && <Row icon={UserPlus} title="Add people" onClick={() => setAsking('invite')} />}
            {(info.people.length > MANY || wanted) && <div className="search"><input type="search" value={wanted} onChange={(event) => setWanted(event.target.value)} placeholder="Name or address" aria-label="Find somebody in this group" autoCapitalize="none" /></div>}
            {wanted.trim() && !everyone.length && <p className="small-print">Nobody here is called that.</p>}
            {everyone.slice(0, all ? undefined : MANY).map((person) => (
              <PersonRow
                key={person.user_id}
                person={person}
                end={<span className="person-tags">{person.different ? <ShieldAlert size={15} aria-label="The pictures were different" /> : person.verified && <ShieldCheck size={15} aria-label="Verified" />}{person.blocked ? <small>Blocked</small> : person.invited ? <small>Invited</small> : person.admin ? <small>Admin</small> : null}</span>}
                onClick={person.me && !(person.admin && !person.role_stays && info.people.some((one) => one.admin && !one.me && !one.invited)) ? undefined : (event) => {
                  // Not the one that has the focus: a click gives it to nobody on a Mac.
                  const box = event.currentTarget.getBoundingClientRect()
                  setMenu({ person, x: box.right - 40, y: box.bottom })
                }}
              />
            ))}
            {!all && everyone.length > MANY && <Row title={`Show all ${everyone.length}`} onClick={() => setAll(true)} />}
          </section>
        )}
        <section className="card">
          {other && room.blocked && <Row icon={Ban} title={`Unblock ${other.name ?? shortName(other.user_id)}`} onClick={async () => { await underWay('Unblocking…', run('people.block', { user: other.user_id, on: false })); await onChange() }} />}
          {other && !room.blocked && <Row icon={Ban} title={`Block ${other.name ?? shortName(other.user_id)}`} danger onClick={() => setAsking('block')} />}
          <Row icon={LogOut} title={gone ? 'Delete chat' : 'Leave group'} danger onClick={() => setAsking('leave')} />
        </section>
      </div>

      {menu && (
        <Menu at={menu} onClose={() => setMenu(null)} entries={menu.person.me ? [{ icon: Crown, label: 'No longer be admin', run: () => setAsking({ steps: menu.person }) }] : [
          { icon: MessageCircle, label: 'Send a message', run: async () => {
            // On a bad line they can be in another chat by the time there is one.
            const waits = stillWaits()
            const made = await underWay('Opening the chat…', run<{ room: string }>('rooms.start_chat', { user: menu.person.user_id }))
            if (made && waits()) void openChat(made.room)
          } },
          { icon: ShieldCheck, label: 'Verify', run: () => void underWay(`Asking ${menu.person.name ?? shortName(menu.person.user_id)} to compare pictures…`, run('trust.verify', { user: menu.person.user_id })) },
          info.can.set_roles && !menu.person.role_stays && (menu.person.admin || !menu.person.invited) ? { icon: Crown, label: menu.person.admin ? 'No longer admin' : 'Make admin', run: () => setAsking({ steps: menu.person }) } : null,
          info.can.remove && !menu.person.admin ? { icon: UserMinus, label: menu.person.invited ? 'Take back the invitation' : 'Remove from group', danger: true, run: () => setAsking(menu.person) } : null,
          menu.person.blocked
            ? { icon: Ban, label: 'Unblock', run: async () => { await underWay('Unblocking…', run('people.block', { user: menu.person.user_id, on: false })); await onChange() } }
            : { icon: Ban, label: 'Block', danger: true, run: () => setAsking({ blocks: menu.person }) },
        ]} />
      )}
      {asking === 'leave' && (
        <Confirm title={gone ? 'Delete this chat?' : 'Leave this group?'} action={gone ? 'Delete' : 'Leave'} danger onDone={(yes) => (yes ? leave() : setAsking(null))}>
          <p>{room.over || (info.direct && room.left) ? 'It goes from your devices.' : info.direct ? info.people.some((one) => one.invited) ? 'It goes from your devices. The other person hasn’t accepted yet, and the invitation goes too.' : 'It goes from your devices. The other person keeps their copy, sees that you left, and can’t write to you there any more.' : `You won’t get new messages from it, and it goes from your devices.${info.people.length > 1 && info.people.every((one) => one.me || one.invited) ? ' Nobody else has accepted yet, and the invitations go too.' : ''}`}{heir && ` You’re its only admin, so ${heir.name ? `${heir.name} (${heir.user_id})` : heir.user_id} becomes one.`}</p>
        </Confirm>
      )}
      {asking === 'block' && other && (
        <Confirm title={`Block ${other.name ?? shortName(other.user_id)}?`} action="Block" danger onDone={async (yes) => {
          if (!yes) return setAsking(null)
          // The chat goes only when they are blocked. Or they'd write again, and nobody expects it.
          if (await attempt(run('people.block', { user: other.user_id, on: true }).then(() => true))) await leave(true)
          else over()
        }}>
          <p>You won’t see messages or invitations from them, and they can’t call you. This chat goes from your devices, and it doesn’t come back when you unblock them in Settings.</p>
          <p>They aren’t told that you blocked them, but they see that you left this chat. In groups that you’re both in, they still see what you write and what you’ve read, and in calls there they hear and see you. If they’re an admin there, you still see what they call the group and the picture they give it.</p>
        </Confirm>
      )}
      {asking && typeof asking === 'object' && 'steps' in asking && (
        <Confirm title={asking.steps.me ? 'No longer be admin?' : asking.steps.admin ? `Is ${asking.steps.name ?? shortName(asking.steps.user_id)} no longer an admin?` : `Make ${asking.steps.name ?? shortName(asking.steps.user_id)} an admin?`} action={asking.steps.me ? 'Give it up' : asking.steps.admin ? 'No longer admin' : 'Make admin'} onDone={async (yes) => {
          if (yes) await setRole(asking.steps, !asking.steps.admin)
          over()
        }}>
          <p>{asking.steps.me ? 'Only another admin can make you one again.' : asking.steps.admin ? <><span className="mono">{asking.steps.user_id}</span> can’t add or remove people then, or change anything about this group.</> : <><span className="mono">{asking.steps.user_id}</span> can then add and remove people, and change everything about this group. An admin can’t always take that back.</>}</p>
        </Confirm>
      )}
      {asking && typeof asking === 'object' && 'blocks' in asking && (
        <Confirm title={`Block ${asking.blocks.name ?? shortName(asking.blocks.user_id)}?`} action="Block" danger onDone={async (yes) => {
          if (yes) {
            await attempt(run('people.block', { user: asking.blocks.user_id, on: true }))
            await onChange()
          }
          over()
        }}>
          <p>You won’t see messages or invitations from <span className="mono">{asking.blocks.user_id}</span>, here or anywhere else, and they can’t call you. You can unblock them here or in Settings. What they write until then doesn’t come later.</p>
          <p>They aren’t told that you blocked them. They stay in the group, still see what you write in it and what you’ve read, and hear and see you in its calls. A chat that you two have alone stays in your list until you leave it.</p>
        </Confirm>
      )}
      {asking && typeof asking === 'object' && 'user_id' in asking && asking.invited && !(info.people.find((one) => one.user_id === asking.user_id)?.invited ?? true) ? (
        <Confirm title={`${asking.name ?? shortName(asking.user_id)} is in the group now`} action="OK" onDone={over}>
          <p>They accepted the invitation a moment ago. You can still remove them in the list of people.</p>
        </Confirm>
      ) : asking && typeof asking === 'object' && 'user_id' in asking && (
        <Confirm title={asking.invited ? `Take back the invitation to ${asking.name ?? shortName(asking.user_id)}?` : `Remove ${asking.name ?? shortName(asking.user_id)}?`} action={asking.invited ? 'Take it back' : 'Remove'} danger onDone={async (yes) => {
          if (yes) {
            await attempt(run('rooms.remove', { room: room.id, user: asking.user_id, invitation: Boolean(asking.invited) }).catch((error) => {
              if (code(error) !== 'removed_later') throw error
              say(`${asking.name ?? shortName(asking.user_id)} gets nothing from you any more. The others still send to them until you have a connection.`)
            }))
            await onChange()
          }
          over()
        }}>
          <p><span className="mono">{asking.user_id}</span> {asking.invited ? <>can’t join {info.name} any more, and everyone in it sees that you took the invitation back. What was written since they were invited they may have read.</> : <>gets no new messages from {info.name}, and everyone in it sees that you removed them.</>}</p>
        </Confirm>
      )}
      {asking === 'rename' && <Rename now={info.name} onDone={async (name) => { if (!name || (await change({ name }))) over() }} />}
      {asking === 'timer' && (
        <Dialog title="Disappearing messages" onClose={() => setAsking(null)}>
          <p>New messages go from everyone’s devices this long after they were sent, read or not, or once Nacre runs there again. The server keeps the locked text about a day longer, or until your app runs again, and locked files until it deletes them anyway. If you leave or delete the chat before, that counts for the text, too. Someone can still keep a copy: a screenshot, a forwarded message, or a notification.</p>
          <div className="choices" role="radiogroup" aria-label="Keep messages for" onKeyDown={arrows}>
            {disappearChoices.map(([seconds, label]) => (
              <button key={seconds} type="button" role="radio" aria-checked={(info.disappearing ?? 0) === seconds} disabled={timing !== null} aria-busy={timing === seconds} onClick={async () => {
                // Everybody would read that it was changed.
                if ((info.disappearing ?? 0) === seconds) return over()
                setTiming(seconds)
                await change({ disappearing: seconds })
                setTiming(null)
                over()
              }}>{timing === seconds && <span className="spinner" aria-hidden />} {label}</button>
            ))}
          </div>
        </Dialog>
      )}
      {asking === 'invite' && <Invite room={room.id} already={info.people} onClose={async () => { over(); await onChange() }} />}
    </aside>
  )
}

/** Whether the user compared pictures with this person, and whether they can. */
function Checked({ contact, verified, different, name, asked, compare }: { contact: ReturnType<typeof useContact>; verified?: boolean; different?: boolean; name: string; asked: boolean; compare: () => void }) {
  // The server can take some seconds. What this device knows already doesn't wait for it.
  if (!contact && verified) return <Row icon={ShieldCheck} title="Verified" hint="You compared pictures with this person." />
  const keys = contact?.keys
  if (keys === 'needs_update' || keys === 'incomplete') {
    return <Row icon={ShieldAlert} title={keys === 'incomplete' ? 'Security keys incomplete' : 'Needs the new version'} hint={keysMissing(keys, [name], true)} />
  }
  if (contact?.different ?? different) {
    return <Row icon={ShieldAlert} title="Not verified: the pictures were different" hint="Somebody may be in between. Share nothing private, and compare again in person." end={<Button busy={asked} onClick={compare}>Compare again</Button>} />
  }
  if (contact?.verified) {
    return contact.compared_before
      ? (
        <>
          <Row icon={ShieldCheck} title="Verified" hint="You compared pictures before the new keys came. The identity you checked has signed them. Compare again to be sure of both." />
          <div className="card-actions"><Button look="plain" busy={asked} onClick={compare}>Compare again</Button></div>
        </>
      )
      : <Row icon={ShieldCheck} title="Verified" hint={`You compared pictures with this person.${contact.confirmed_at ? ` Last confirmed on ${exactly(contact.confirmed_at)}.` : ''}${keys ? ` ${keysMissing(keys, [name], true)}` : ''}`} />
  }
  return keys
    ? <Row icon={ShieldQuestion} title="Not verified yet" hint={`${keysMissing(keys, [name], true)} Update both apps first, then compare.`} />
    : <Row icon={ShieldQuestion} title="Not verified yet" hint="Compare seven pictures, in person or on a call, to be sure nobody is in between." end={<Button busy={asked} onClick={compare}>Verify</Button>} />
}

function Rename({ now, onDone }: { now: string; onDone: (name: string | null) => void | Promise<unknown> }) {
  const [name, setName] = useState(now)
  const [busy, setBusy] = useState(false)
  // Another admin can change it meanwhile, and pressing “Save” without a word of one's own would undo that.
  const before = useRef(now)
  useEffect(() => {
    setName((typed) => (typed === before.current ? now : typed))
    before.current = now
  }, [now])
  const save = async () => {
    if (busy || !name.trim()) return
    // Everybody would read that it was changed.
    if (name.trim() === now.trim()) return void onDone(null)
    setBusy(true)
    await onDone(name)
    setBusy(false)
  }
  return (
    <Dialog title="Rename group" onClose={() => onDone(null)} footer={<Button look="main" busy={busy} disabled={!name.trim()} onClick={save}>Save</Button>}>
      <Field label="Group name" hint="The server can see it.">{(id) => <input id={id} value={name} onChange={(event) => setName(event.target.value)} onKeyDown={onEnter(save)} maxLength={80} autoFocus />}</Field>
    </Dialog>
  )
}

function Invite({ room, already, onClose }: { room: string; already: Person[]; onClose: () => void }) {
  const [query, setQuery] = useState('')
  /** One after the other: somebody who adds twenty people doesn't wait for each. */
  const [busy, setBusy] = useState<string[]>([])
  const [added, setAdded] = useState<string[]>([])
  // Whoever is added here stays where they stand. Otherwise the next one moves up under the finger.
  const [were] = useState(already)
  /** Why somebody couldn't be added. It stands there until it's tried again, since others go through after it. */
  const [refused, setRefused] = useState<Record<string, { name: string; why: string }>>({})
  const open = useRef(true)
  useEffect(() => { open.current = true; return () => { open.current = false } }, [])
  const last = useRef(Promise.resolve())
  const { people: found, lost, more, other } = usePeople(query, were)
  const people = found?.filter((person) => added.includes(person.user_id) || !were.some((one) => one.user_id === person.user_id))
  const isIn = ({ user_id: user }: Person) => already.some((one) => one.user_id === user)
  const invite = (person: Person) => {
    const { user_id: user } = person
    if (busy.includes(user) || added.includes(user) || isIn(person)) return
    const name = person.name ?? shortName(user)
    setBusy((all) => [...all, user])
    setRefused(({ [user]: _, ...others }) => others)
    // When the app is closed, the person is asked about those that still wait.
    last.current = isGoingOut(last.current.then(async () => {
      try {
        // Whoever signs in after that isn't the one who pressed.
        if (app.get().phase === 'signed_out') return
        if (CLOSED.includes(app.get().phase)) return inviteLeft()
        await run('rooms.invite', { room, user })
        setAdded((all) => [...all, user])
        if (!open.current) say(`Invited ${name}`)
      } catch (error) {
        if (isOfTheLock(error)) return inviteLeft()
        setRefused((all) => ({ ...all, [user]: { name, why: words(error) } }))
        if (!open.current) say(`${name}: ${words(error)}`, 'error')
      } finally {
        setBusy((all) => all.filter((one) => one !== user))
      }
    }))
  }
  return (
    <Dialog title="Add people" onClose={onClose}>
      <p>They can read what is written from now on, also before they accept, and not what was said before.</p>
      <div className="search"><input type="search" value={query} onChange={(event) => setQuery(event.target.value)} placeholder="Name or @name:server" aria-label="Find people" autoFocus autoCapitalize="none" autoCorrect="off" spellCheck={false} /></div>
      {/* Only the answer got lost, and they were added after all. */}
      {Object.entries(refused).filter(([user]) => !already.some((one) => one.user_id === user)).map(([user, { name, why }]) => <p key={user} className="field-error" role="alert">{name} wasn’t added. {why}</p>)}
      <Said people={people ?? null} lost={lost} query={query} more={more} />
      <div className="people">
        {people?.map((person) => (
          <PersonRow key={person.user_id} person={person} end={busy.includes(person.user_id) ? <span className="spinner" /> : (added.includes(person.user_id) || isIn(person)) && <span className="person-tags"><small>Invited</small></span>} onClick={() => invite(person)} />
        ))}
        {more && !!people?.length && <p className="small-print">There are more. Type more of the name to see them.</p>}
        <SomebodyElse user={other} />
        <NobodyYet people={found} lost={lost} />
        {people?.length === 0 && !lost && query.trim() && <Empty title="Nobody found">Only people you share a chat with are found by name. For anybody else, type @ and their username. Whoever is in the group already doesn’t show here.</Empty>}
        {people?.length === 0 && !query.trim() && <Empty title="Whom do you want to add?">Type @ and their username, or paste an address. It looks like @name:server.</Empty>}
      </div>
    </Dialog>
  )
}
