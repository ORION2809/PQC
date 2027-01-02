import { ArrowRight, Check, Copy, Download, Hourglass, KeyRound, LockKeyhole, ShieldAlert, Smartphone } from 'lucide-react'
import { type FormEvent, type ReactNode, useEffect, useId, useRef, useState } from 'react'
import { Button, Cancel, Confirm, Dialog, Field, Mark, onEnter, useHeld } from '../parts/basics'
import { call } from '../call'
import { code, run, words } from '../engine'
import { unlock } from '../lock'
import { app, attempt, connection, kept, newRecovery, readAlong, recoveryInSettings, recoveryKept, recoveryLater, recoveryRefused, refresh, refusedToday, rooms, say, saidLater, signedOutByServer, signOut, takeIn, usedBefore, usePart, useSecretOnScreen, useStore } from '../store'
import { shortName, counted } from '../format'
import { AskSignOut } from '../parts/SignOut'
import type { AppState } from '../types'
import { clearCopy, clearOnReturn, copySecret, LINUX, MAC, PHONE, saveFile } from '../system'

const server = kept('server', '', true)

function Frame({ title, lead, children }: { title: ReactNode; lead?: ReactNode; children: ReactNode }) {
  const heading = useRef<HTMLHeadingElement>(null)
  // The button that led here is gone, and nobody who listens to the screen would know that something new is on it.
  useEffect(() => {
    if (document.activeElement === document.body) heading.current?.focus({ preventScroll: true })
  }, [typeof title === 'string' ? title : null])
  return (
    <main className="start">
      <div className="start-art" aria-hidden>
        <Shell />
        <span className="shell-light" />
        <div className="start-brand">
          <div className="wordmark"><Mark size={34} onDark /><span>Nacre</span></div>
          <p>Private today. <em>Private after quantum.</em></p>
          <small>Messages and calls encrypted against the computers of today and the quantum computers of tomorrow, on a server of your own.</small>
        </div>
      </div>
      <section className="start-panel">
        <div className="start-inner">
          <div className="wordmark"><Mark size={34} /><span>Nacre</span></div>
          <h1 ref={heading} tabIndex={-1} style={{ outline: 'none' }}>{title}</h1>
          {lead && <p className="lead">{lead}</p>}
          {children}
        </div>
      </section>
    </main>
  )
}

/** Layers of a shell. Each stands for a key that is thrown away after use. */
export function Shell() {
  const id = useId()
  return (
    <svg viewBox="0 0 600 600" className="shell">
      <defs>
        <linearGradient id={id} x1="0" y1="0" x2="1" y2="1">
          <stop offset="0" stopColor="#fff4e6" />
          <stop offset=".3" stopColor="#a9dcd3" />
          <stop offset=".55" stopColor="#f3c3b8" />
          <stop offset=".8" stopColor="#b9cbf0" />
          <stop offset="1" stopColor="#f6ead9" />
        </linearGradient>
        <radialGradient id={`${id}-glow`} cx="0.42" cy="0.52" r="0.45">
          <stop offset="0" stopColor="#fff4e6" stopOpacity="0.28" />
          <stop offset="1" stopColor="#fff4e6" stopOpacity="0" />
        </radialGradient>
      </defs>
      <circle cx="300" cy="300" r="300" fill={`url(#${id}-glow)`} />
      {Array.from({ length: 24 }, (_, ring) => (
        <ellipse
          key={ring}
          cx={300 + ring * 3.2}
          cy={330 - ring * 6.5}
          rx={286 - ring * 11.8}
          ry={262 - ring * 11}
          transform={`rotate(${-24 + ring * 2.1} 300 300)`}
          fill="none"
          stroke={`url(#${id})`}
          strokeWidth={ring % 4 === 0 ? 2.8 : 1.1}
          opacity={0.22 + ring * 0.028}
        />
      ))}
    </svg>
  )
}

