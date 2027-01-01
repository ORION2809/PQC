import { useEffect, useState } from 'react'
import { call, leaveCall } from './call'
import { run } from './engine'
import { travelled } from './format'
import { CallLayer } from './screens/Call'
import { Home } from './screens/Home'
import { Approve, Closed, Damaged, Lock, Recovery, SignInAgain, Welcome } from './screens/Start'
import { BlockedBefore, NewDevices } from './screens/Settings'
import { VerificationDialog } from './screens/Verify'
import { Confirm, Mark, Toasts } from './parts/basics'
import { Boundary, Failed } from './parts/Boundary'
import { useAutoLock } from './lock'
import { useNotifications } from './notifications'
import { app, attempt, beingWritten, connection, readAlong, refusedToday, recoveryInSettings, recoveryKept, recoveryLater, refresh, say, textSize, theme, today, usePart, useStore, wouldLose } from './store'
import { ENDS_WITH_WINDOW, inShell, whenClosed } from './system'

/** In a new day and in another time zone, whatever shows a time is written anew. Nobody loses what they're filling in. */
let trips = 0
function useTimes() {
  useEffect(() => {
    const look = () => {
      if (travelled()) trips++
      const day = `${new Date().toDateString()} ${trips}`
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
      if (yes) await attempt(run('app.let_read_along', { on: true, server }))
      else refusedToday.add(server)
      readAlong.set(null)
    }}>
      <p>Something between this device and {server} opens the encrypted connection. That can be a company’s network, a virus scanner, or a server that made its certificate itself. Nacre doesn’t connect like this unless you say so.</p>
      <p>Whoever it is would see what the server sees: your password when you type it, names, and who writes to whom and when. Your messages and calls stay closed to them. It holds until you sign out.</p>
    </Confirm>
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
  const on = calls || holds || writes
  const [asked, setAsked] = useState(false)
  useEffect(() => void inShell('in_call', { on: ENDS_WITH_WINDOW ? on : calls, holds: on, asked }), [on, calls, asked])
  useEffect(() => whenClosed(() => setAsked(true)), [])
  // The question was about a call that is over, or files that have gone out.
  useEffect(() => { if (!on) setAsked(false) }, [on])
  if (!asked || !on) return null
  if (!calls && !holds) return (
    <Confirm title="Close Nacre while it saves a file?" action="Close" danger onDone={async (yes) => {
      if (yes) await inShell('close_app')
      setAsked(false)
    }}>
      <p>The file is only complete once Nacre says “Saved.” Otherwise you can save it again from the chat later.</p>
    </Confirm>
  )
  if (!calls) return (
    <Confirm title="Close Nacre without sending?" action="Close" danger onDone={async (yes) => {
      if (yes) await inShell('close_app')
      setAsked(false)
    }}>
      <p>There are files or a voice message that haven’t been sent yet. They’re gone when Nacre closes.</p>
    </Confirm>
  )
  return (
    <Confirm title="Leave the call and close Nacre?" action="Close" danger onDone={async (yes) => {
      if (yes) {
        await Promise.race([leaveCall(), new Promise((then) => setTimeout(then, 3000))]).catch(() => {})
        await inShell('close_app')
      }
      setAsked(false)
    }}>
      <p>Messages and calls reach you only while it’s open. You can make the window small instead.</p>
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

function Screen({ phase }: { phase: string }) {
  // Closing the app before the key was written down starts over with a new key.
  const keptKey = useStore(recoveryKept)
  const inSettings = useStore(recoveryInSettings)
  const later = useStore(recoveryLater)
  const offline = useStore(connection) === 'offline'
  if (phase === 'ready' && !keptKey && !inSettings && !(later && offline)) return <Recovery key="recovery" />
  switch (phase) {
    case 'starting':
      return (
        <main className="splash" aria-label="Opening Nacre">
          <Mark size={72} />
        </main>
      )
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
      return inSettings || (later && offline) ? <Home /> : <Recovery key="recovery" />
    default:
      return <Home />
  }
}
