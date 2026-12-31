import { useEffect, useState } from 'react'
import { call, leaveCall } from './call'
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
import { app, connection, recoveryInSettings, recoveryKept, recoveryLater, refresh, say, textSize, theme, today, usePart, useStore } from './store'
import { inShell, whenClosed } from './system'

/** Goes up when the device comes to another time zone. All times on the page are written anew then. */
function useTrips() {
  const [trips, setTrips] = useState(0)
  useEffect(() => {
    const look = () => {
      if (travelled()) setTrips((now) => now + 1)
      const day = new Date().toDateString()
      if (day !== today.get()) today.set(day)
    }
    const timer = setInterval(look, 5000)
    document.addEventListener('visibilitychange', look)
    return () => {
      clearInterval(timer)
      document.removeEventListener('visibilitychange', look)
    }
  }, [])
  return trips
}

export function App() {
  const trips = useTrips()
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
        <Screen phase={state.phase} trips={trips} />
      </Boundary>
      <Boundary instead={(again) => <CallFailed again={again} />}><CallLayer /></Boundary>
      <Boundary instead={() => null}><Closing /></Boundary>
      <Boundary instead={() => null}><VerificationDialog /></Boundary>
      <Boundary instead={() => null}><NewDevices /></Boundary>
      <Boundary instead={() => null}><BlockedBefore /></Boundary>
      <Toasts />
    </>
  )
}

/** On a computer the app ends when its window is closed. One wrong click must not end a call. */
function Closing() {
  const on = usePart(call, Boolean)
  const [asked, setAsked] = useState(false)
  useEffect(() => void inShell('in_call', { on, asked }), [on, asked])
  useEffect(() => whenClosed(() => setAsked(true)), [])
  // The question was about the call that is over.
  useEffect(() => { if (!on) setAsked(false) }, [on])
  if (!asked || !on) return null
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

function Screen({ phase, trips }: { phase: string; trips: number }) {
  // Closing the app before the key was written down starts over with a new key.
  const keptKey = useStore(recoveryKept)
  const inSettings = useStore(recoveryInSettings)
  const later = useStore(recoveryLater)
  const offline = useStore(connection) === 'offline'
  if (phase === 'ready' && !keptKey && !inSettings) return <Recovery key="recovery" />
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
      return inSettings || (later && offline) ? <Home key={trips} /> : <Recovery key="recovery" />
    default:
      return <Home key={trips} />
  }
}