export function Welcome() {
  const [mode, setMode] = useState<'register' | 'login'>(signedOutByServer.get() || usedBefore.get() ? 'login' : 'register')
  const [address, setAddress] = useState(() => server.get() || (signedOutByServer.get()?.server ?? ''))
  const [username, setUsername] = useState('')
  const [name, setName] = useState('')
  const [password, setPassword] = useState('')
  const [again, setAgain] = useState('')
  const [invite, setInvite] = useState('')
  const [needsInvite, setNeedsInvite] = useState(false)
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<{ code: string; text: string } | null>(null)
  const creating = mode === 'register'
  // On a small phone what went wrong can stand far above the button.
  useEffect(() => {
    if (problem) document.querySelector('.field-error')?.closest('.field, .field-error')?.scrollIntoView({ block: 'center' })
  }, [problem])
  const out = useStore(signedOutByServer)
  const wrong = (codes: string[]) => (problem && codes.includes(problem.code) ? problem.text : null)

  async function submit(event: FormEvent) {
    event.preventDefault()
    // Nobody sees what they type here, and there's no way back to an account whose password has a slip in it.
    if (creating && password !== again) return setProblem({ code: 'different', text: 'The two passwords aren’t the same.' })
    setBusy(true)
    setProblem(null)
    // What is copied from another app can hold signs that nobody sees. In a password they stay.
    const plain = (text: string) => text.replace(/\p{Cf}/gu, '').trim()
    server.set(plain(address))
    try {
      await run(creating ? 'account.register' : 'account.login', {
        server: plain(address),
        username: plain(username),
        password,
        ...(creating && { name: name.trim() || undefined, invite_code: plain(invite) || undefined }),
      })
      signedOutByServer.set(null)
      setPassword('')
      setAgain('')
    } catch (error) {
      if (code(error) === 'needs_invite_code') setNeedsInvite(true)
      // Once that is answered, they press the button again.
      if (code(error) === 'read_along') {
        asksAboutReading(address.trim(), () => setProblem(null))
      }
      setProblem({ code: code(error), text: words(error) })
      setBusy(false)
    }
  }

  const known = ['different', 'bad_server', 'read_along', 'name_taken', 'bad_name', 'weak_password', 'wrong_password', 'needs_invite_code']
  return (
    <Frame
      title={creating ? <>Private today, and <em>built to stay private.</em></> : 'Welcome back.'}
      lead={creating ? 'Messages and calls are encrypted against the computers of today and the quantum computers of tomorrow.' : 'Sign in, then approve this device with your recovery key or another device.'}
    >
      {out && (
        <p className="warning" role="alert">
          {out.was_deleting
            ? 'You asked to delete your account, and the server no longer knows this device. It never said that the account is gone: if you can still sign in, delete it once more, and change your password if you can’t explain that.'
            : <>The server signed this device out, so its chats were deleted here. Sign in again to get back what the server still has{out.had_lock ? ', and turn the app lock on again in Settings' : ''}. If you didn’t do that on another device, change your password. If you deleted your account, there’s nothing more to do.</>}
        </p>
      )}
      <form onSubmit={submit} className="stack">
        <Field label="Server" hint="Where your account lives. Ask whoever runs it for the address." error={wrong(['bad_server', 'read_along'])}>
          {(id) => <input id={id} value={address} onChange={(e) => { setAddress(e.target.value); setNeedsInvite(false) }} placeholder="chat.example.org" autoCapitalize="none" autoCorrect="off" spellCheck={false} required />}
        </Field>
        {creating && (
          <Field label="Your name" hint="People you write to see it, and so does the server.">
            {(id) => <input id={id} value={name} onChange={(e) => setName(e.target.value)} autoComplete="name" maxLength={60} />}
          </Field>
        )}
        <Field label="Username" hint={creating ? 'It’s part of your address, by which others find you, and can’t be changed later.' : undefined} error={wrong(['name_taken', 'bad_name'])}>
          {(id) => <input id={id} value={username} onChange={(e) => setUsername(e.target.value)} autoComplete="username" autoCapitalize="none" autoCorrect="off" spellCheck={false} required />}
        </Field>
        <Field label="Password" hint={creating ? 'At least 10 characters. It never opens your messages by itself, but whoever has it sees who you write with and when, and can start over in your name. Then they could sign out your devices, and those delete their chats.' : undefined} error={wrong(['weak_password', 'wrong_password'])}>
          {(id) => <input id={id} type="password" value={password} onChange={(e) => setPassword(e.target.value)} autoComplete={creating ? 'new-password' : 'current-password'} minLength={creating ? 10 : 1} maxLength={creating ? 512 : undefined} required />}
        </Field>
        {creating && (
          <Field label="Again" error={wrong(['different'])}>
            {(id) => <input id={id} type="password" value={again} onChange={(e) => setAgain(e.target.value)} autoComplete="new-password" required />}
          </Field>
        )}
        {creating && needsInvite && (
          <Field label="Invite code" error={wrong(['needs_invite_code'])}>
            {(id) => <input id={id} value={invite} onChange={(e) => setInvite(e.target.value)} autoCapitalize="none" autoCorrect="off" spellCheck={false} required />}
          </Field>
        )}
        {problem && !known.includes(problem.code) && <p className="field-error" role="alert">{problem.text}</p>}
        <Button type="submit" look="main" wide busy={busy}>{creating ? 'Create account' : 'Sign in'}</Button>
        {creating && <p className="small-print">Your messages live on your devices. The server keeps an encrypted copy, for as long as whoever runs it wants.</p>}
      </form>
      <button type="button" className="link" disabled={busy} onClick={() => { setMode(creating ? 'login' : 'register'); setProblem(null) }}>
        {creating ? 'I already have an account' : 'Create a new account'}
      </button>
    </Frame>
  )
}

/** What a new phone gets, in one sentence. A server that says nothing may still delete. */
function useKeeps() {
  const [days, setDays] = useState<number | null>(null)
  useEffect(() => { void run<{ days: number | null }>('account.server_keeps').then((answer) => setDays(answer.days), () => {}) }, [])
  return days
    ? `The server deletes messages and files after ${counted(days, 'day')}. Your devices keep them, except for files that nobody opened, if they’re large or very many came at once. A new phone gets only the last ${counted(days, 'day', false)}.`
    : 'A new phone gets only the messages and files that the server still has. Older ones stay on your other devices.'
}

/**
 * Clears the clipboard when the person comes back from where they kept the key. Some systems let a
 * page do that only while it is in front, or right after a press, so it tries at each of these.
 * While they check their copy they may bring its last letters along, so then it waits for the end.
 */
function useClearedCopy(copied: boolean, checking: boolean, done: () => void, leaves: () => void) {
  useEffect(() => (copied && !checking ? clearOnReturn(done, leaves) : undefined), [copied, checking])
  // The app can lock in the background, and this screen is gone before anybody comes back.
  useEffect(() => () => { if (copied) void clearCopy().catch(() => clearOnReturn()) }, [copied])
}

