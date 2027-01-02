import { ArrowLeft, Bell, Camera, ChevronRight, Download, FileText, KeyRound, Laptop, LockKeyhole, LogOut, Palette, Shield, ShieldAlert, ShieldCheck, ShieldX, Trash2, UserRound, UserX } from 'lucide-react'
import { type ReactNode, useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { arrows, Avatar, Button, Cancel, Confirm, Dialog, Field, onEnter, IconButton, Row, Switch, useChooser, useHeld, useQuiet, NotLoaded } from '../parts/basics'
import { code, listen, run, words } from '../engine'
import { exactly, shortName } from '../format'
import { lockNow } from '../lock'
import { portrait } from '../media'
import { DOWNLOAD, newer, RELEASES, version } from '../newest'
import { LOCKS_AFTER, locksAfter } from '../phase'
import { callsShown, allowNotifications, askSystem, permitted, SYSTEM_KEEPS_THEM } from '../notifications'
import { app, attempt, chooseReceipts, connection, identities, lockAfter, notify, saidLater, readReceipts, recoveryKept, refusedToday, say, shieldScreen, stayConnected, textSize, theme, type Theme, usePart, useStore } from '../store'
import { call } from '../call'
import { closedByApp, ENDS_WITH_WINDOW, openLink, PHONE, REFUSES_SILENTLY, shieldScreenHere } from '../system'
import type { Person } from '../types'
import { AskSignOut, StillWaits } from '../parts/SignOut'
import { PersonRow } from './NewChat'
import { Prove, ReadAlong, Recovery, StartOver } from './Start'

type Page = 'main' | 'profile' | 'protection' | 'devices' | 'lock' | 'notifications' | 'look' | 'blocked' | 'licences' | 'account'
const TITLES: Record<Page, string> = {
  main: 'Settings', profile: 'Your profile', protection: 'Protection', devices: 'Devices', lock: 'App lock', notifications: 'Notifications',
  look: 'Appearance', blocked: 'Blocked people', licences: 'Licences', account: 'Account',
}

export function Settings({ onClose }: { onClose: () => void }) {
  const [page, setShown] = useState<Page>('main')
  // The next page begins at its top, and the list is where it was after coming back.
  const shown = useRef<HTMLDivElement>(null), place = useRef(0)
  const setPage = (next: Page) => {
    if (page === 'main') place.current = shown.current?.parentElement?.scrollTop ?? 0
    else left.current = page
    setShown(next)
  }
  /** The page that somebody comes back from. With a keyboard they go on at its row. */
  const left = useRef<Page | null>(null)
  useLayoutEffect(() => {
    shown.current?.parentElement?.scrollTo(0, page === 'main' ? place.current : 0)
    if (page !== 'main' || !left.current || matchMedia('(pointer: coarse)').matches) return
    const rows = [...(shown.current?.querySelectorAll('button') ?? [])]
    const row = left.current === 'profile' ? rows[0] : rows.find((one) => one.querySelector('.row-text > span')?.textContent === TITLES[left.current!])
    row?.focus({ preventScroll: true })
  }, [page])
  const state = useStore(app)
  const profile = useProfile(page === 'main')
  const minutes = useStore(lockAfter)
  const [mine, next] = [useStore(version), useStore(newer)]
  const [leaving, setLeaving] = useState(false)
  const pages: Record<Page, () => ReactNode> = {
    main: () => (
      <>
        <button type="button" className="profile-row" onClick={() => setPage('profile')}>
          <Avatar name={profile?.name ?? shortName(state.user_id!)} seed={state.user_id!} url={profile?.avatar} size={58} />
          <span><b>{profile?.name ?? shortName(state.user_id!)}</b><small>{state.user_id}</small></span>
          <ChevronRight size={18} aria-hidden />
        </button>
        {next && <Row icon={Download} title={`Version ${next} is out`} hint={`You have ${mine}. Install it over this one, and your chats stay. Don’t remove this one for it: that deletes them. Finish calls first, and wait until files have gone out.`} onClick={() => void attempt(openLink(DOWNLOAD))} />}
        {([
          ['protection', ShieldCheck, 'Protection', 'What is encrypted, and what isn’t'],
          ['devices', Laptop, 'Devices', 'Where you’re signed in'],
          ['lock', LockKeyhole, 'App lock', state.has_passcode ? (state.short_passcode ? 'On, with a short passcode' : minutes === 60 ? 'On, but only after an hour' : 'On') : 'Off'],
          ['notifications', Bell, 'Notifications', null],
          ['look', Palette, 'Appearance', null],
          ['blocked', UserX, 'Blocked people', null],
          ['account', UserRound, 'Account', 'Password, recovery key, delete account'],
          ['licences', FileText, 'Licences', null],
        ] as const).map(([target, icon, title, hint]) => (
          <Row key={target} icon={icon} title={title} hint={hint ?? undefined} onClick={() => setPage(target)} end={<ChevronRight size={16} aria-hidden />} />
        ))}
        <Row icon={LogOut} title="Sign out" danger onClick={() => setLeaving(true)} />
        {mine && <p className="fine"><span data-testid="version">Nacre {mine}</span> · <a href={RELEASES} target="_blank" rel="noopener noreferrer">All versions</a></p>}
      </>
    ),
    profile: () => <ProfilePage />,
    protection: () => <ProtectionPage />,
    devices: () => <DevicesPage onAccount={() => setPage('account')} />,
    lock: () => <LockPage />,
    notifications: () => <NotificationsPage />,
    look: () => <LookPage />,
    blocked: () => <BlockedPage />,
    licences: () => <LicencesPage />,
    account: () => <AccountPage />,
  }
  return (
    // Escape, “Back” and a press beside it go one step back, not out of all pages.
    <Dialog title={TITLES[page]} onClose={onClose} onAside={() => (page === 'main' || closedByApp() ? onClose() : setPage('main'))} wide>
      {page !== 'main' && <IconButton icon={ArrowLeft} label="Back to settings" look="dialog-back" onClick={() => setPage('main')} />}
      <div ref={shown} className="settings" key={page}>{pages[page]()}</div>
      {leaving && <AskSignOut noKey={!recoveryKept.get() || app.get().phase === 'needs_recovery'} onClose={() => setLeaving(false)} />}
    </Dialog>
  )
}

/** Asked again when someone comes back to where it stands: they can have changed it meanwhile. */
function useProfile(shown: boolean) {
  const [profile, setProfile] = useState<Person | null>(null)
  useEffect(() => void (shown && run('account.profile').then(setProfile, () => {})), [shown])
  // The answer took longer than anybody waits here.
  useEffect(() => listen('account.profile', setProfile), [])
  return profile
}

function ProfilePage() {
  const user = useStore(app).user_id!
  const [profile, setProfile] = useState<Person | null>(null)
  const [name, setName] = useState('')
  const [busy, setBusy] = useState(false)
  const picker = useRef<HTMLInputElement>(null)
  const [looksFor, found] = useChooser()
  /** How often someone wrote in the box. What they write while the server still answers stays there. */
  const typed = useRef(0)
  const load = useCallback((named: boolean) => {
    const before = typed.current
    return run<Person>('account.profile').then((now) => { setProfile(now); if (named && typed.current === before) setName(now.name ?? '') }, () => {})
  }, [])
  useEffect(() => listen('account.profile', (now: Person) => {
    setProfile(now)
    if (!typed.current) setName(now.name ?? '')
  }), [])
  const online = useStore(connection) !== 'offline'
  const known = useRef(false)
  useEffect(() => { if (!known.current) void load(true).then(() => {}) }, [load, online])
  known.current ||= profile !== null
  // Nobody says it when the name is changed on another device.
  useEffect(() => {
    const look = () => { if (!document.hidden && !saving.current) void load(!typed.current) }
    const timer = setInterval(look, 30_000)
    addEventListener('focus', look)
    return () => { clearInterval(timer); removeEventListener('focus', look) }
  }, [load])
  const saving = useRef(false)
  const save = async (args: object) => {
    setBusy(true)
    const before = typed.current
    saving.current = true
    const saved = await attempt(run('account.set_profile', args).then(() => true))
    saving.current = false
    if (saved) say('Saved')
    if (saved && 'name' in args && typed.current === before) typed.current = 0
    // A name that isn't saved yet stays in its box: after a new picture, and when it didn't go through.
    await load(Boolean(saved) && 'name' in args && !typed.current)
    setBusy(false)
  }
  return (
    <div className="stack">
      <div className="details-head">
        <span className="with-camera">
          <Avatar name={name || user} seed={user} url={profile?.avatar} size={96} />
          <IconButton icon={Camera} label="Change your picture" look="camera" size={16} busy={busy} onClick={() => looksFor(picker.current)} />
          <input ref={picker} type="file" accept="image/*" hidden onChange={async (event) => {
            const file = event.target.files?.[0]
            event.target.value = ''
            found()
            if (!file) return
            // A large photo takes seconds, and a second one mustn't be picked meanwhile.
            setBusy(true)
            const ready = await attempt(portrait(file))
            setBusy(false)
            if (ready) await save(ready)
          }} />
        </span>
        <p className="mono selectable">{user}</p>
        {profile?.avatar && <button type="button" className="link" disabled={busy} onClick={() => save({ picture: '' })}>Remove the picture</button>}
      </div>
      <Field label="Name" hint="Your name and picture aren’t encrypted. The server and the people you share a chat with can see them.">
        {(id) => <input id={id} value={name} onChange={(event) => { typed.current = event.target.value === (profile?.name ?? '') ? 0 : typed.current + 1; setName(event.target.value) }} onKeyDown={onEnter(() => { if (!busy && name.trim() && name !== profile?.name) void save({ name }) })} maxLength={60} />}
      </Field>
      <Button look="main" busy={busy} disabled={!name.trim() || name === profile?.name} onClick={() => save({ name })}>Save</Button>
    </div>
  )
}

function ProtectionPage() {
  const state = useStore(app)
  const protection = state.protection!
  const https = !/^http:/.test(state.server ?? '')
  const checks: [boolean | null, string, string][] = [
    [protection.device_approved, 'This device is approved', 'Only approved devices get keys.'],
    [protection.recovery_known === false ? null : protection.recovery, 'You have a recovery key', 'On a new device it opens the messages that the server still has. Older ones are only on your devices.'],
    [protection.backup && !protection.backup_shared && !protection.backup_late, 'Your message keys are backed up', protection.backup && protection.backup_shared
      ? 'A device that you removed knows the key of your backup. Make a new recovery key under Account, and it’s locked with another one. If that device was lost or stolen, choose “Someone saw my recovery key” there instead.'
      : protection.backup && protection.backup_late ? 'The server doesn’t take the newest ones right now. Nacre tries again every minute.' : 'It holds the keys, not the messages, and is locked with a key that only your devices and your recovery key hold.'],
    [state.has_passcode && !state.short_passcode, 'App lock is on', state.short_passcode ? 'Your passcode is shorter than six characters. Choose a longer one under App lock.' : 'Nacre asks for your passcode, and makes whoever guesses wait. Against someone who copies the device, only a long one helps.'],
    // Only when it goes wrong. There's nothing to turn on.
    ...(state.new_devices?.length || state.sign_ins?.length ? [[false, 'You know all your devices', 'One is waiting for your answer. Look under Devices.'] as [boolean, string, string]] : []),
    ...(protection.certificate_shown === false ? [[false, 'Others can see your security keys', 'Your server doesn’t show your security keys to others. New contacts can’t write to you until it does.'] as [boolean, string, string]] : []),
    [https && !state.read_along, 'The way to the server is encrypted', state.read_along ? 'Something on the way opens the connection, and you let it. It sees what the server sees, also your password when you type it, but not what you write. Once you sign out, Nacre asks again.' : 'The network sees that you use this server and when. Who you talk to it can only guess if it watches the other person’s line too. Messages are encrypted on top of it.'],
  ]
  const on = checks.filter(([yes]) => yes).length
  return (
    <div className="stack">
      <div className={`shield-head ${on < checks.length ? 'wary' : ''}`}>
        {on < checks.length ? <ShieldAlert size={36} strokeWidth={1.6} aria-hidden /> : <ShieldCheck size={36} strokeWidth={1.6} aria-hidden />}
        <span>
          <b>{on === checks.length ? 'Everything is in place' : `${on} of ${checks.length} in place`}</b>
          <small>{on === checks.length ? 'Your messages are protected against the computers of today and of tomorrow.' : checks.every(([yes]) => yes !== false) ? 'The rest shows once the server has answered.' : 'Turn on what’s missing below for the full protection.'}</small>
        </span>
      </div>
      <section className="card">
        {checks.map(([on, title, hint]) => <Row key={title} icon={on ? ShieldCheck : ShieldAlert} title={title} hint={hint} end={<small className={on ? 'good' : 'bad'}>{on ? 'Yes' : on === null ? 'Not known yet' : 'No'}</small>} />)}
        {state.read_along && <Row icon={ShieldX} title="Don’t let it read along any more" hint="Without it Nacre may not get a connection in this network. Then change your password in another one, because this one could read it." onClick={() => {
          // Or it asks again in the same moment.
          try { refusedToday.add(new URL(state.server ?? '').hostname) } catch { /* An address without https:// in front. */ }
          void attempt(run('app.let_read_along', { on: false }).then(() => say('Nothing may read along any more.')))
        }} />}
      </section>
      <section>
        <h3>Safe against a future quantum computer</h3>
        <ul className="bullets">
          <li>Messages, replies, reactions, edits, photos, files and voice messages.</li>
          <li>Voice, video and screen sharing in calls, with 256-bit keys that change when someone joins or leaves.</li>
          <li>The backup of your message keys.</li>
          <li>Who someone is. People, their devices and the keys that start a chat are signed in two ways, with Ed25519 and ML-DSA-65. If someone uses an older version, their chat says so.</li>
        </ul>
        <p className="fine">Keys start from {protection.key_exchange}. Both kinds would have to be broken together.</p>
      </section>
      <section>
        <h3>What the server can still see</h3>
        <ul className="bullets">
          <li>Your address, name and picture, the names of your devices, your internet address, and when you’re online.</li>
          <li>Who is in which chat, the names, pictures and descriptions of groups, who is an admin, how long messages stay, and when messages are sent and how big they are.</li>
          <li>When there’s a call and who is in it.</li>
          <li>How far you’ve read, in which chat you’re writing, whom you blocked, and which chats you muted, pinned or archived.</li>
        </ul>
      </section>
      <section>
        <h3>Not safe against a quantum computer yet</h3>
        <ul className="bullets">
          <li>The signature on each message in a group. Writing under another member’s name would take such a computer during the chat itself, the group’s key and control of the server. Recording today doesn’t help with that.</li>
          <li>The signature on a deletion. Whoever has such a computer and controls the server could make messages disappear, but not read them.</li>
        </ul>
      </section>
      <p className="notice"><ShieldX size={18} aria-hidden /> This encryption is new, and no outside expert has reviewed it yet. Don’t rely on it if someone’s safety depends on it.</p>
    </div>
  )
}

type Device = { id: string; name: string | null; last_seen: number | null; this: boolean; approved: boolean; certificate: boolean; code?: string | null; added?: number | null }

/** Whoever adds a device to someone's account reads everything from then on. So its owner is asked. */
export function NewDevices() {
  const { new_devices: all = [], sign_ins: signIns = [], phase, password_waits: waits } = useStore(app)
  // One that was about to be removed comes first: everybody still writes to it.
  const cut = all.filter((device) => device.cut)
  // Of several that have signed out again, each is asked about by itself: “No” is no word about the others.
  const added = cut.length ? cut : all.length > 1 && all.every((device) => device.gone) ? all.slice(0, 1) : all
  const which = added.map((device) => device.mark).join()
  const [page, setPage] = useState<'devices' | 'account' | null>(null)
  /** The page that was opened from “Did you sign in on another device?”. Then the other question hasn't been seen yet. */
  const [ofSignIns, setOfSignIns] = useState(false)
  /** Changing the password comes first, or whoever knows it signs in again. Then there's still a device to remove. */
  const [removes, setRemoves] = useState(false)
  /** Looked at, but not answered. The next start asks again, and another device does at once. */
  const [later, setLater] = useState('')
  const signedIn = signIns.map((one) => one.id).join()
  const [laterToo, setLaterToo] = useState('')
  // Nothing asks about it again after a “Yes”. Whoever brought the device along could hold this one for a moment, too.
  const [field, askFirst] = useAskFirst()
  const [quiet] = useQuiet(phase === 'ready' && (which || waits || signedIn) ? which || signedIn || 'password' : null)
  const calling = usePart(call, (now) => now?.small === false)
  // A window that went because the account did would open again for the next one.
  useEffect(() => { if (phase !== 'ready' && phase !== 'locked') setPage(null) }, [phase])
  if (phase !== 'ready') return null
  if (field) return field
  if (page) {
    return (
      <Dialog key={page} title={TITLES[page]} onClose={() => { setPage(null); setOfSignIns(false); setRemoves(false); if (closedByApp()) return; if (ofSignIns) setLaterToo(signedIn); else setLater(which) }} wide>
        {page === 'devices' ? <DevicesPage onAccount={() => setPage('account')} /> : <AccountPage onDevices={removes ? () => setPage('devices') : undefined} />}
      </Dialog>
    )
  }
  // Over a call nobody could hang up or mute any more. It's asked afterwards.
  if (!quiet || calling) return null
  if (signedIn && laterToo !== signedIn && (!which || later === which)) {
    const there = signIns.some((one) => !one.gone)
    const only = signIns.length === 1
    const answer = (mine: boolean) => attempt(run('trust.know_sign_ins', { devices: signIns.map((one) => one.id), mine }))
    return (
      <Dialog key={`in ${signedIn}`} sudden title="Did you sign in on another device?" onClose={() => closedByApp() || setLaterToo(signedIn)} footer={
        <>
          <Button look="plain" className="danger-text" onClick={() => { void answer(false); setOfSignIns(true); setRemoves(there); setPage('account') }}>No</Button>
          <Button onClick={() => askFirst('Was that you?', () => answer(true), 'Yes, that was me')}>Yes, that was me</Button>
        </>
      }>
        {signIns.map((one) => <Row key={one.id} icon={Laptop} title={one.name || 'Unnamed device'} hint={`${one.gone ? 'Signed out since. Came' : 'New since'} ${exactly(one.at)} · ${one.read ? 'Was approved' : 'Not approved'}`} />)}
        {signIns.some((one) => one.read)
          ? <p>Somebody signed in with your password, and approved {only ? 'that device' : 'the one that says so'}. Until it signed out, it could read your messages.</p>
          : <p>Somebody signed in with your password. {only ? 'That device' : 'Those devices'} can’t read your messages, but {only ? 'it sees' : 'they see'} who you write with and when.</p>}
        <p>If it wasn’t you, change your password{there ? `, and then remove ${only ? 'it' : 'them'}` : ''}{signIns.some((one) => one.read) ? `${there ? ' and' : ', and'} get new keys, because somebody has your recovery key` : ''}. {there ? 'Both are' : 'That’s'} in the settings, under {there ? 'Account and Devices' : 'Account'}.</p>
      </Dialog>
    )
  }
  if (waits && (!which || later === which)) return (
    <Dialog key="password" title="Is your password changed?" footer={
      <>
        <Button look="plain" onClick={() => attempt(run('account.leave_password'))}>Leave it</Button>
        <Button look="main" onClick={() => setPage('account')}>Change it</Button>
      </>
    }>
      <p>Something came in between when you changed it. If it’s still the old one, whoever knows that can sign in. Change it once more to be sure.</p>
    </Dialog>
  )
  if (!which || later === which) return null
  const one = added.length === 1
  const there = added.filter((device) => !device.gone)
  if (cut.length) return (
    <Dialog key={`cut ${which}`} sudden title={one ? 'This device isn’t removed yet' : 'These devices aren’t removed yet'} footer={
      <>
        <Button look="plain" onClick={() => askFirst(one ? 'Keep this device?' : 'Keep these devices?', () => attempt(run('trust.know_devices', { devices: added.map((device) => device.mark) })), 'Keep')}>Keep {one ? 'it' : 'them'}</Button>
        <Button look="main" onClick={() => setPage('devices')}>Remove {one ? 'it' : 'them'}</Button>
      </>
    }>
      {added.map((device) => <Row key={device.mark} icon={Laptop} title={device.name || 'Unnamed device'} hint={`Code ${device.code}`} />)}
      <p>Something came in between when you removed {one ? 'it' : 'them'}. {one ? 'It' : 'They'} can still read your chats, so remove {one ? 'it' : 'them'} again.</p>
    </Dialog>
  )
  return (
    <Dialog key={`new ${which}`} sudden title={one ? 'Did you add this device?' : 'Did you add these devices?'} onClose={() => closedByApp() || setLater(which)} footer={
      <>
        <Button look="plain" className="danger-text" onClick={() => {
          // Of several, nobody has said yet which one. And one that is still there has to be removed first.
          if (one && !there.length) void attempt(run('trust.strange_device', { device: added[0].mark }))
          setRemoves(false)
          setPage(there.length ? 'devices' : 'account')
        }}>No</Button>
        <Button onClick={() => askFirst(one ? 'Is this device yours?' : 'Are these devices yours?', () => attempt(run('trust.know_devices', { devices: added.map((device) => device.mark) })), one ? 'Yes, it’s mine' : 'Yes, they’re mine')}>{one ? 'Yes, it’s mine' : 'Yes, they’re mine'}</Button>
      </>
    }>
      {added.map((device) => <Row key={device.mark} icon={Laptop} title={device.name || 'Unnamed device'} hint={`${device.gone ? 'Signed out since. Came' : 'New since'} ${exactly(device.at)} · Code ${device.code}`} />)}
      {there.filter((device) => device.out_by).map((device) => <p key={device.mark}>Your device “{device.out_by!.name || 'Unnamed device'}” (code {device.out_by!.code}) {device.out_by!.heard ? 'heard from another one' : 'says'} that you removed {device.name ? `“${device.name}”` : 'it'}. {device.out_by!.heard ? 'If you didn’t, look at all your devices: one of them may be in other hands.' : 'If you didn’t, remove that one.'}</p>)}
      {there.length > 0 && <p>The name comes from the server. {one ? 'It’s yours if your device' : 'They’re yours if each of your devices'} shows the same code, in Settings under Devices.</p>}
      {there.length
        ? <p>{there.every((device) => device.left_out) ? `${one ? 'It' : 'They'} could read your chats until you started over, and ${one ? 'is' : 'are'} still signed in.` : `${one ? 'It' : 'They'} can read your chats.`} If you don’t know {one ? 'it' : 'one of them'}, remove it. Then change your password and choose “Someone saw my recovery key”. Both are in Settings under Account.</p>
        : <p>{one ? 'It' : 'They'} could read your chats. If you don’t know {one ? 'it' : 'one of them'}, change your password and choose “Someone saw my recovery key”. Both are in Settings under Account.</p>}
    </Dialog>
  )
}

/** Nobody can check any more whom the old identity had blocked. To say nothing would let them all write again. */
export function BlockedBefore() {
  const { blocked_before: people = [], phase } = useStore(app)
  const [quiet] = useQuiet(phase === 'ready' && people.length ? people.join() : null)
  const calling = usePart(call, (now) => now?.small === false)
  if (phase !== 'ready' || !people.length || !quiet || calling) return null
  const one = people.length === 1
  const answer = (keep: string[]) => attempt(run('people.keep_blocked', { shown: people, people: keep }))
  return (
    <Dialog sudden title={one ? 'Keep this person blocked?' : 'Keep these people blocked?'} footer={
      <>
        <Button look="plain" onClick={() => answer([])}>Unblock</Button>
        <Button look="main" onClick={() => answer(people)}>Keep blocked</Button>
      </>
    }>
      <div className="people">{people.map((user) => <PersonRow key={user} person={{ user_id: user, name: null, avatar: null }} />)}</div>
      <p>Your server says you had blocked {one ? 'them' : 'them all'}. This device can’t check that. You can unblock anyone later in Settings.</p>
    </Dialog>
  )
}

function DevicesPage({ onAccount }: { onAccount: () => void }) {
  const [list, setList] = useState<Device[] | null>(null)
  const [removing, setRemoving] = useState<Device | null>(null)
  const [renaming, setRenaming] = useState<Device | null>(null)
  const [approving, setApproving] = useState<string | null>(null)
  const [problem, setProblem] = useState<string | null>(null)
  const [field, askFirst] = useAskFirst()
  const newest = useRef(0)
  const load = useCallback(() => {
    const mine = ++newest.current
    setProblem(null)
    return run<{ devices: Device[] }>('trust.devices').then(({ devices }) => { if (mine === newest.current) setList(devices) }, (error) => { if (mine === newest.current) setProblem(words(error)) })
  }, [])
  const here = useHere()
  const open = useRef(removing)
  open.current = removing
  const seen = useStore(identities)
  // Whoever opened this without a connection sees the list once there is one.
  const online = useStore(connection) !== 'offline'
  useEffect(() => void ((online || !list) && load()), [load, seen, online])
  // Nobody says it when one signs itself out.
  useEffect(() => {
    if (!online) return
    const timer = setInterval(() => { if (!document.hidden && !open.current) void load() }, 60_000)
    return () => clearInterval(timer)
  }, [load, online])
  const { new_devices: added = [], sign_ins: signIns = [] } = useStore(app)
  /** Somebody can have closed the question about it, to look here first. */
  const waitsFor = (device: Device) => {
    const one = added.find(({ id, gone, cut }) => id === device.id && !gone && !cut)
    if (one) return () => run('trust.know_devices', { devices: [one.mark] })
    return signIns.some(({ id, gone }) => id === device.id && !gone) ? () => run('trust.know_sign_ins', { devices: [device.id], mine: true }) : null
  }
  /** They aren't in the list any more, and still wait for an answer. */
  const left = [
    ...added.filter((one) => one.gone && !one.cut).map((one) => ({ ...one, hint: `Signed out since. Came ${exactly(one.at)} · Code ${one.code}`, answer: (mine: boolean) => (mine ? run('trust.know_devices', { devices: [one.mark] }) : run('trust.strange_device', { device: one.mark })) })),
    ...signIns.filter((one) => one.gone).map((one) => ({ ...one, hint: `Signed out since. Came ${exactly(one.at)} · ${one.read ? 'Was approved' : 'Not approved'}`, answer: (mine: boolean) => run('trust.know_sign_ins', { devices: [one.id], mine }) })),
  ]
  if (!list) return problem ? <NotLoaded problem={problem} again={load} /> : <span className="spinner" />
  return (
    <div className="stack">
      {problem && <NotLoaded problem={problem} again={load} />}
      {left.map((one) => (
        <section className="card" key={`left ${one.id}`}>
          <Row icon={ShieldAlert} title={one.name || 'Unnamed device'} hint={one.hint} />
          <div className="card-actions">
            <Button look="plain" onClick={() => attempt(one.answer(true))}>It’s mine</Button>
            <Button look="plain" className="danger-text" onClick={async () => { if (await attempt(one.answer(false).then(() => true))) onAccount() }}>Not mine</Button>
          </div>
        </section>
      ))}
      <p>Remove any device you don’t know. One that isn’t approved can’t read your messages. But if it isn’t yours, someone has your password, and sees who you write with and when. They could also start over in your name, and then sign out your devices, which delete their chats.</p>
      {[...list].sort((a, b) => Number(b.this) - Number(a.this)).map((device) => (
        <section className="card" key={device.id}>
          <Row
            icon={device.approved ? Laptop : ShieldAlert}
            title={device.name || 'Unnamed device'}
            hint={`${device.this ? 'This device' : device.last_seen ? `Last seen ${exactly(device.last_seen)}` : 'Not seen yet'}${device.approved ? (device.this || device.certificate ? '' : ' · Needs the new version. Contacts can’t reach it later on.') : ' · Not approved'}${device.added ? ` · New since ${exactly(device.added)}` : ''}${device.code ? ` · Code ${device.code}` : ''}`}
          />
          <div className="card-actions">
            <Button look="plain" onClick={() => setRenaming(device)}>Rename</Button>
            {waitsFor(device) && <Button look="plain" onClick={() => askFirst(`Is ${device.name || 'this device'} yours?`, async () => { await attempt(waitsFor(device)!()); await load() }, 'It’s mine')}>It’s mine</Button>}
            {!device.this && !device.approved && <Button look="plain" busy={approving === device.id} onClick={async () => { setApproving(device.id); await attempt(run('trust.verify', { device: device.id })); setApproving(null) }}>Approve</Button>}
            {!device.this && <Button look="plain" className="danger-text" onClick={() => setRemoving(device)}>Remove</Button>}
          </div>
        </section>
      ))}
      {field}
      {renaming && <OneField title="Rename device" label="Name" now={renaming.name ?? ''} most={60} action="Save" onDone={async (name) => {
        if (name !== null && !(await attempt(run('trust.rename_device', { device: renaming.id, name }).then(() => true)))) return
        // Another one can be open by now.
        setRenaming((now) => (now === renaming ? null : now))
        await load()
      }}>
        <p>Everyone on your server can look this name up.</p>
      </OneField>}
      {removing && <OneField title={`Remove ${removing.name || 'the unnamed device'}?`} label="Your password" action="Remove" secret danger onDone={async (password) => {
        if (password !== null) {
          const name = removing.name ? `“${removing.name}”` : 'The device'
          if (!(await attempt(run('trust.remove_device', { device: removing.id, password }).then(() => true, late(() => !here.current || open.current !== removing, `${name} isn’t removed.`, `${removing.name ? name : 'the device'} is removed. Look at the list again`))))) return
          say('Removed')
        }
        setRemoving((now) => (now === removing ? null : now))
        await load()
      }}>
        {removing.code && <p>Names come from the server. The one you mean shows the code {removing.code} there, under Devices.</p>}
        <p>It’s signed out, and clears its chats once Nacre is opened there with a connection. Until then whoever has it can open them, unless app lock is on.</p>
        <p>If it was lost or stolen, that isn’t enough. Its keys could be copied before, and with them someone who controls your server goes on reading. Also change your password, and choose “Someone saw my recovery key”. Both are in <button type="button" className="link" onClick={onAccount}>Settings, Account</button>.</p>
      </OneField>}
    </div>
  )
}

/** Whether the page still stands there, for what fails after somebody has gone on. */
function useHere() {
  const here = useRef(true)
  useEffect(() => { here.current = true; return () => void (here.current = false) }, [])
  return here
}
/** What went wrong, and with what: by then somebody can be busy with something else. */
const late = (isGone: () => boolean, what: string, unknown: string) => (error: unknown) => {
  try {
    return notTheirs(error)
  } catch (one) {
    // Without an answer nobody knows whether it was done.
    const unclear = ['offline', 'server', 'internal'].includes(code(one))
    throw isGone() ? { code: code(one), message: unclear ? `The server didn’t say whether ${unknown}.` : `${what} ${words(one)}` } : one
  }
}
/** Nobody was asked for a username here. */
const notTheirs = (error: unknown) => {
  throw code(error) === 'wrong_password' ? { code: 'wrong_password', message: 'That isn’t your password.' } : error
}

function OneField({ title, label, now = '', most, action, secret, danger, onDone, children }: { title: string; label: string; now?: string; most?: number; action: string; secret?: boolean; danger?: boolean; onDone: (value: string | null) => Promise<void>; children?: ReactNode }) {
  const [value, setValue] = useState(now)
  const [busy, setBusy] = useState(false)
  // A password counts as it's typed.
  const isEmpty = !(secret ? value : value.trim())
  const save = async () => {
    if (isEmpty || busy) return
    setBusy(true)
    await onDone(value)
    setBusy(false)
  }
  const held = useHeld(busy)
  return (
    <Dialog title={title} onClose={held ? undefined : () => void onDone(null)} footer={
      <>
        <Cancel busy={busy} onClose={() => void onDone(null)} />
        <Button look={danger ? 'danger' : 'main'} busy={busy} disabled={isEmpty} onClick={save}>{action}</Button>
      </>
    }>
      {children}
      {label === 'Your password' && <ReadAlong />}
      <Field label={label}>{(id) => <input id={id} type={secret ? 'password' : 'text'} value={value} maxLength={most} onChange={(event) => setValue(event.target.value)} onKeyDown={onEnter(save)} autoComplete="off" autoFocus />}</Field>
    </Dialog>
  )
}

/** Whoever holds the open app for a moment could make the lock weaker, and find it open later. So with app lock on it asks
 * for the passcode first. */
export function useAskFirst() {
  const on = useStore(app).has_passcode
  type Then = (passcode?: string) => unknown
  const [asking, setAsking] = useState<null | { title: string; action: string; then: Then }>(null)
  // Of an account that isn’t here any more.
  useEffect(() => { if (!on) setAsking(null) }, [on])
  const ask = (title: string, then: Then, action = 'Change') => (on ? setAsking({ title, action, then }) : then())
  const field = asking && <OneField title={asking.title} label="Your passcode" action={asking.action} secret onDone={async (passcode) => {
    if (passcode !== null) {
      if (!(await attempt(run('app.check_passcode', { passcode }).then(() => true)))) return
      await asking.then(passcode)
    }
    setAsking(null)
  }} />
  return [field, ask] as const
}

/** Without a choice it goes with the app lock. */
function ShieldSwitch() {
  const locked = useStore(app).has_passcode
  const [field, askFirst] = useAskFirst()
  const on = useStore(shieldScreen) ?? locked
  if (!shieldScreenHere) return null
  return (
    <section className="card">
      <Switch label="Shield the screen" hint={PHONE ? 'No screenshots, nothing to see in the list of open apps, and no presses through what another app lays over it.' : 'Asks the system to keep this window out of screenshots, recordings and screen sharing. Newer versions of macOS don’t always do that, so look before you share your screen.'} on={on} onChange={(on) => (on ? shieldScreen.set(true) : askFirst('Turn the shield off?', () => shieldScreen.set(false)))} />
      {field}
    </section>
  )
}

const UNHEARD = 'While it’s locked, no messages or calls reach this device. When you unlock it, you get what the server still has, and see which calls you missed.'

const FORGOTTEN = 'If you forget it, nobody can open these chats. You can sign in again with your password then and approve this device with your recovery key, but only the messages that the server still has come back.'

function LockPage() {
  const { has_passcode: on, short_passcode: short } = useStore(app)
  const after = locksAfter(useStore(lockAfter))
  const [asking, setAsking] = useState<null | 'change' | 'off'>(null)
  const [field, askFirst] = useAskFirst()
  if (!on) {
    return (
      <div className="stack">
        <p>Nacre then asks for a passcode after a while without use, and encrypts what’s on this device with it. {UNHEARD}</p>
        <p>It’s another one than the code of your phone or computer, and nobody can reset it. {FORGOTTEN}</p>
        <PasscodeForm onDone={() => say('App lock is on')} />
        <ShieldSwitch />
      </div>
    )
  }
  return (
    <div className="stack">
      <p>Everything on this device is encrypted with your passcode. {FORGOTTEN}</p>
      {short && <p className="notice"><ShieldAlert size={18} aria-hidden /> Your passcode is short, so it’s quickly guessed. Change it to one with at least 6 characters.</p>}
      <Field label="Lock after" hint={`Not during a call, and later during a recording or while something plays. ${UNHEARD}`}>{(id) => (
        <select id={id} value={after} onChange={(event) => {
          const minutes = Number(event.target.value)
          if (minutes <= after) lockAfter.set(minutes)
          else askFirst(`Lock only after ${LOCKS_AFTER[minutes]}?`, () => lockAfter.set(minutes))
        }}>
          {Object.entries(LOCKS_AFTER).map(([minutes, label]) => <option key={minutes} value={minutes}>{label}</option>)}
        </select>
      )}</Field>
      {field}
      <ShieldSwitch />
      <Button onClick={() => attempt(lockNow())}><LockKeyhole size={17} aria-hidden /> Lock now</Button>
      {asking === 'change'
        ? <PasscodeForm changing onDone={() => { say('Your passcode is changed'); setAsking(null) }} />
        : <Button look="plain" onClick={() => setAsking('change')}>Change passcode</Button>}
      <Button look="plain" className="danger-text" onClick={() => setAsking('off')}>Turn app lock off</Button>
      {asking === 'off' && <OneField title="Turn app lock off?" label="Your passcode" action="Turn off" secret danger onDone={async (current) => {
        if (current !== null) {
          if (!(await attempt(run('app.set_passcode', { passcode: null, current }).then(() => true)))) return
          say('App lock is off')
        }
        setAsking(null)
      }} />}
    </div>
  )
}

function PasscodeForm({ changing, onDone }: { changing?: boolean; onDone: () => void }) {
  const [current, setCurrent] = useState('')
  const [first, setFirst] = useState('')
  const [second, setSecond] = useState('')
  const [problem, setProblem] = useState<{ code: string; text: string } | null>(null)
  const [busy, setBusy] = useState(false)
  const old = ['wrong_passcode', 'wait'].includes(problem?.code ?? '')
  const here = useRef(true)
  useEffect(() => {
    here.current = true
    return () => void (here.current = false)
  }, [])
  return (
    <form className="stack" onSubmit={async (event) => {
      event.preventDefault()
      if (first !== second) return setProblem({ code: 'different', text: 'The two passcodes aren’t the same.' })
      setBusy(true)
      try {
        await run('app.set_passcode', { passcode: first, ...(changing && { current }) })
        onDone()
      } catch (error) {
        // Whoever has left the page would believe that the new one counts.
        if (!here.current) return say(changing ? `Your passcode is still the old one. ${words(error)}` : `App lock isn’t on. ${words(error)}`, 'error')
        setProblem({ code: code(error), text: words(error) })
        setBusy(false)
      }
    }}>
      {changing && <Field label="Passcode now" error={old ? problem!.text : null}>{(id) => <input id={id} type="password" value={current} onChange={(event) => { setCurrent(event.target.value); setProblem(null) }} autoComplete="off" autoFocus required />}</Field>}
      <Field label={changing ? 'New passcode' : 'Passcode'} hint="At least 6 characters. Several words are the safest.">{(id) => <input id={id} type="password" value={first} onChange={(event) => { setFirst(event.target.value); setProblem(null) }} autoComplete="new-password" minLength={6} required />}</Field>
      <Field label="Again" error={problem && !old ? problem.text : null}>{(id) => <input id={id} type="password" value={second} onChange={(event) => { setSecond(event.target.value); setProblem(null) }} autoComplete="new-password" required />}</Field>
      <Button type="submit" look="main" busy={busy}>{changing ? 'Change' : 'Turn on'}</Button>
    </form>
  )
}

function NotificationsPage() {
  const now = useStore(notify)
  const locks = useStore(app).has_passcode
  const receipts = useStore(readReceipts)
  const connected = useStore(stayConnected)
  const [field, askFirst] = useAskFirst()
  // What the system doesn't allow isn't on, whatever was chosen here.
  const on = useStore(permitted) && now.on
  const rings = useStore(callsShown)
  useEffect(() => void askSystem(), [])
  return (
    <div className="stack">
      <section className="card">
        <Switch label="Show notifications" hint={PHONE && !window.NacreScreen ? 'An iPhone or iPad only shows them while Nacre is open. Nothing arrives while it’s closed.' : ENDS_WITH_WINDOW ? 'Closing the window closes Nacre, and nothing arrives then. You can make the window small instead.' : on && !rings ? 'Calls are switched off for Nacre in Android’s settings, so this phone doesn’t ring while another app is open.' : on && REFUSES_SILENTLY ? 'If nothing shows, allow notifications for Nacre in your system’s settings too.' : undefined} on={on} onChange={async (on) => {
          if (on && !(await allowNotifications())) return say('Allow notifications for Nacre in your system’s settings.', 'error')
          notify.set({ ...now, on })
        }} />
        <Switch label="Show names and messages in them" hint={SYSTEM_KEEPS_THEM ? 'Otherwise they only say that there’s something new. Your system keeps them until you clear them there, also when a message is deleted, when Nacre is locked, or after you sign out.' : 'Otherwise they only say that there’s something new.'} on={now.show_content} disabled={!on} onChange={(show_content) => (show_content ? askFirst('Show names and messages?', () => notify.set({ ...notify.get(), show_content })) : notify.set({ ...now, show_content }))} />
        {field}
        {window.NacreScreen && <Switch label="Stay connected" hint={`Messages and calls reach you while another app is open${locks ? ', until Nacre locks' : ''}. Android shows a small notice for it.`} on={(on || (now.on && rings)) && connected} disabled={!on && !(now.on && rings)} onChange={stayConnected.set} />}
      </section>
      <section className="card">
        <Switch label="Read receipts" hint="Others see when you’ve read their messages. An answer shows it too, and that you’re writing shows either way. This holds on all your devices." on={receipts} onChange={(on) => (on ? askFirst('Show others what you’ve read?', () => chooseReceipts(true)) : chooseReceipts(false))} />
      </section>
    </div>
  )
}

function LookPage() {
  const now = useStore(theme)
  const scale = useStore(textSize)
  return (
    <div className="stack">
      <div className="choices three" role="radiogroup" aria-label="Theme" onKeyDown={arrows}>
        {([['system', 'Like the system'], ['light', 'Light'], ['dark', 'Dark']] as [Theme, string][]).map(([value, label]) => (
          <button key={value} type="button" role="radio" aria-checked={now === value} onClick={() => theme.set(value)}>{label}</button>
        ))}
      </div>
      <Field label="Text size">{(id) => <input id={id} type="range" min={0.85} max={1.4} step={0.05} value={scale} onChange={(event) => textSize.set(Number(event.target.value))} />}</Field>
      <div className="sample"><span className="bubble">See you at the harbour?</span><span className="bubble own">On my way.</span></div>
    </div>
  )
}

function BlockedPage() {
  const [people, setPeople] = useState<string[] | null>(null)
  const [busy, setBusy] = useState<string[]>([])
  /** The whole row is the button, and a finger that scrolls touches it. */
  const [asking, setAsking] = useState<string | null>(null)
  const online = useStore(connection) !== 'offline'
  const [problem, setProblem] = useState<string | null>(null)
  const newest = useRef(0)
  const unblock = async (user: string) => {
    setBusy((all) => [...all, user])
    if (await attempt(run('people.block', { user, on: false }).then(() => true))) ++newest.current && setPeople((all) => all!.filter((one) => one !== user))
    setBusy((all) => all.filter((one) => one !== user))
  }
  const load = useCallback(() => {
    const mine = ++newest.current
    setProblem(null)
    return run<{ people: string[] }>('people.blocked').then(({ people }) => { if (mine === newest.current) setPeople(people) }, (error) => { if (mine === newest.current) setProblem(words(error)) })
  }, [])
  useEffect(() => void load(), [load, online])
  useEffect(() => listen('people.blocked', () => void load()), [load])
  if (!people) return problem ? <NotLoaded problem={problem} again={load} /> : <span className="spinner" />
  if (people.length === 0) return <p>You haven’t blocked anyone.</p>
  return (
    <div className="people">
      {people.map((user) => (
        <PersonRow key={user} person={{ user_id: user, name: null, avatar: null }} end={busy.includes(user) ? <span className="spinner" /> : <span className="link">Unblock</span>} onClick={() => { if (!busy.includes(user)) setAsking(user) }} />
      ))}
      {asking && (
        <Confirm title="Unblock?" action="Unblock" onDone={(yes) => { setAsking(null); if (yes) void unblock(asking) }}>
          <p>{asking} can write to you and call you again. Your reactions and changes from meanwhile go to them now. A message that says “Not sent” waits for “Try again”.</p>
        </Confirm>
      )}
    </div>
  )
}

function AccountPage({ onDevices }: { onDevices?: () => void }) {
  const calling = usePart(call, (now) => now !== null)
  const [asking, setAsking] = useState<null | 'proof' | 'recovery' | 'seen' | 'delete'>(null)
  const deletes = useRef(asking)
  deletes.current = asking
  const [old, setOld] = useState('')
  const [next, setNext] = useState('')
  const [again, setAgain] = useState('')
  const [others, setOthers] = useState(false)
  const [problem, setProblem] = useState<{ code: string; text: string } | null>(null)
  const [busy, setBusy] = useState(false)
  const here = useRef(true)
  useEffect(() => { here.current = true; return () => void (here.current = false) }, [])
  if (asking === 'recovery') return <div className="embedded"><Recovery onDone={(made) => { if (made) say('Your new recovery key is ready'); setAsking(null) }} /></div>
  return (
    <div className="stack">
      {onDevices && <p>Change your password first. Then remove the device that isn’t yours, under <button type="button" className="link" onClick={onDevices}>Devices</button>.</p>}
      <form className="stack" onSubmit={async (event) => {
        event.preventDefault()
        // A slip in it would show only at the next sign-in, and there's no way back then.
        if (next !== again) return setProblem({ code: 'different', text: 'The two passwords aren’t the same.' })
        setBusy(true)
        // Without a connection nothing goes out at all.
        const cut = connection.get() === 'offline'
        try {
          const stay = await run('account.change_password', { old, new: next, sign_out_others: others }).then(() => null, (error) => {
            if (code(error) !== 'others_stay') throw error
            return words(error)
          })
          if (stay) saidLater(stay, app.get().phase === 'locked')
          else say('Your password is changed')
          setOld('')
          setNext('')
          setAgain('')
          setProblem(null)
        } catch (error) {
          const unknown = !(code(error) === 'offline' && cut) && ['offline', 'server', 'internal', 'locked', 'signed_out'].includes(code(error)) && 'The server didn’t say whether your password is changed. Try both at the next sign-in, or change it once more.'
          setProblem({ code: code(error), text: unknown || words(error) })
          // Whoever has left this page would take the new one for theirs.
          if (!here.current || deletes.current) saidLater(unknown || (['others_out', 'others_unclear'].includes(code(error)) ? words(error) : `Your password isn’t changed. ${words(error)}`), code(error) === 'locked')
        }
        setBusy(false)
      }}>
        <ReadAlong />
        <Field label="Password now" error={problem?.code === 'wrong_password' ? 'That isn’t your password.' : null}>{(id) => <input id={id} type="password" value={old} onChange={(event) => { setOld(event.target.value); setProblem(null) }} autoComplete="current-password" required />}</Field>
        <Field label="New password" hint="At least 10 characters." error={problem && !['wrong_password', 'different'].includes(problem.code) ? problem.text : null}>{(id) => <input id={id} type="password" value={next} onChange={(event) => { setNext(event.target.value); setProblem(null) }} autoComplete="new-password" minLength={10} maxLength={512} required />}</Field>
        <Field label="Again" error={problem?.code === 'different' ? problem.text : null}>{(id) => <input id={id} type="password" value={again} onChange={(event) => { setAgain(event.target.value); setProblem(null) }} autoComplete="new-password" required />}</Field>
        <Switch label="Sign out my other devices" hint="Turn this on if someone may know your password. Those devices clear everything they hold once Nacre is opened there with a connection. If one was stolen, also choose “Someone saw my recovery key”." on={others} onChange={setOthers} />
        <Button type="submit" busy={busy}>Change password</Button>
      </form>
      <section className="card">
        <Row icon={KeyRound} title="Make a new recovery key" hint="The old one stops working. If someone may have seen it, choose the next one instead." onClick={() => setAsking('proof')} />
        <Row icon={KeyRound} title="Someone saw my recovery key" hint="Get a new security identity as well, and tell your contacts." onClick={() => setAsking('seen')} />
        <Row icon={Trash2} title="Delete account" danger onClick={() => setAsking('delete')} />
      </section>
      {asking === 'proof' && <Prove title="Make a new recovery key" action="Go on" onDone={(proven) => setAsking(proven ? 'recovery' : null)}><p>The old one stops working. Have somewhere safe ready for the new one.</p></Prove>}
      {asking === 'seen' && <StartOver seen onClose={() => setAsking(null)} />}
      {asking === 'delete' && (
        <OneField title="Delete your account?" label="Your password" action="Delete for good" secret danger onDone={async (password) => {
          if (password === null) return setAsking(null)
          if (!(await attempt(run('account.delete', { password }).then(() => true, late(() => !here.current || deletes.current !== 'delete', 'Your account isn’t deleted.', 'your account is deleted. Nacre finds out as soon as there’s a connection'))))) return
          say('Your account is deleted.')
          setAsking(null)
        }}>
          {calling && <p>Your call ends.</p>}
          <StillWaits />
          <p>Your account and your backup go, and your chats on this device. Your other devices delete theirs once Nacre is opened there with a connection. Others keep what you sent them. The server keeps your address and its public keys, and your name in groups for as long as these are there. In a group whose only admin you are, another member becomes admin. This can’t be undone, and nobody can use the address again.</p>
        </OneField>
      )}
    </div>
  )
}

function LicencesPage() {
  const [text, setText] = useState('')
  useEffect(() => {
    fetch('./licences.txt').then((answer) => (answer.ok ? answer.text() : 'The list is missing from this build.')).then(setText, () => setText('The list can’t be opened right now.'))
  }, [])
  return (
    <>
      <p><Shield size={15} aria-hidden /> Nacre is built on open source software, among it Matrix, vodozemac, libcrux and LiveKit.</p>
      <pre className="licences">{text}</pre>
    </>
  )
}
