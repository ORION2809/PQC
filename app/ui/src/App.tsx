import { useEffect } from 'react'
import { leaveCall } from './call'
import { CallLayer } from './screens/Call'
import { Home } from './screens/Home'
import { Approve, Damaged, Lock, Recovery, SignInAgain, Welcome } from './screens/Start'
import { NewDevices } from './screens/Settings'
import { VerificationDialog } from './screens/Verify'
import { Mark, Toasts } from './parts/basics'
import { Boundary, Failed } from './parts/Boundary'
import { useAutoLock } from './lock'
import { useNotifications } from './notifications'
import { app, recoveryInSettings, recoveryKept, refresh, say, textSize, theme, useStore } from './store'

export function App() {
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
      <Boundary instead={() => null}><VerificationDialog /></Boundary>
      <Boundary instead={() => null}><NewDevices /></Boundary>
      <Toasts />
    </>
  )
}

/** A call that can't be shown must not go on unseen. */
function CallFailed({ again }: { again: () => void }) {
  useEffect(() => {
    void leaveCall().then(again)
    say('The call couldn’t be shown, so it ended.', 'error')
  }, [])
  return null
}

function Screen({ phase }: { phase: string }) {
  // Closing the app before the key was written down starts over with a new key.
  const keptKey = useStore(recoveryKept)
  const inSettings = useStore(recoveryInSettings)
  if (phase === 'ready' && !keptKey && !inSettings) return <Recovery key="recovery" />
  switch (phase) {
    case 'starting':
      return (
        <main className="splash" aria-label="Opening Nacre">
          <Mark size={72} />
        </main>
      )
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
      return inSettings ? <Home /> : <Recovery key="recovery" />
    default:
      return <Home />
  }
}