/** A key that was pasted from somewhere else still lies on the clipboard, and the next app could read it. What was
 *  copied since goes as well then: nobody can look what it is without asking the person. */
function usePasted() {
  const pasted = useRef(false)
  const clear = () => { if (pasted.current) void clearCopy().catch(() => clearOnReturn()); pasted.current = false }
  useEffect(() => clear, [])
  return () => { pasted.current = true }
}

/** Shows the recovery key once, and goes on only when it was really kept. In the settings with `onDone`, which hears whether there's a new key. */
export function Recovery({ onDone }: { onDone?: (made: boolean) => void }) {
  const inSettings = Boolean(onDone)
  // Whoever closes the settings before the new key was kept sees it again on the big screen.
  useEffect(() => {
    if (!inSettings) return
    recoveryInSettings.set(true)
    return () => recoveryInSettings.set(false)
  }, [inSettings])
  const { busy, key } = useStore(newRecovery)
  useSecretOnScreen(key !== null)
  /** For which one the password is asked: whoever said already that the old key is lost isn't asked about that again. */
  const [asking, setAsking] = useState<false | 'with' | 'without'>(false)
  const [oldBackup, setOldBackup] = useState(false)
  const [checking, setChecking] = useState(false)
  const [typed, setTyped] = useState('')
  const [wrong, setWrong] = useState(false)
  const [copied, setCopied] = useState(false)
  const [onlyCopied, setOnlyCopied] = useState(false)
  /** They were somewhere else since, and can have pasted it there. Emptying the clipboard may have to wait for a press. */
  const wasAway = useRef(false)
  useClearedCopy(copied, checking, () => setCopied(false), () => { wasAway.current = true })
  const keeps = useKeeps()
  const [waits, setWaits] = useState(false)
  const [has, setHas] = useState(false)
  /** It needs the server, and what is on this device doesn't. */
  const offline = useStore(connection) === 'offline'
  const refused = useStore(recoveryRefused)
  const hasChats = usePart(rooms, (all) => Boolean(all?.length))
  const parts = key?.split(' ') ?? []
  const last = parts.slice(-1)[0] ?? ''

  async function create(withoutOld = false) {
    const before = recoveryKept.get()
    const mine = { busy: true, key: null }
    newRecovery.set(mine)
    // Whoever writes the new key down isn't taken to the chats when the line breaks.
    recoveryLater.set(false)
    recoveryRefused.set(false)
    recoveryKept.set(false)
    let made: string | null = null
    try {
      made = (await run<{ recovery_key: string }>('trust.create_recovery', { without_old: withoutOld })).recovery_key
    } catch (error) {
      // Once it began, the old key may be gone, so a new one has to be made. When the app locked meanwhile, the engine knows whether it had begun.
      if (code(error) !== 'recovery') recoveryKept.set(before)
      else recoveryRefused.set(connection.get() !== 'offline')
      if (code(error) === 'needs_proof') setAsking(withoutOld ? 'without' : 'with')
      else if (code(error) === 'old_backup') setOldBackup(true)
      else say(words(error), 'error')
    }
    // It isn't kept here either when the app locked meanwhile.
    if (newRecovery.get() === mine) newRecovery.set({ busy: false, key: made })
  }

  if (!key) {
    return (
      <Frame title="Make a recovery key." lead="It opens your messages on a new phone. Nobody else has it, not even your server, so nobody can reset it for you.">
        <ul className="points">
          <li><KeyRound size={18} aria-hidden /> It approves your next device.</li>
          <li><LockKeyhole size={18} aria-hidden /> It opens the messages that the server still has.</li>
          <li data-testid="server-keeps"><Hourglass size={18} aria-hidden /> {keeps}</li>
        </ul>
        <Button look="main" wide busy={busy} onClick={() => create()}>Create recovery key</Button>
        {app.get().recovery_made && !busy && <button type="button" className="link" onClick={() => setHas(true)}>I already kept the one from before</button>}
        {(offline || refused) && hasChats && !inSettings && !busy && <button type="button" className="link" onClick={() => { recoveryLater.set(true); if (refused) setTimeout(remind, REMINDS); onDone?.(false) }}>{offline ? 'Look at your chats until there’s a connection' : 'Look at your chats, and try again later'}</button>}
        {!inSettings && !busy && <SignOut noKey />}
        {has && <KeptBefore onClose={() => setHas(false)} onKept={(state) => { setHas(false); recoveryKept.set(true); takeIn(state); onDone?.(true) }} />}
        {asking && <Prove title="Make a new recovery key" action="Go on" onDone={(proven) => { setAsking(false); if (proven) void create(asking === 'without') }} />}
        {oldBackup && <OldBackup onClose={() => setOldBackup(false)} onOpened={() => setOldBackup(false)} onLost={() => { setOldBackup(false); void create(true) }} />}
      </Frame>
    )
  }
  if (!checking) {
    return (
      <Frame title="Keep this somewhere safe." lead="A password manager or paper is good. This is the only time it’s shown.">
        <div className="recovery-key" data-testid="recovery-key">{parts.map((part, index) => <span key={index}>{part}</span>)}</div>
        <div className="pair">
          <Button onClick={async () => {
            if (await copySecret(key).then(() => false, () => true)) return say('That couldn’t be copied. Save it as a file, or write it down.', 'error')
            wasAway.current = false
            setCopied(true)
            setOnlyCopied(false)
            say('Copied. Other apps can read it until you come back here.')
          }}><Copy size={17} aria-hidden /> Copy</Button>
          <Button onClick={async () => { if (await attempt(saveFile('nacre-recovery-key.txt', new Blob([`Nacre recovery key\n\n${key}\n`], { type: 'text/plain' }), true))) { wasAway.current = true; setOnlyCopied(false); say('Saved.') } }}><Download size={17} aria-hidden /> Save file</Button>
        </div>
        {copied && onlyCopied && <p className="notice" role="alert"><ShieldAlert size={18} aria-hidden /> So far it’s only on the clipboard, and that will be emptied. Paste it into a password manager or a note first, or write it down. Then go on.</p>}
        <Button look="main" wide onClick={() => {
          // Nobody has left the app since, so it can't be anywhere else yet. What is on the clipboard would pass for a copy.
          if (copied && !onlyCopied && !wasAway.current) return setOnlyCopied(true)
          if (copied) { void clearCopy().catch(() => clearOnReturn()); setCopied(false) }
          setChecking(true)
        }}>I kept it <ArrowRight size={17} aria-hidden /></Button>
        <p className="small-print">Capital and small letters count. {keeps} The file isn’t locked: whoever opens it has your key.</p>
      </Frame>
    )
  }
  return (
    <Frame title="Check your copy." lead="Type the last group of letters from where you kept the key.">
      <form className="stack" onSubmit={async (event) => {
        event.preventDefault()
        if (waits) return
        // Whoever brings the whole key along from their copy has shown even more.
        // Some keep it with dashes, or without the spaces.
        const signs = (text: string) => text.replace(/[^a-z\d]/gi, '')
        if (![last, key].map(signs).includes(signs(typed.replace(/^\s*Nacre recovery key\s/i, '')))) return setWrong(true)
        // First what the engine says of it: without that, the start screen would take the settings' place for a moment.
        let state: AppState
        setWaits(true)
        try {
          state = await run<AppState>('trust.recovery_kept', { recovery_key: key })
        } catch (error) {
          setWaits(false)
          say(words(error), 'error')
          // Another device made a key meanwhile, so this one opens nothing or not everything.
          const newer = code(error) === 'newer_recovery_key'
          if (!newer && code(error) !== 'recovery') return
          setChecking(false)
          setTyped('')
          newRecovery.set({ busy: false, key: null })
          recoveryKept.set(newer)
          if (newer) onDone?.(false)
          return
        }
        setWaits(false)
        setCopied(false)
        newRecovery.set({ busy: false, key: null })
        recoveryKept.set(true)
        takeIn(state)
        onDone?.(true)
      }}>
        <Field label="Last group" hint={`It has ${last.length} characters.`} error={wrong ? 'That’s not the last group. Look at your copy again.' : null}>
          {(id) => <input id={id} value={typed} onChange={(e) => { setTyped(e.target.value); setWrong(false) }} className="mono" autoCapitalize="none" autoCorrect="off" autoComplete="off" spellCheck={false} autoFocus />}
        </Field>
        <div className="pair">
          <Button aria-disabled={waits || undefined} onClick={() => waits || setChecking(false)}>Show the key again</Button>
          <Button type="submit" look="main" busy={waits}><Check size={17} aria-hidden /> Done</Button>
        </div>
      </form>
    </Frame>
  )
}

