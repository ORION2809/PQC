import { ShieldCheck, ShieldX } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { Button, Dialog, useQuiet } from '../parts/basics'
import { run } from '../engine'
import { call } from '../call'
import { app, attempt, putAway, rooms, say, usePart, useStore, verification } from '../store'
import { closedByApp } from '../system'
import { shortName } from '../format'

/** Two people, or two devices of one person, compare seven pictures. */
export function VerificationDialog() {
  const flow = useStore(verification)
  const { user_id: me, protection } = useStore(app)
  const known = useStore(rooms)
  /** What is on its way, and for which comparison: the steps and the next one don't wait for a lost answer. */
  const [busy, setBusy] = useState('')
  // Only then can the pictures have been different.
  const compared = useRef(new Set<string>())
  if (flow?.step === 'compare') compared.current.add(flow.flow)
  // The recovery key can have approved this device since it was asked. It's still the other one that asks.
  const stood = useRef('')
  if (flow?.own_device && flow.incoming && protection?.device_approved === false) stood.current = flow.flow
  // The pictures come when the other side wants, where “Start” stood a moment ago.
  const [early, setEarly] = useState(true)
  useEffect(() => {
    setEarly(true)
    if (flow?.step !== 'compare') return
    const timer = setTimeout(() => setEarly(false), 700)
    return () => clearTimeout(timer)
  }, [flow?.step, flow?.flow])
  const [quiet, seen] = useQuiet(flow && (flow.step === 'asked' || (!flow.incoming && flow.step === 'waiting')) ? flow.flow : null)
  const covered = usePart(call, (now) => now?.small === false)
  const name = flow && !flow.own_device ? (known?.find((room) => room.direct && room.contact === flow.user)?.name ?? shortName(flow.user)) : null
  const asks = covered && quiet && flow?.step === 'asked'
  useEffect(() => {
    if (asks) say(`${name ?? 'Another device of yours'} wants to compare pictures. Make the call small to see it.`)
  }, [asks, name])
  // The person looks at the call, and goes on with the pictures afterwards.
  if (covered) return null
  // Taken back before anyone saw it.
  if (!flow || !quiet || (flow.incoming && flow.step === 'cancelled' && seen !== flow.flow)) return null
  const other = flow.own_device ? 'your other device' : (known?.find((room) => room.direct && room.contact === flow.user)?.name ?? shortName(flow.user))
  const act = async (command: string) => {
    const mine = `${flow.flow} ${command}`
    setBusy(mine)
    await attempt(run(command, { flow: flow.flow }))
    setBusy((now) => (now === mine ? '' : now))
  }
  const isBusy = (command: string) => busy === `${flow.flow} ${command}`
  const over = ['done', 'unsigned', 'cancelled'].includes(flow.step)
  const close = () => {
    // A call or a notification closes the windows. That isn't a no to the pictures.
    if (closedByApp() && !over) return
    // They have said yes, and the other one can still do so. Only the window goes.
    if (flow.step === 'confirmed') return verification.set(null)
    // Nobody has to hear that something stopped which they stopped themselves. Once the pictures were there it's a warning.
    if (!over && flow.step !== 'compare') putAway.add(flow.flow)
    if (!over) void run('trust.verify_cancel', { flow: flow.flow }).catch(() => {})
    verification.set(null)
  }
  // The one that waits for it can be asked, too.
  const newHere = stood.current === flow.flow
  const replaced = app.get().replaced
  const title = newHere ? 'Approve this device' : flow.own_device ? (flow.incoming && me ? 'New device' : 'Approve with another device') : `Check it’s really ${other}`

  /** The same for whoever hears it. The steps take each other's place, and nothing else would say so. How it ends is an alert of its own. */
  const waits = flow.own_device ? 'Open Nacre on your other device, unlock it, and press “Start” there. If nothing shows there, close this and ask again.' : `${other} has to press “Start” in Nacre now.`
  const step = flow.step === 'waiting' ? waits
    : flow.step === 'compare' ? `Compare these on both screens: ${(flow.emoji?.map(([, label]) => label) ?? flow.numbers ?? []).join(', ')}`
      : flow.step === 'confirmed' ? `Now ${other} has to confirm it too.` : ''
  return (
    <Dialog title={title} onClose={close}>
      <span className="unseen" role="status">{step}</span>
      <div className="verify">
        {!flow.own_device && <p className="mono">{flow.user}</p>}
        {flow.step === 'asked' && (
          <>
            <p>{newHere ? `Another device of yours wants to approve this one. Start, and compare the pictures on both.${replaced ? ' Only go on if you hold that one in your hands: somebody replaced your security keys.' : ''}` : flow.own_device ? 'A device that just signed in to your account asks to be approved. Whoever holds it can read all your chats afterwards, so go on only if it’s in your hands now. If that wasn’t you, decline and change your password.' : `${other} wants to compare pictures with you. Do it together, in person or on a call.`}</p>
            <div className="pair">
              <Button onClick={close}>Decline</Button>
              <Button look="main" busy={isBusy('trust.verify_accept')} onClick={() => act('trust.verify_accept')}>Start</Button>
            </div>
          </>
        )}
        {(flow.step === 'waiting' || flow.step === 'starting') && (
          <p className="waiting"><span className="spinner" aria-hidden /> {flow.step === 'waiting' ? waits : 'Getting the pictures ready…'}</p>
        )}
        {flow.step === 'compare' && (
          <>
            <p>Look at both screens. Are these the same pictures, in the same order?{flow.own_device && flow.incoming && !newHere && ' Without the other device in front of you, say that they’re different.'}</p>
            <ol className="emoji-row" data-testid="emoji">
              {flow.emoji?.map(([symbol, label], index) => (
                <li key={index}><span aria-hidden>{symbol}</span><small>{label}</small></li>
              )) ?? flow.numbers?.map((number, index) => <li key={index}><span>{number}</span></li>)}
            </ol>
            <div className="pair">
              <Button onClick={() => act('trust.verify_mismatch')}>They’re different</Button>
              <Button look="main" busy={isBusy('trust.verify_match')} disabled={early} onClick={() => act('trust.verify_match')}>They match</Button>
            </div>
          </>
        )}
        {flow.step === 'confirmed' && (
          <>
            <p className="waiting"><span className="spinner" aria-hidden /> Waiting for {other} to confirm.</p>
            <Button onClick={() => { putAway.add(flow.flow); void run('trust.verify_cancel', { flow: flow.flow }).catch(() => {}); verification.set(null) }}>Stop</Button>
          </>
        )}
        {flow.step === 'done' && (
          <div className="verdict good" role="alert">
            <ShieldCheck size={44} strokeWidth={1.6} aria-hidden />
            <h3>{flow.own_device ? 'Device approved' : `This is ${other}`}</h3>
            <p>{flow.own_device ? (protection?.device_approved === false ? 'Keep Nacre open on your other device for a moment, until this one shows your chats.' : 'It can read and send messages now.') : 'If their security identity ever changes, sending stops and you’re told.'}</p>
            <Button look="main" onClick={close}>Done</Button>
          </div>
        )}
        {flow.step === 'unsigned' && (
          <div className="verdict bad" role="alert">
            <ShieldX size={44} strokeWidth={1.6} aria-hidden />
            <h3>Not saved</h3>
            <p>The pictures were the same, but {flow.own_device ? 'the new device isn’t approved' : `${other} isn’t marked as verified`}: this device or the server couldn’t sign it. Try again later, or from another device.</p>
            <Button look="main" onClick={close}>Close</Button>
          </div>
        )}
        {flow.step === 'cancelled' && !compared.current.has(flow.flow) && (
          <div className="verdict" role="alert">
            <h3>{flow.update ? 'Update both apps first, then compare' : 'The check was stopped'}</h3>
            <p>No pictures were compared, so nothing has changed. {flow.update ? 'One of you has an older version, which compares fewer keys.' : 'You can start again at any time.'}</p>
            <Button look="main" onClick={close}>Close</Button>
          </div>
        )}
        {flow.step === 'cancelled' && compared.current.has(flow.flow) && (flow.late || flow.unsent) && (
          <div className="verdict" role="alert">
            <h3>{flow.unsent ? 'Your answer didn’t get out' : 'It took too long'}</h3>
            <p>{flow.unsent ? 'The connection broke at that moment, so nothing has changed. Start again when it’s back.' : 'You didn’t both say within five minutes that the pictures match, so nothing has changed. You can start again at any time.'}</p>
            <Button look="main" onClick={close}>Close</Button>
          </div>
        )}
        {flow.step === 'cancelled' && compared.current.has(flow.flow) && !flow.late && !flow.unsent && (
          <div className="verdict bad" role="alert">
            <ShieldX size={44} strokeWidth={1.6} aria-hidden />
            <h3>Not confirmed</h3>
            <p>{flow.own_device ? 'The check was stopped, and nothing was approved. Try again with both devices in front of you, or use your recovery key. If you didn’t start this yourself, change your password.' : 'The check was stopped. If the pictures were different, someone may be in between: don’t share anything private, and try again in person.'}</p>
            <Button look="main" onClick={close}>Close</Button>
          </div>
        )}
      </div>
    </Dialog>
  )
}
