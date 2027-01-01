import { useEffect, useRef, useState } from 'react'
import { run } from '../engine'
import { SYSTEM_KEEPS_THEM } from '../notifications'
import { call } from '../call'
import { app, draftOf, goingOut, leftOver, notify, openRoom, signOut, unsentFiles, unsentVoices, usePart } from '../store'
import { Confirm } from './basics'

interface Lost { unsent: number; keys_behind: boolean; only_device?: boolean }

/** Asked wherever somebody can sign out. `noKey`: nobody has kept a recovery key yet, or the old one opens nothing any more. */
export function AskSignOut({ noKey, onClose, onBusy }: { noKey?: boolean; onClose: () => void; onBusy?: (busy: boolean) => void }) {
  /** What waits for a connection goes with the account, and nobody would know. */
  const [lost, setLost] = useState<Lost | null | undefined>()
  const looks = useRef<Promise<Lost | null>>(null)
  const calling = usePart(call, (now) => now !== null)
  // What only this device knows of: files, voice messages, and what is half written.
  const [waits] = useState(() => {
    const [open, drafts] = [openRoom.get(), Object.values(leftOver.get())]
    return goingOut.size > 0 || unsentFiles.size > 0 || Object.keys(unsentVoices.get()).length > 0 || drafts.some((text) => text.trim()) || Boolean(open && draftOf(open).trim())
  })
  useEffect(() => {
    const look = run<Lost>('account.unsent').catch(() => null)
    looks.current = look
    void look.then((now) => { if (looks.current === look) setLost(now) })
    return () => void (looks.current = null)
  }, [])
  return (
    <Confirm title="Sign out?" action="Sign out" danger onDone={async (yes) => {
      if (yes && lost === undefined) {
        const now = await looks.current
        // They haven't read yet what would be lost.
        if (!now || now.unsent || (!noKey && (now.keys_behind || now.only_device))) return
      }
      if (yes) {
        onBusy?.(true)
        await signOut()
        onBusy?.(false)
      }
      onClose()
    }}>
      {noKey
        ? <p>Your chats go from this device, if it has any. You haven’t kept a recovery key yet. Without one, and without another approved device, nobody can open your messages again, and you would have to start over.</p>
        : <p>Your chats go from this device, if it has any. When you sign in again, your recovery key or another device opens the messages that the server still has. Older ones don’t come back. If you have neither at hand, nobody can open your messages again.</p>}
      <p>Signing in takes your password and your address{app.get().user_id && <>: <b>{app.get().user_id}</b></>}.</p>
      {!noKey && lost?.only_device && <p className="warning">This is your only approved device. Have your recovery key at hand before you go on.</p>}
      {calling && <p>Your call ends.</p>}
      {lost === undefined && <p role="status">Looking whether something you wrote still waits here…</p>}
      {lost === null && <p className="warning">Nacre couldn’t look whether something you wrote still waits here. It would be lost.</p>}
      {(Boolean(lost?.unsent) || waits) && <p className="warning">Something you wrote hasn’t been sent yet. It would be lost.</p>}
      {!noKey && lost?.keys_behind && <p className="warning">The server hasn’t taken the keys of your newest messages yet. If this is your only device, nobody could open those again.</p>}
      {SYSTEM_KEEPS_THEM && notify.get().show_content && <p>What your system’s notifications showed stays there until you clear them.</p>}
      {app.get().has_passcode && <p>App lock goes off as well. Turn it on again after you sign in.</p>}
    </Confirm>
  )
}