/** Without a working key the older messages are gone with the phone. So whoever put it off is asked again, but not in a call. */
const REMINDS = 6 * 3600_000
const remind = () => void import('../call').then(({ inCall }) => { if (inCall()) setTimeout(remind, 600_000); else recoveryLater.set(false) })

/** The app was closed or locked after the key was saved, and before anybody could say so. */
function KeptBefore({ onClose, onKept }: { onClose: () => void; onKept: (state: AppState) => void }) {
  const [typed, setTyped] = useState('')
  const [problem, setProblem] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const held = useHeld(busy)
  const onPaste = usePasted()
  return (
    <Dialog title="The key from before" onClose={held ? undefined : onClose}>
      <form className="stack" onSubmit={async (event) => {
        event.preventDefault()
        if (busy) return
        setBusy(true)
        try {
          onKept(await run<AppState>('trust.recovery_kept', { recovery_key: typed, from_copy: true }))
        } catch (error) {
          setProblem(!['wrong_recovery_key', 'recovery'].includes(code(error)) ? words(error) : 'That key doesn’t open your account. Look at your copy again, or make a new one.')
          setBusy(false)
        }
      }}>
        <Field label="Recovery key" hint="The whole key, from where you kept it." error={problem}>
          {(id) => <input id={id} value={typed} onChange={(e) => { setTyped(e.target.value); setProblem(null) }} onPaste={onPaste} className="mono" autoCapitalize="none" autoCorrect="off" autoComplete="off" spellCheck={false} required />}
        </Field>
        <Button type="submit" look="main" busy={busy}>Go on</Button>
      </form>
    </Dialog>
  )
}

/** Before something that only the owner may do. Not the passcode, which belongs to this device alone. */
/** Somebody said yes to that weeks ago, maybe, and types a new password now because the old one is known. */
export function ReadAlong() {
  return useStore(app).read_along ? <p className="warning">Something on the way to your server can read this password. Use another network if you can.</p> : null
}

