import { useEffect, useState } from 'react'
import { call, leaveCall } from './call'
import { run } from './engine'
import { travelled } from './format'
import { CallLayer } from './screens/Call'
import { Home } from './screens/Home'
import { Approve, Closed, Damaged, Lock, Recovery, SignInAgain, Welcome } from './screens/Start'
import { BlockedBefore, NewDevices } from './screens/Settings'
import { VerificationDialog } from './screens/Verify'
import { Button, Confirm, Dialog, Mark, Toasts } from './parts/basics'
import { Boundary, Failed } from './parts/Boundary'
import { useAutoLock } from './lock'
import { useNotifications } from './notifications'
import { app, attempt, beingWritten, connection, dayIs, readAlong, refusedToday, recoveryInSettings, recoveryKept, recoveryLater, recoveryRefused, refresh, say, sending, holdsNow, textSize, theme, today, usePart, useStore, wentBack, wouldLose } from './store'
import { closedByApp, ENDS_WITH_WINDOW, inShell, whenClosed } from './system'

/** In a new day and in another time zone, whatever shows a time is written anew. Nobody loses what they're filling in. */
let trips = 0
function useTimes() {
  useEffect(() => {
    const look = () => {
      if (travelled()) trips++
      const day = dayIs(trips)
      if (day !== today.get()) today.set(day)
    }
    const timer = setInterval(look, 5000)
    document.addEventListener('visibilitychange', look)
    return () => {
      clearInterval(timer)
      document.removeEventListener('visibilitychange', look)
    }
  }, [])
}

export function App() {
  useTimes()
  const state = useStore(app)
  const look = useStore(theme)
  const scale = useStore(textSize)
  useEffect(() => void refresh(), [])
  useEffect(() => {
    const dark = matchMedia('(prefers-color-scheme: dark)')
    const apply = () => {
      document.documentElement.dataset.theme = look === 'system' ? (dark.matches ? 'dark' : 'light') : look
    }
    apply()
    dark.addEventListener('change', apply)
    return () => dark.removeEventListener('change', apply)
  }, [look])
  useEffect(() => void document.documentElement.style.setProperty('--text-scale', String(scale)), [scale])
  useAutoLock(state)
  useNotifications(state)

  return (
    <>
      <Boundary instead={() => <main className="splash"><Failed what="This" again={() => location.reload()} /></main>}>
        <Screen phase={state.phase} />
      </Boundary>
      <Boundary instead={(again) => <CallFailed again={again} />}><CallLayer /></Boundary>
      <Boundary instead={() => null}><Closing /></Boundary>
      <Boundary instead={() => null}><VerificationDialog /></Boundary>
      <Boundary instead={() => null}><NewDevices /></Boundary>
      <Boundary instead={() => null}><WentBack phase={state.phase} /></Boundary>
      <Boundary instead={() => null}><BlockedBefore /></Boundary>
      <Boundary instead={() => null}><ReadAlong /></Boundary>
      <Toasts />
    </>
  )
}

/** A company's network, a virus scanner, or a server whose certificate comes from nobody that browsers know. */
function ReadAlong() {
  const server = useStore(readAlong)
  const phase = usePart(app, (now) => now.phase)
  const calling = usePart(call, (now) => now?.small === false)
  // Nobody decides that on the lock screen.
  if (!server || calling || ['locked', 'closed', 'damaged', 'starting'].includes(phase)) return null
  return (
    <Confirm sudden title="Let somebody on the way read along?" action="Connect anyway" danger onDone={async (yes) => {
      // Somebody pressed a notification, and nobody has read this yet.
      if (!yes && closedByApp()) return
      if (yes) await attempt(run('app.let_read_along', { on: true, server }))
      else refusedToday.add(server)
      readAlong.set(null)
    }}>
      <p>Something between this device and {server} opens the encrypted connection. That can be a company’s network, a virus scanner, or a server that made its certificate itself. Nacre doesn’t connect like this unless you say so.</p>
      <p>Whoever it is would see what the server sees: your password when you type it, names, and who writes to whom and when. They can’t read your messages or hear your calls, but with the password they could have your chats deleted. It holds until you sign out.</p>
    </Confirm>
  )
}

/** The only sign of a copy in other hands, so nobody has to read it within seconds. */
function WentBack({ phase }: { phase: string }) {
  if (!useStore(wentBack) || phase !== 'ready') return null
  const close = () => {
    wentBack.set(false)
    run('account.heard_it_went_back').catch(() => {})
  }
  return (
    <Dialog sudden title="Is Nacre in use twice?" footer={<Button look="main" onClick={close}>I’ve read it</Button>}>
      <p>This app was put back to an older state, or a second copy of it is in use.</p>
      <p>If you copied or restored nothing, somebody may have your chats: change your password, sign out here, sign in again as a new device, and get new keys with “Someone saw my recovery key” in the settings.</p>
    </Dialog>
  )
}