export function Prove({ title, action, children, onDone }: { title: string; action: string; children?: ReactNode; onDone: (proven: boolean) => void }) {
  const [value, setValue] = useState('')
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<string | null>(null)
  const held = useHeld(busy)
  const here = useRef(true)
  useEffect(() => { here.current = true; return () => void (here.current = false) }, [])
  async function prove(event: FormEvent) {
    event.preventDefault()
    setBusy(true)
    try {
      await run('account.prove', { password: value })
      // Whoever closed the window didn't want it any more.
      if (here.current) onDone(true)
    } catch (error) {
      setProblem(code(error) === 'wrong_password' ? 'That isn’t your password.' : words(error))
      setBusy(false)
    }
  }
  return (
    <Dialog title={title} onClose={held ? undefined : () => onDone(false)}>
      {children}
      <form className="stack" onSubmit={prove}>
        <ReadAlong />
        <Field label="Your password" error={problem}>
          {(id) => <input id={id} type="password" value={value} onChange={(event) => { setValue(event.target.value); setProblem(null) }} autoComplete="off" autoFocus required />}
        </Field>
        <div className="pair">
          <Button disabled={held} onClick={() => onDone(false)}>Cancel</Button>
          <Button type="submit" look="main" busy={busy}>{action}</Button>
        </div>
      </form>
    </Dialog>
  )
}

export function Approve() {
  useSecretOnScreen()
  const state = useStore(app)
  const [key, setKey] = useState('')
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<string | null>(null)
  const [waiting, setWaiting] = useState(false)
  const [lost, setLost] = useState(false)
  /** A whole key opened nothing. A server that wants the person to start over can bring that about. */
  const [doubt, setDoubt] = useState(false)
  const onPaste = usePasted()
  if (state.protection && !state.protection.identity) return <NoIdentity />
  return (
    <Frame
      title={state.replaced ? 'Your security keys were replaced.' : 'Approve this device.'}
      lead={state.replaced ? <>Somebody started over in the name of {shortName(state.user_id ?? '')}. If that was you, on another device, approve this one with that device or with the new recovery key. If it wasn’t, your server may show something false for a moment. So close Nacre first, open it again later, and look on another device of yours. Only if that one says the same, choose “It wasn’t me”: then somebody knows your password. You get a new password and new keys there, and then remove the device that isn’t yours, in the settings under Devices. Nobody can read your messages by that, and those on this device are still here.</> : <>You’re signed in as {shortName(state.user_id ?? '')}. Until this device is approved, it can’t read or send anything. Whoever only has your password can’t read your messages either, but could start over in your name. Your contacts would be told.</>}
    >
      <form className="stack" onSubmit={async (event) => {
        event.preventDefault()
        // Enter reaches it also while the button turns.
        if (busy) return
        setBusy(true)
        setProblem(null)
        try {
          const { restored, locked, came, on_its_way, backup, whole } = await run<Unlocked>('trust.unlock_recovery', { recovery_key: key })
          if (whole === false) say('Approved, but the server kept back the key with which you compare pictures and make a new recovery key. Another of your devices can give it to this one. If you have none, ask whoever runs the server.', 'error')
          if (locked) say('Approved, but the server’s backup doesn’t open with this key. Older messages stay closed here.', 'error')
          else if (backup === false) say('Approved. The server has no backup of older messages, so they stay closed here.', 'error')
          else if (on_its_way) say('Approved. Your older messages are still on their way, and come in by themselves.')
          else if (came === false) say('Approved, but your older messages aren’t here yet: the server didn’t hand over their backup. Nacre goes on asking for it while it’s open.', 'error')
          else say(restored ? 'Approved. The messages that the server still has are back.' : 'Approved.')
        } catch (error) {
          // A slip in typing afterwards says nothing else about it.
          if (['no_recovery_key', 'other_recovery_key', 'keys_kept_back'].includes(code(error))) setDoubt(true)
          setProblem(words(error))
        }
        setBusy(false)
      }}>
        <Field label="Recovery key" error={problem}>
          {(id) => <textarea id={id} value={key} onChange={(e) => setKey(e.target.value)} onPaste={onPaste} rows={2} className="mono" autoCapitalize="none" autoCorrect="off" autoComplete="off" spellCheck={false} required enterKeyHint="go" onKeyDown={(event) => onEnter(() => event.currentTarget.form?.requestSubmit())(event)} />}
        </Field>
        <Button type="submit" look="main" wide busy={busy}>Approve with the key</Button>
      </form>
      <div className="or"><span>or</span></div>
      <Button wide busy={waiting} onClick={async () => {
        setWaiting(true)
        await attempt(run('trust.verify', {}))
        setTimeout(() => setWaiting(false), 4000)
      }}><Smartphone size={18} aria-hidden /> Use another device</Button>
      <div className="pair links">
        <button type="button" className="link" disabled={busy} onClick={() => setLost(true)}>{state.replaced ? 'It wasn’t me' : 'I have neither'}</button>
        <SignOut />
      </div>
      {lost && <StartOver lost doubt={doubt} onClose={() => setLost(false)} />}
    </Frame>
  )
}

/** It can take a while: the last keys go to the server first. */
function SignOut({ noKey }: { noKey?: boolean }) {
  const [busy, setBusy] = useState(false)
  const [leaving, setLeaving] = useState(false)
  return (
    <>
      <button type="button" className="link" disabled={busy} aria-busy={busy} onClick={() => setLeaving(true)}>{busy ? 'Signing out…' : 'Sign out'}</button>
      {leaving && <AskSignOut noKey={noKey} onBusy={setBusy} onClose={() => setLeaving(false)} />}
    </>
  )
}

/** `locked`: the server has a backup that this key doesn’t open. `came`: false if the server had none now, or didn’t hand it over. `whole`: false if it kept one of the account’s keys to itself. */
interface Unlocked { restored: number; locked: boolean; came?: boolean; on_its_way?: boolean; backup?: boolean; whole?: boolean }

/** This device was approved but never got the key of the backup. A new recovery key would lock what's in there for good. */
function OldBackup({ onClose, onOpened, onLost }: { onClose: () => void; onOpened: () => void; onLost: () => void }) {
  useSecretOnScreen()
  const [key, setKey] = useState('')
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<string | null>(null)
  const here = useRef(true)
  useEffect(() => {
    here.current = true
    return () => void (here.current = false)
  }, [])
  const onPaste = usePasted()
  /** It may be at home in a drawer. */
  const [without, setWithout] = useState(false)
  const failed = (why: string) => {
    // Whoever has closed the window waits for messages that don't come.
    if (!here.current) return say(`Your older messages aren’t open. ${why}`, 'error')
    setProblem(why)
    setBusy(false)
  }
  return (
    <Dialog title="Open your older messages first?" onClose={onClose} footer={
      <>
        <Button look="plain" disabled={busy} onClick={() => setWithout(true)}>I don’t have the key</Button>
        <Button look="main" busy={busy} disabled={!key.trim()} onClick={async () => {
          setBusy(true)
          try {
            const { locked, came, on_its_way } = await run<Unlocked>('trust.unlock_recovery', { recovery_key: key })
            if (!locked) {
              if (on_its_way) say('That’s the right key. Your older messages are on their way, and come in by themselves.')
              else if (came === false) say('That’s the right key, but the server didn’t hand over the backup yet. Nacre goes on asking for it while it’s open.', 'error')
              else say('Your older messages are back.')
              return onOpened()
            }
            failed('The server’s backup doesn’t open with this key.')
          } catch (error) {
            failed(words(error))
          }
        }}>Open them</Button>
      </>
    }>
      <p>The server has a backup that this device can’t open yet. Your present recovery key opens it, and goes on working.</p>
      <p>Without that key you can still make a new one. Messages that only the backup has are lost then.</p>
      <Field label="Recovery key" error={problem}>
        {(id) => <textarea id={id} value={key} onChange={(event) => { setKey(event.target.value); setProblem(null) }} onPaste={onPaste} rows={2} className="mono" autoCapitalize="none" autoCorrect="off" autoComplete="off" spellCheck={false} autoFocus />}
      </Field>
      {without && (
        <Confirm title="Make a new key without it?" action="Make a new key" danger onDone={(yes) => { setWithout(false); if (yes) onLost() }}>
          <p>Messages that only the server’s backup has are lost for good then, and your recovery key from before opens nothing any more. If you have it somewhere else, get it first.</p>
        </Confirm>
      )}
    </Dialog>
  )
}

/** The server shows no security identity for the account. It may be hiding one, so the person decides. */
function NoIdentity() {
  const me = shortName(useStore(app).user_id ?? '')
  const [busy, setBusy] = useState(false)
  const [making, setMaking] = useState(false)
  return (
    <Frame
      title="No security identity."
      lead={<>The server says that {me} has none. Without it, this device can’t be approved.</>}
    >
      <p>If you use this account on another device, it has one, and the server isn’t showing it. Try again, or ask whoever runs the server.</p>
      <Button look="main" wide busy={busy} onClick={async () => {
        setBusy(true)
        const now = await attempt(run('trust.look_again'))
        if (now && !now.protection.identity) say('The server still shows none.', 'error')
        setBusy(false)
      }}>Try again</Button>
      <p>If you only just made this account and it was never finished, make its identity now.</p>
      <Button wide onClick={() => setMaking(true)}>Make a new identity</Button>
      <div className="pair links">
        <SignOut />
      </div>
      {making && <StartOver none onClose={() => setMaking(false)} />}
    </Frame>
  )
}