/** On a computer the app ends when its window is closed. One wrong click must not end a call. */
function Closing() {
  const calls = usePart(call, Boolean)
  // On a Mac the app goes on without its window, and only “Quit” asks about these.
  const [holds, setHolds] = useState(false)
  const [writes, setWrites] = useState(false)
  useEffect(() => {
    const looks = setInterval(() => { setHolds(wouldLose()); setWrites(beingWritten.size > 0) }, 300)
    return () => clearInterval(looks)
  }, [])
  const sends = usePart(sending, Boolean)
  const on = calls || holds || writes || sends
  useEffect(() => holdsNow(calls ? 'call' : holds ? 'unsent' : null), [calls, holds])
  // With app lock on, closing the window locks a Mac's too, and then a voice message or files are lost.
  const locks = useStore(app).has_passcode
  const [asked, setAsked] = useState<'window' | 'app' | null>(null)
  useEffect(() => void inShell('in_call', { on: ENDS_WITH_WINDOW ? on : calls || Boolean(holds && locks), holds: on, asked: Boolean(asked) }), [on, calls, holds, locks, asked])
  useEffect(() => whenClosed(setAsked), [])
  // The question was about a call that is over, or files that have gone out.
  useEffect(() => { if (!on) setAsked(null) }, [on])
  if (!asked || !on) return null
  // There only the window goes, and the app stays.
  const onlyWindow = asked === 'window' && !ENDS_WITH_WINDOW
  if (!calls && !holds && !writes) return (
    <Confirm title="Close Nacre while it sends a file?" action="Close" danger onDone={async (yes) => {
      if (yes) await inShell('close_app')
      setAsked(null)
    }}>
      <p>The file begins anew once you open Nacre again. Until then nobody gets it.</p>
    </Confirm>
  )
  if (!calls && !holds) return (
    <Confirm title="Close Nacre while it saves a file?" action="Close" danger onDone={async (yes) => {
      if (yes) await inShell('close_app')
      setAsked(null)
    }}>
      <p>The file is only complete once Nacre says “Saved.” Otherwise you can save it again from the chat later.</p>
    </Confirm>
  )
  if (!calls) return (
    <Confirm title="Close Nacre without sending?" action="Close" danger onDone={async (yes) => {
      if (yes) await inShell('close_app')
      setAsked(null)
    }}>
      <p>There are files, a voice message or a changed message that haven’t been sent yet. They’re gone when Nacre closes.</p>
    </Confirm>
  )
  return (
    <Confirm title={onlyWindow ? 'Leave the call and close the window?' : 'Leave the call and close Nacre?'} action="Close" danger onDone={async (yes) => {
      if (yes) {
        await Promise.race([leaveCall(), new Promise((then) => setTimeout(then, 3000))]).catch(() => {})
        await inShell('close_app')
      }
      setAsked(null)
    }}>
      <p>{!onlyWindow ? 'Messages and calls reach you only while it’s open.' : locks ? 'Nacre locks then, and messages and calls reach you once you’ve unlocked it.' : 'Messages and calls still reach you then.'} You can make the window small instead.</p>
    </Confirm>
  )
}

/** A call that can't be shown must not go on unseen. */
function CallFailed({ again }: { again: () => void }) {
  useEffect(() => {
    // Also when leaving fails or hangs. No later call could be seen or answered otherwise.
    void Promise.race([leaveCall(), new Promise((then) => setTimeout(then, 10_000))]).catch(() => {}).then(again)
    say('The call couldn’t be shown, so it ended.', 'error')
  }, [])
  return null
}

/** After an update the databases can be written anew, and with many messages that takes minutes. Whoever closes the app
 *  then begins at the start again. */
function Splash() {
  const [takesLong, setTakesLong] = useState(false)
  useEffect(() => {
    const timer = setTimeout(() => setTakesLong(true), 6000)
    return () => clearTimeout(timer)
  }, [])
  return (
    <main className="splash" aria-label="Opening Nacre">
      <div>
        <Mark size={72} />
        <p role="status">{takesLong && 'Getting your chats ready. After an update this can take a few minutes, so leave the app open.'}</p>
      </div>
    </main>
  )
}

function Screen({ phase }: { phase: string }) {
  // Closing the app before the key was written down starts over with a new key.
  const keptKey = useStore(recoveryKept)
  const inSettings = useStore(recoveryInSettings)
  const refused = useStore(recoveryRefused)
  const offline = useStore(connection) === 'offline'
  const later = useStore(recoveryLater) && (offline || refused)
  if (phase === 'ready' && !keptKey && !inSettings && !later) return <Recovery key="recovery" />
  switch (phase) {
    case 'starting':
      return <Splash />
    case 'closed':
      return <Closed />
    case 'damaged':
      return <Damaged />
    case 'locked':
      return <Lock />
    case 'signed_out':
      return <Welcome />
    case 'needs_password':
      return <SignInAgain />
    case 'needs_approval':
      return <Approve />
    case 'needs_recovery':
      return inSettings || later ? <Home /> : <Recovery key="recovery" />
    default:
      return <Home />
  }
}