/** With `seen`, this device keeps its messages: only the keys that someone may have copied go. */
/** With `lost`, this device isn't approved, and if it is by the time the server answers, nothing has to start over. */
/** With `none`, the account has no identity, as one whose making was cut off. */
export function StartOver({ seen, lost, doubt, none, onClose }: { seen?: boolean; lost?: boolean; doubt?: boolean; none?: boolean; onClose: () => void }) {
  const [password, setPassword] = useState('')
  /** Whoever did this knows the old one, and would do it again a moment later. */
  const [stranger] = useState(Boolean(lost && app.get().replaced))
  const [next, setNext] = useState('')
  const [again, setAgain] = useState('')
  const [isNew, setIsNew] = useState(false)
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<string | null>(null)
  /** What the server says against the new password stands at that one. */
  const [ofNext, setOfNext] = useState(false)
  const held = useHeld(busy)
  const calling = usePart(call, Boolean)
  const here = useRef(true)
  useEffect(() => { here.current = true; return () => void (here.current = false) }, [])
  const ready = password && !(stranger && !isNew && (next.length < 10 || next !== again))
  async function go() {
    setBusy(true)
    let changing = stranger && !isNew, changed = false
    // The next screen shows the new recovery key. In the settings it would take this one away too early.
    if (!seen) recoveryKept.set(false)
    try {
      let now = password
      if (stranger && !isNew) {
        await run('account.change_password', { old: password, new: next, sign_out_others: false })
        // If the rest doesn't work, it's tried again with this one.
        now = next
        changing = false
        changed = true
        setPassword(next)
        setIsNew(true)
      }
      await run('trust.start_over', { password: now, only_unapproved: lost })
      recoveryKept.set(false)
    } catch (error) {
      recoveryKept.set(true)
      setOfNext(changing && ['weak_password', 'same'].includes(code(error)))
      // Nothing else would say it, and the old one opens nothing any more.
      const unclear = ['offline', 'server', 'internal', 'locked', 'signed_out'].includes(code(error))
      const first = changed ? 'Your password is changed, the rest didn’t work. ' : changing && unclear ? 'The server didn’t say whether your password is changed. Try both. ' : ''
      setProblem(code(error) === 'wrong_password' && !changed ? `That isn’t your password.${stranger ? ' If you changed it a moment ago, it’s the new one.' : ''}` : first + words(error))
      setBusy(false)
      // Whoever has closed this would take the old keys for worthless.
      if (here.current) return
      // Without an answer it can have worked, and the app goes on looking.
      saidLater(changing && unclear ? first + words(error) : unclear ? `${changed ? 'Your password is changed. ' : ''}The server didn’t say whether you have new keys. Nacre goes on looking.` : `${changed ? 'Your password is changed. ' : ''}${seen ? 'You don’t have new keys.' : 'Nothing has started over.'} ${words(error)}`, ['locked', 'signed_out'].includes(code(error)))
    }
  }
  /** As in every other form. */
  const enters = onEnter(() => { if (ready && !busy) void go() })
  return (
    <Dialog title={seen ? 'Get new keys?' : 'Start over?'} onClose={held ? undefined : onClose} footer={
      <>
        <Cancel busy={busy} onClose={onClose} />
        <Button look="danger" busy={busy} disabled={!ready} onClick={() => void go()}>{seen ? 'Get new keys' : 'Start over'}</Button>
      </>
    }>
      {doubt && <p>Your recovery key is whole, and yet the server shows nothing that it opens. A server that wants you to start over can do that. Ask whoever runs it first, or try the key again later.</p>}
      {none && <p>If this account is new, nothing is lost. This makes the security identity that it needs. If you have used it before, this is what happens:</p>}
      {seen || app.get().replaced
        ? <p>Your messages stay on this device, and a new backup is made with a new key. Your other devices have to be approved again with the new recovery key. They stay signed in, so remove any that isn’t yours, in the settings under Devices.</p>
        : <p>You keep your account and your chats, but nobody can bring back the messages from before. Your backup is deleted, and your other devices have to be approved again. Chats that were muted or archived aren’t any more.</p>}
      {calling && <p>Your call ends.</p>}
      <p>Everyone you write with is told that your security identity changed. Tell them yourself too, so that they know it was you. A server in wrong hands can hide it from them. Whoever you compared pictures with counts as not verified again.</p>
      <ReadAlong />
      <Field label="Your password" error={ofNext ? null : problem}>
        {(id) => <input id={id} type="password" value={password} onChange={(event) => { setPassword(event.target.value); setProblem(null) }} onKeyDown={enters} autoComplete="current-password" autoFocus />}
      </Field>
      {stranger && !isNew && <Field label="New password" error={ofNext ? problem : null} hint="At least 10 characters. Somebody else knows the one you have.">{(id) => <input id={id} type="password" value={next} minLength={10} maxLength={512} onChange={(event) => { setNext(event.target.value); setProblem(null) }} autoComplete="new-password" />}</Field>}
      {stranger && !isNew && <Field label="Again" error={again && next !== again ? 'The two passwords aren’t the same.' : null}>{(id) => <input id={id} type="password" value={again} onChange={(event) => setAgain(event.target.value)} onKeyDown={enters} autoComplete="new-password" />}</Field>}
    </Dialog>
  )
}

/** The key to what's on this device is gone or broken. */
/** The system's key storage is locked, or there is none. */
export function Closed() {
  const { problem } = useStore(app)
  const [busy, setBusy] = useState(false)
  return (
    <Frame title="Nacre can’t open your chats." lead={problem}>
      <Button look="main" wide busy={busy} onClick={async () => {
        setBusy(true)
        await refresh()
        setBusy(false)
      }}>Try again</Button>
    </Frame>
  )
}

export function Damaged() {
  const [sure, setSure] = useState(false)
  const { key_gone: gone, has_passcode: locks } = useStore(app)
  // A phone has no other desktop with a key storage of its own.
  const elsewhere = gone && !PHONE
  return (
    <Frame title="This device lost its key." lead={elsewhere ? 'Your chats are still here, but the key storage of this computer doesn’t have the key that opens them.' : 'Nacre can’t open what it keeps here. That happens when files of the app were damaged or moved to another device.'}>
      <p>{elsewhere && !LINUX ? `That happens when ${MAC ? 'the Keychain' : 'the Credential Manager of Windows'} was reset, or the entry of Nacre in it was deleted. If you have a backup of it, put it back and press “Try again”. Otherwise clear this device, sign in with your password, and approve it with your recovery key.` : elsewhere ? 'That happens when you sign in to another desktop than before, because it has a key storage of its own. Go back to the one that you used, and everything is there again. Otherwise clear this device, sign in with your password, and approve it with your recovery key.' : 'If you have a copy of the app’s folder from after the last change of your passcode, put it back and start Nacre again. Otherwise clear this device, sign in with your password, and approve it with your recovery key.'}</p>
      <Button look="main" wide onClick={() => void refresh()}>Try again</Button>
      <Button look="danger" wide onClick={() => setSure(true)}>Clear this device</Button>
      {sure && (
        <Confirm title="Clear this device?" action="Clear" danger onDone={async (yes) => {
          // With another key the engine can't tell a passcode from damage, and this asks for neither.
          if (yes) { usedBefore.set(true); await attempt(run(gone || locks ? 'app.forget' : 'app.clear')) }
          setSure(false)
        }}>
          <p>The chats on this device can’t be brought back after that. Your account and your other devices stay as they are.</p>
          <p>What this device was until now stays in your list under Devices. Remove it there afterwards.</p>
        </Confirm>
      )}
    </Frame>
  )
}

/** After a yes the words against it aren't true any more. */
function asksAboutReading(server: string, then: () => void) {
  readAlong.set(server)
  const stop = readAlong.subscribe(() => { if (readAlong.get()) return; stop(); if (!refusedToday.has(server)) then() })
}

/** The server ended the session. Everything is still on this device, and closed. */
export function SignInAgain() {
  const { account = '', copied } = useStore(app)
  const [password, setPassword] = useState('')
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<string | null>(null)
  const [leaving, setLeaving] = useState(false)
  return (
    <Frame title="Sign in again." lead={copied
      ? <>A second copy of this app used the sign-in of {shortName(account)}, or this one was put back to an older state. Your password opens your chats here, and signs the other copy out. If you copied or restored nothing, somebody may have your chats. Sign in here first then, change your password, sign out, sign in again as a new device, and get new keys with “Someone saw my recovery key” in the settings.</>
      : <>The server ended the session of {shortName(account)}. Your chats are still on this device. They open with your password.</>}>
      <form className="stack" onSubmit={async (event) => {
        event.preventDefault()
        setBusy(true)
        setProblem(null)
        try {
          await run('account.sign_in_again', { password })
        } catch (error) {
          if (code(error) === 'read_along') asksAboutReading(account.slice(account.indexOf(':') + 1), () => setProblem(null))
          setProblem(code(error) === 'wrong_password' ? 'That password isn’t right. If whoever runs the server put it back to an older copy, try the password that you had before, or ask them: an account that is newer than the copy is gone.' : words(error))
          setBusy(false)
        }
      }}>
        <ReadAlong />
        <Field label="Password" error={problem}>
          {(id) => <input id={id} type="password" value={password} onChange={(e) => setPassword(e.target.value)} autoComplete="current-password" autoFocus required />}
        </Field>
        <Button type="submit" look="main" wide busy={busy}>Sign in</Button>
      </form>
      <button type="button" className="link" onClick={() => setLeaving(true)}>Sign out</button>
      {leaving && (
        <Confirm title="Sign out?" action="Sign out" danger onDone={async (yes) => {
          if (yes) await signOut()
          setLeaving(false)
        }}>
          <p>Your chats go from this device. What only this device has is lost.</p>
          <p>What this device was until now can stay in your list under Devices. Remove it there afterwards.</p>
        </Confirm>
      )}
    </Frame>
  )
}

export function Lock() {
  const [forgot, setForgot] = useState(false)
  const [passcode, setPasscode] = useState('')
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<string | null>(null)
  return (
    <Frame title="Locked.">
      <form className="stack" onSubmit={async (event) => {
        event.preventDefault()
        setBusy(true)
        setProblem(null)
        try {
          await unlock(passcode)
          const { refresh } = await import('../store')
          await refresh()
        } catch (error) {
          // The passcode was right. Another one wouldn't help.
          if (code(error) === 'damaged') app.set((now) => ({ ...now, phase: 'damaged' }))
          setProblem(words(error))
          setPasscode('')
        }
        setBusy(false)
      }}>
        <Field label="Passcode" error={problem}>
          {(id) => <input id={id} type="password" value={passcode} onChange={(e) => setPasscode(e.target.value)} autoComplete="off" autoFocus required />}
        </Field>
        <Button type="submit" look="main" wide busy={busy}>Unlock</Button>
      </form>
      <button type="button" className="link" onClick={() => setForgot(true)}>I forgot the passcode</button>
      {forgot && (
        <Confirm title="Start again on this device?" action="Delete and start again" danger onDone={async (yes) => {
          if (yes) { usedBefore.set(true); await attempt(run('app.forget')) }
          setForgot(false)
        }}>
          <p>Nobody can bring the passcode back. Everything that Nacre keeps on this device is deleted.</p>
          <p>Your account stays. Sign in again with the address of your server, your username and your password, and approve this device with your recovery key or another device. The messages that the server still has come back then.</p>
          <p>What this device was until now stays in your list under Devices. Remove it there afterwards.</p>
        </Confirm>
      )}
    </Frame>
  )
}
