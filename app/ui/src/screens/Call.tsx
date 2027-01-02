import { ChevronDown, LayoutGrid, Maximize2, MessageCircle, Mic, MicOff, MonitorUp, MonitorX, PhoneOff, Phone, Settings2, ShieldAlert, ShieldCheck, SwitchCamera, UserRound, Video, VideoOff, Volume1, Volume2, WifiOff } from 'lucide-react'
import { type Track, TrackEvent } from 'livekit-client'
import { type ReactNode, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { Avatar, Button, Dialog, holdsWindow, layers, letterOf } from '../parts/basics'
import { call, type Call, canCall, canGoBack, canShareScreen, choose, chosen, devices, flipCamera, joinCall, leaveCall, type Seat, setCamera, setLoud, setMic, setScreen } from '../call'
import { listen, run } from '../engine'
import { missedCall } from '../notes'
import { length } from '../format'
import { app, attempt, connection, markRead, openChat, openRoom, ringing, rooms, say, stopRinging, usePart, useStore } from '../store'
import { endCall, GOES_ON, showCall, SYSTEM_KEEPS_THEM } from '../notifications'
import { VoiceRecorder } from '../media'
import { closeWindows, guardPresses, headsetAllowed, inView, OPEN_WINDOWS } from '../system'
import type { Ringing, RoomInfo } from '../types'

export function CallLayer() {
  const now = useStore(call)
  const rings = useStore(ringing)
  // Also when the call is made small meanwhile.
  useRing(now?.status === 'waiting' && !now.since && now.direct && now.calls ? 'out' : null)
  return (
    <>
      {now && (now.small ? <SmallCall now={now} /> : <FullCall now={now} />)}
      {rings.map((ring, index) => <Incoming key={ring.event} ring={ring} below={index < rings.length - 1} />)}
    </>
  )
}

function useClock(since: number | null) {
  const [, tick] = useState(0)
  useEffect(() => {
    if (!since) return
    const timer = setInterval(() => tick((n) => n + 1), 1000)
    return () => clearInterval(timer)
  }, [since])
  return since ? length(performance.now() - since) : null
}

/** A soft two-note ring, made here so that no file is needed. */
/** `knock`: somebody calls while a call is on. The full ring would lie over the voices. */
function useRing(kind: 'in' | 'knock' | 'out' | null) {
  useEffect(() => {
    if (!kind) return
    // Android rings by itself: as loud as its ringtone is set, and not at all in a silent phone.
    const phone = kind === 'in' && window.NacreScreen
    if (phone) {
      phone.ring(true)
      return () => phone.ring(false)
    }
    const context = new AudioContext()
    // Whoever talks through a headset hears these two there as well. A call that comes in rings out loud.
    const speaker = kind !== 'in' && chosen('audiooutput')
    if (speaker) void (context as AudioContext & { setSinkId?: (id: string) => Promise<void> }).setSinkId?.(speaker)?.catch(() => {})
    const note = (frequency: number, at: number, loud: number) => {
      const tone = context.createOscillator()
      const volume = context.createGain()
      tone.type = 'sine'
      tone.frequency.value = frequency
      volume.gain.setValueAtTime(0, at)
      volume.gain.linearRampToValueAtTime(loud, at + 0.03)
      volume.gain.exponentialRampToValueAtTime(0.0001, at + 0.9)
      tone.connect(volume).connect(context.destination)
      tone.start(at)
      tone.stop(at + 1)
    }
    const play = () => {
      const start = context.currentTime + 0.05
      if (kind === 'in') [659.3, 830.6, 987.8].forEach((one, index) => note(one, start + index * 0.18, 0.16))
      else if (kind === 'knock') [659.3, 830.6].forEach((one, index) => note(one, start + index * 0.18, 0.04))
      else note(440, start, 0.05)
      // As long as it rings. Before the first tap on the page, a browser only answers with a warning.
      if (kind === 'in' && navigator.userActivation?.hasBeenActive !== false) navigator.vibrate?.([400, 250, 400])
    }
    play()
    const timer = setInterval(play, { in: 2200, knock: 7000, out: 3000 }[kind])
    return () => {
      clearInterval(timer)
      if (kind === 'in' && navigator.userActivation?.hasBeenActive !== false) navigator.vibrate?.(0)
      void context.close()
    }
  }, [kind])
}

/** `below`: someone else called after that, and is on top for now. */
function Incoming({ ring, below }: { ring: Ringing; below: boolean }) {
  const room = useStore(rooms)?.find((one) => one.id === ring.room)
  // Behind another app, a phone would ring and shake without a word about why, if no notification may say it.
  // So would a computer with a chat that is muted. With another one it's enough that somebody hears it.
  const [seen, setSeen] = useState(() => inView() || (!window.NacreScreen && !rooms.get()?.find((one) => one.id === ring.room)?.muted))
  useEffect(() => {
    if (seen) return
    const look = () => inView() && setSeen(true)
    document.addEventListener('visibilitychange', look)
    addEventListener('focus', look)
    return () => {
      document.removeEventListener('visibilitychange', look)
      removeEventListener('focus', look)
    }
  }, [seen])
  /** In a group two people can start the same call at the same moment, and both ring. */
  const together = () => ringing.get().filter((one) => one === ring || (one.room === ring.room && rooms.get()?.find((room) => room.id === ring.room)?.direct === false))
  const busy = usePart(call, (now) => now !== null)
  // It would be heard in a voice message that somebody speaks at this moment.
  const [speaking] = useState(() => VoiceRecorder.running > 0)
  useRing(below || !seen ? null : busy || speaking ? 'knock' : 'in')
  useEffect(() => {
    const chat = () => rooms.get()?.find((one) => one.id === ring.room)
    let told = false
    // Windows and a Mac keep each of them, so there it's said once.
    const tell = () => { const about = chat(); return Boolean(about && ((SYSTEM_KEEPS_THEM && told) || (showCall(about, ring.video ? 'Video call' : 'Voice call', ring.until) && ((told = !inView()), true)))) }
    if (tell()) setSeen(true)
    // It began on the screen, and goes on ringing behind another app or in the dark.
    const away = () => void (inView() || wasMissed || tell())
    document.addEventListener('visibilitychange', away)
    addEventListener('blur', away)
    let wasMissed = false
    const missed = () => {
      wasMissed = true
      stopRinging(ring)
      const about = chat()
      // Two people started it at the same moment, and the other one still rings.
      if (about?.direct === false && ringing.get().some((one) => one.room === ring.room)) return
      // In a group the others can be in it, and then nobody has missed it yet.
      const goesOn = about?.direct === false && talking
      // They can have answered on another device while this one slept or had no connection. The list knows that, sometimes a moment later.
      // In the chat that somebody looks at it's read at once, and the list doesn't count it.
      const isLookedAt = openRoom.get() === ring.room && inView() && !hasSlept()
      const isMissed = (one: NonNullable<typeof about>) => Boolean(missedCall(isLookedAt ? { ...one, mentions: 1 } : one))
      if (about?.direct && !isMissed(about)) {
        const until = Date.now() + 8000
        const look = setInterval(() => {
          const now = chat()
          if (now && isMissed(now) && !ringing.get().some((one) => one.room === ring.room)) { clearInterval(look); speak(now, false) }
          else if (Date.now() > until) { clearInterval(look); endCall(ring.room) }
        }, 300)
        return
      }
      speak(about, goesOn)
    }
    const speak = (about: ReturnType<typeof chat>, goesOn: boolean) => {
      say(goesOn ? `The call in ${ring.room_name} goes on. You can still join it.` : `Missed call from ${ring.room_name}`)
      if (inView()) endCall(ring.room)
      else if (about) showCall(about, goesOn ? GOES_ON : 'Missed call')
    }
    /** Whether anybody was in it when somebody last looked. */
    let talking = false
    /** And anybody but whoever rang. */
    let others = false
    /** When this last went on. A computer can have slept since, and then the one below says it first. */
    let awake = Date.now()
    let slept = false
    const hasSlept = () => {
      slept ||= Date.now() - awake > 10_000
      awake = Date.now()
      return slept
    }
    const end = setTimeout(missed, Math.max(0, ring.until - Date.now()))
    // Another device of ours answered or declined, or the caller gave up.
    const stop = [
      listen('calls.declined', ({ event, by }) => {
        if (event !== ring.event) return
        if (by === ring.me) stopRinging(ring)
        // They're still in it as this comes, and go now.
        else if (by === ring.from) (talking = others, missed())
      }),
    ]
    // Who is in the call can arrive a little later than the ringing.
    let seen = false
    let empty = 0
    // Android runs the timer of a page that nobody looks at only once a minute, after a while. The engine says it too, so
    // that a phone in a bag doesn't ring on after another device has answered.
    const look = async (byItself = true) => {
      if (byItself) hasSlept()
      
      const { members } = await run('calls.members', { room: ring.room }).catch(() => ({ members: null }))
      if (!ringing.get().includes(ring)) return
      if (members) {
        talking = members.some(({ user }: { user: string }) => user !== ring.me)
        others = members.some(({ user }: { user: string }) => user !== ring.me && user !== ring.from)
      }
      // Another device of ours answered. One that was in the call before it rang didn't: its app was
      // closed or lost its line, and that is why they call back. Clocks differ a little.
      if (members?.some(({ user, since }: { user: string; since: number }) => user === ring.me && since > ring.began - 5000)) stopRinging(ring)
      else if (members?.length) seen = true
      else if (members && (seen || (byItself && ++empty >= 8))) missed()
    }
    const check = setInterval(look, 1000)
    stop.push(listen('calls.others', ({ event }) => void (event === ring.event && look(false))))
    // It can have been answered on another device before it rang here, and the first look by the clock can be a minute away.
    void look(false)
    return () => {
      document.removeEventListener('visibilitychange', away)
      removeEventListener('blur', away)
      clearTimeout(end)
      clearInterval(check)
      stop.forEach((one) => one())
      // The app can lock in the middle of it. Then the notification is all that still says so.
      // They call once more: what says so has the place of this one already.
      if (!wasMissed && app.get().phase === 'ready' && !ringing.get().some((one) => one.room === ring.room)) endCall(ring.room)
    }
  }, [ring])

  // On another device they can leave the chat or block the caller meanwhile. That isn't a call that was missed.
  const wasThere = useRef(false)
  wasThere.current ||= Boolean(room)
  const isOver = room ? room.over || room.blocked : wasThere.current
  useEffect(() => void (isOver && stopRinging(ring)), [isOver, ring])

  const [caller, setCaller] = useState<string | null>(null)
  useEffect(() => {
    run<RoomInfo>('rooms.info', { room: ring.room }).then(({ people }) => setCaller(people.find((one) => one.user_id === ring.from)?.name ?? null), () => {})
  }, [ring])

  // Someone can be in the settings, or look at a picture. Those windows lie over everything else,
  // and nothing beside them can be pressed. So the call comes as one of them then.
  const box = useRef<HTMLDialogElement>(null)
  /** Where the keyboard was before one of its buttons was pressed. */
  const wrote = useRef<HTMLElement | null>(null)
  const layer = useStore(layers)
  useLayoutEffect(() => {
    const dialog = box.current!
    if (dialog.open) dialog.close()
    if (below) return
    const before = document.activeElement as HTMLElement | null
    if (document.querySelector(OPEN_WINDOWS)) {
      dialog.showModal()
      // Not on a button: whoever is typing would decline with the next space.
      dialog.focus()
      return () => {
        // Nothing beside it can have the keyboard as long as it's open.
        dialog.close()
        giveBack(before)
      }
    }
    dialog.show()
    // On a phone the keyboard goes. It needs half of the screen, and on an iPhone it moves the page, with
    // this window at its top, out of sight.
    if (matchMedia('(pointer: coarse)').matches && before?.matches('input, textarea')) return box.current?.focus()
    before?.focus()
    if (document.activeElement !== before) (document.activeElement as HTMLElement | null)?.blur()
    return () => { if (dialog.contains(document.activeElement)) giveBack(wrote.current ?? before) }
  }, [layer, below])

  useEffect(() => {
    guardPresses(1)
    return () => guardPresses(-1)
  }, [])

  // It opens by itself, or comes back to the top, perhaps right under a finger that means another call.
  const [early, setEarly] = useState(true)
  useEffect(() => {
    setEarly(true)
    if (below) return
    const timer = setTimeout(() => setEarly(false), 700)
    return () => clearTimeout(timer)
  }, [below])

  const answers = useRef(false)
  const answer = async (video: boolean) => {
    if (answers.current) return
    answers.current = true
    // Just after the start the list of chats can still be on its way.
    for (let tries = 0; !rooms.get() && tries < 50; tries++) await new Promise((then) => setTimeout(then, 100))
    const room = rooms.get()?.find((one) => one.id === ring.room)
    // The caller can have given up at this moment. The call that is on needn't end for that.
    let there = !call.get()
    for (let tries = 0; !there && tries < 5; tries++) {
      if (tries) await new Promise((then) => setTimeout(then, 400))
      const { members } = await run<{ members: { user: string }[] }>('calls.members', { room: ring.room }).catch(() => ({ members: null }))
      there = !members || members.some(({ user }) => user === ring.from || (room?.direct === false && user !== ring.me))
    }
    // Answered on another device a moment ago, and it still rings here. Two microphones of one call in the same room howl.
    const { members: now } = await run<{ members: { user: string; since: number }[] }>('calls.members', { room: ring.room }).catch(() => ({ members: [] }))
    const twice = now.some(({ user, since }) => user === ring.me && since > ring.began - 5000)
    // Declined meanwhile, here or elsewhere, or it has stopped.
    if (!ringing.get().includes(ring)) return
    for (const one of together()) stopRinging(one)
    if (!there) return say('The call is over.')
    if (!room) return say('This call can’t be answered here.', 'error')
    // The call would be behind them.
    closeWindows()
    void openChat(ring.room)
    // Behind the call nobody sees the chat, and on this person's other devices it would stand there as a
    // missed one. Whatever else is unread stays unread. The call itself isn't counted there.
    if (!room.unread) void markRead(ring.room, { event: ring.event })
    await attempt(joinCall(room, video, { rings: false, answers: ring, mic: !twice }))
    // It can have failed, or be over.
    if (twice && call.get()?.room === ring.room) say('You answered on another device too, so your microphone is off on this one.')
  }
  return (
    <dialog ref={box} tabIndex={-1} className="incoming" onFocus={({ relatedTarget: from }) => { if (from instanceof HTMLElement && !box.current?.contains(from)) wrote.current = from }} onCancel={(event) => event.preventDefault()} onKeyDown={(event) => event.key === 'Escape' && event.preventDefault()} role="alertdialog" aria-label={`Call from ${ring.room_name}`} data-testid="incoming">
      <Avatar name={ring.room_name} seed={room?.contact ?? ring.room} url={room?.avatar} size={52} />
      <span>
        <b>{ring.room_name}</b>
        <small>{room && !room.direct ? `${caller ? `${caller} (${ring.from})` : ring.from} calls the group${ring.video ? ' with video' : ''}` : `${ring.video ? 'Video call' : 'Voice call'} · ${ring.from}`}</small>
        {!canCall() && <small>Answer on another device. This one can’t take calls.</small>}
      </span>
      <Round icon={<PhoneOff size={22} />} label="Decline" look="end" early={early} onClick={() => {
        for (const one of together()) {
          stopRinging(one)
          void run('calls.decline', { room: one.room, event: one.event }).catch(() => {})
        }
      }} />
      {canCall() && <Round icon={ring.video ? <Video size={22} /> : <Phone size={22} />} label="Answer" look="go" early={early} onClick={() => answer(ring.video)} />}
    </dialog>
  )
}

function Round({ icon, label, look = '', on, early, onClick }: { icon: ReactNode; label: string; look?: string; on?: boolean; early?: boolean; onClick: () => void }) {
  return (
    <button type="button" className={`round ${look}`} data-on={on} disabled={early} onClick={onClick} aria-label={label} title={label}>{icon}</button>
  )
}

const nameIn = (now: Call | null, seat: Seat) => (seat.me ? 'You' : now?.seats.some((one) => one.me && one.user === seat.user) ? 'Your other device' : (now?.names[seat.user] ?? seat.user))

function statusWords(now: Call) {
  if (now.status === 'connecting') return 'Connecting…'
  if (now.status === 'reconnecting') return 'Reconnecting…'
  if (now.status === 'waiting' && !now.since) return now.nowhere ? (now.direct ? 'Can’t be reached right now' : 'Nobody can be reached right now') : !now.direct ? 'Waiting for others…' : now.calls ? 'Ringing…' : 'Connecting…'
  if (now.status === 'waiting' && !now.direct) return 'Nobody else is here'
  return ''
}

/** Why nothing is heard from the one person in the call. */
const quietBecause = (now: Call, main?: Seat) => main?.other ? `The security identity of ${nameIn(now, main)} changed` : main?.away ? `${nameIn(now, main)} is in the call, but not connected` : main?.muted ? <><MicOff size={15} aria-hidden /> {nameIn(now, main)} is muted</> : main && !main.open && now.status === 'on' ? 'Waiting for the key…' : main?.weak ? <><WifiOff size={15} aria-hidden /> {nameIn(now, main)} has a weak connection</> : main && now.seats.some((seat) => seat.me && seat.weak) ? <><WifiOff size={15} aria-hidden /> Your connection is weak</> : main && !now.direct ? `With ${nameIn(now, main)}` : null

/** The keyboard goes back to where it was, or else to the text box. */
function giveBack(before: HTMLElement | null) {
  const there = before?.isConnected && before !== document.body
  if (there) before.focus()
  else if (!matchMedia('(pointer: coarse)').matches) document.querySelector<HTMLElement>('.composer textarea')?.focus()
}

/** The call covers everything, so the keyboard and a screen reader stay in it. */
function useCovering() {
  const box = useRef<HTMLElement>(null)
  useEffect(() => {
    const before = document.activeElement as HTMLElement | null
    const below = document.querySelector('.home')
    const look = () => { below?.toggleAttribute('inert', !holdsWindow(below)) }
    look()
    const stop = layers.subscribe(look)
    box.current?.focus()
    return () => {
      stop()
      below?.toggleAttribute('inert', false)
      giveBack(before)
    }
  }, [])
  return box
}

/** What someone looks at stays when the call is made small and large again. */
let view = { call: '', speaker: false, picked: null as string | null, order: [] as string[], loudest: null as string | null }

function FullCall({ now }: { now: Call }) {
  if (now.call !== view.call) view = { call: now.call, speaker: false, picked: null, order: [], loudest: null }
  const box = useCovering()
  const clock = useClock(now.since)
  const [speakerView, setSpeakerView] = useState(view.speaker)
  useEffect(() => void (view.speaker = speakerView), [speakerView])
  const [settings, setSettings] = useState(false)

  // Someone writes "can you hear me?" while the call covers the chat.
  const unread = useStore(rooms)?.find((one) => one.id === now.room)?.unread ?? 0
  const others = now.seats.filter((seat) => !seat.me)
  const me = now.seats.find((seat) => seat.me)
  // Several can share at once. The newest screen of someone else is the large one, until another is picked.
  const [picked, setPicked] = useState(view.picked)
  useEffect(() => void (view.picked = picked), [picked])
  // Whoever stops has to be picked again the next time. Somebody whose line broke is only away for a moment.
  const isOver = now.seats.some((seat) => seat.identity === picked && !seat.away && !seat.screen && !seat.shares)
  useEffect(() => { if (isOver) setPicked(null) }, [isOver])
  const screens = now.seats.filter((seat) => seat.screen)
  const known = view.order.filter((one) => screens.some((seat) => seat.identity === one))
  view.order = [...known, ...screens.map((seat) => seat.identity).filter((one) => !known.includes(one))]
  const theirs = screens.filter((seat) => !seat.me).sort((a, b) => view.order.indexOf(b.identity) - view.order.indexOf(a.identity))
  const sharing = theirs.find((seat) => seat.identity === picked) ?? theirs[0] ?? screens[0]
  // Whoever speaks stays in view while others cough.
  if (!others.some((seat) => seat.identity === view.loudest && seat.speaking)) view.loudest = others.find((seat) => seat.speaking)?.identity ?? view.loudest
  // With many people whoever speaks can be outside of what shows. Not while somebody looks through them by hand.
  const byHand = useRef(-Infinity)
  const speaks = others.find((seat) => seat.identity === view.loudest && seat.speaking)?.identity
  useEffect(() => {
    if (!speaks || performance.now() - byHand.current < 8000) return
    const tile = document.querySelector(`.call-grid [data-identity="${CSS.escape(speaks)}"], .call-strip [data-identity="${CSS.escape(speaks)}"]`)
    tile?.scrollIntoView({ block: 'nearest', inline: 'nearest' })
  }, [speaks])
  const looksThrough = () => { byHand.current = performance.now() }
  // In a group somebody who can't see the pictures has to hear who is there.
  const there = now.direct ? '' : JSON.stringify([...new Set(others.filter((seat) => !seat.away).map((seat) => seat.user))].sort())
  const before = useRef<Map<string, string> | null>(null)
  const [cameOrWent, setCameOrWent] = useState('')
  useEffect(() => {
    if (!there || now.status !== 'on') return
    const all = new Map(others.filter((seat) => !seat.away).map((seat) => [seat.user, nameIn(now, seat)]))
    const was = before.current
    before.current = all
    if (!was) return
    const words = [...[...all].filter(([user]) => !was.has(user)).map(([, name]) => `${name} joined`), ...[...was].filter(([user]) => !all.has(user)).map(([, name]) => `${name} left`)]
    if (words.length) setCameOrWent(words.join(', '))
  }, [there, now.status])
  const main = others.find((seat) => seat.identity === view.loudest) ?? others.find((seat) => !seat.away) ?? others[0]
  const anyPicture = now.seats.some((seat) => seat.camera || seat.screen)
  const focus = sharing ?? (speakerView || others.length === 1 ? main : undefined)
  const connected = others.filter((seat) => !seat.away)
  /** Without a picture nothing else says why it's quiet. With one it stands on the tile, where nobody hears it. */
  const quiet = quietBecause(now, main)
  const allOpen = connected.length > 0 && connected.every((seat) => seat.open)

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      // In the window with the devices a letter picks one of them, and Escape closes that window only.
      if ((event.target as HTMLElement).closest('dialog, input, textarea, select')) return
      // Ctrl V pastes, and nobody expects the camera to go on with it. A key that is held is one press.
      const alone = !event.ctrlKey && !event.metaKey && !event.altKey && !event.repeat
      // Only off. Whoever thinks that they write into the chat would be heard after the first "m" otherwise.
      if (alone && letterOf(event) === 'm' && now.mic) void setMic(false)
      if (alone && letterOf(event) === 'v' && now.camera) void setCamera(false)
      if (event.key === 'Escape') call.set((value) => value && { ...value, small: true })
    }
    addEventListener('keydown', onKey)
    return () => removeEventListener('keydown', onKey)
  }, [now.mic, now.camera])

  return (
    <section ref={box} tabIndex={-1} className="call" data-pictures={anyPicture} data-voice={!anyPicture && others.length <= 1} role="dialog" aria-label={`Call with ${now.name}`} data-testid="call" data-status={now.status}>
      <header>
        <button type="button" className="call-small" onClick={() => call.set({ ...now, small: true })} aria-label="Make the call small"><ChevronDown size={22} aria-hidden /></button>
        <span className="unseen" role="status">{unread > 0 && (unread === 1 ? '1 new message' : `${unread} new messages`)}</span>
        {unread > 0 && <button type="button" className="call-unread" onClick={() => { call.set({ ...now, small: true }); void openChat(now.room) }}><MessageCircle size={15} aria-hidden /> {unread === 1 ? '1 new message' : `${unread} new messages`}</button>}
        <span className="unseen" role="status">{cameOrWent}</span>
        {now.direct && anyPicture && <span className="unseen" role="status">{quiet}</span>}
        <div className="call-head">
          <b>{now.name}</b>
          <small>{now.status === 'reconnecting' && <WifiOff size={13} aria-hidden />}<span role="status">{statusWords(now)}</span>{!statusWords(now) && <span role="timer">{clock}</span>}</small>
        </div>
        {now.unseen ? <span className="call-protected" role="alert"><ShieldAlert size={14} aria-hidden /> Somebody unseen may be listening</span> : allOpen && <span className="call-protected" data-testid="call-protected"><ShieldCheck size={14} aria-hidden /> Encrypted end to end</span>}
        {others.length > 1 && !sharing && (
          <button type="button" className="call-small" onClick={() => setSpeakerView(!speakerView)} aria-label={speakerView ? 'Show everyone' : 'Show who speaks'}>
            {speakerView ? <LayoutGrid size={20} aria-hidden /> : <UserRound size={20} aria-hidden />}
          </button>
        )}
      </header>

      <div className="call-stage" onWheel={looksThrough} onPointerDown={looksThrough} onKeyDown={looksThrough} data-sharing={Boolean(focus?.screen)}>
        {!anyPicture && others.length <= 1 ? (
          <div className="call-column">
            <div className="call-voice" data-speaking={main?.speaking}>
              <span className="rings" aria-hidden><i /><i /><i /></span>
              <Avatar name={now.name} seed={now.contact ?? now.room} url={now.avatar} size={132} />
            </div>
            <h2 className="call-name" aria-hidden>{now.name}</h2>
            <p className="call-words" aria-hidden>{statusWords(now) || clock}</p>
            
            <p className="call-quiet" role="status">{quiet}</p>
          </div>
        ) : focus ? (
          <>
            <Tile seat={focus} track={focus.screen ?? focus.camera} contain={Boolean(focus.screen)} large />
            <div className="call-strip">
              {theirs.filter((seat) => seat !== sharing).map((seat) => (
                <button key={`${seat.identity} screen`} type="button" className="tile-pick" onClick={() => setPicked(seat.identity)} aria-label={`Show ${nameIn(now, seat)}’s screen`}>
                  <Tile seat={seat} track={seat.screen} contain />
                </button>
              ))}
              {now.seats.filter((seat) => seat !== focus || sharing).filter((seat) => !seat.me || seat.camera || now.seats.length > 2).map((seat) => <Tile key={seat.identity} seat={seat} track={seat.camera} />)}
            </div>
          </>
        ) : (
          <div className="call-grid" data-seats={now.seats.length} data-many={now.seats.length > 3} style={{ ['--columns' as string]: Math.ceil(Math.sqrt(now.seats.length)) }}>
            {[...others, ...(me ? [me] : [])].map((seat) => <Tile key={seat.identity} seat={seat} track={seat.camera} />)}
          </div>
        )}
      </div>

      <footer>
        <Round icon={now.mic ? <Mic size={22} /> : <MicOff size={22} />} label={now.mic ? 'Mute' : 'Unmute'} on={!now.mic} onClick={() => setMic(!now.mic)} />
        <Round icon={now.camera ? <Video size={22} /> : <VideoOff size={22} />} label={now.camera ? 'Turn the camera off' : 'Turn the camera on'} on={now.camera} onClick={() => setCamera(!now.camera)} />
        {now.camera && matchMedia('(pointer: coarse)').matches && <Round icon={<SwitchCamera size={22} />} label="Switch camera" onClick={flipCamera} />}
        {now.loud !== undefined && !now.camera && <Round icon={now.loud ? <Volume2 size={22} /> : <Volume1 size={22} />} label={now.loud ? 'Turn the speaker off' : 'Turn the speaker on'} on={now.loud} onClick={() => void setLoud(!now.loud)} />}
        {canShareScreen && <Round icon={now.screen ? <MonitorX size={22} /> : <MonitorUp size={22} />} label={now.screen ? 'Stop sharing' : 'Share your screen'} on={now.screen} onClick={() => setScreen(!now.screen)} />}
        <Round icon={<Settings2 size={22} />} label="Microphone, camera and speaker" onClick={() => setSettings(true)} />
        <Round icon={<PhoneOff size={22} />} label="Leave the call" look="end" onClick={leaveCall} />
      </footer>
      {settings && <DeviceDialog onClose={() => setSettings(false)} />}
    </section>
  )
}

function Tile({ seat, track, large, contain }: { seat: Seat; track: Track | null; large?: boolean; contain?: boolean }) {
  const name = nameIn(useStore(call), seat)
  const offline = useStore(connection) === 'offline'
  return (
    <div className={`tile ${large ? 'large' : ''}`} data-speaking={seat.speaking} data-user={seat.user} data-identity={seat.identity}>
      {track && (seat.open || seat.me) ? <Picture track={track} mirror={seat.me && !contain} contain={contain} /> : <Avatar name={name} seed={seat.user} size={large ? 120 : 64} />}
      {seat.other ? <span className="tile-wait">Security identity changed</span> : seat.away ? <span className="tile-wait">Not connected</span> : !seat.open && !seat.me && <span className="tile-wait">{offline ? 'You’re offline, trying again…' : 'Waiting for the key…'}</span>}
      <span className="tile-name">{seat.muted && <MicOff size={13} aria-label="Muted" />}{seat.weak && <WifiOff size={13} aria-label="Weak connection" />}{name}</span>
    </div>
  )
}

function Picture({ track, mirror, contain }: { track: Track; mirror?: boolean; contain?: boolean }) {
  const video = useRef<HTMLVideoElement>(null)
  useEffect(() => {
    const element = video.current!
    track.attach(element)
    return () => void track.detach(element)
  }, [track])
  // One's own face is shown as in a mirror. What lies before the camera at the back isn't: nobody
  // could read it, and it would move the wrong way. The camera changes within the same track.
  const [back, setBack] = useState(false)
  useEffect(() => {
    const look = () => setBack(track.mediaStreamTrack.getSettings().facingMode === 'environment')
    look()
    track.on(TrackEvent.Restarted, look)
    return () => void track.off(TrackEvent.Restarted, look)
  }, [track])
  return <video ref={video} className={`${mirror && !back ? 'mirror' : ''} ${contain ? 'contain' : ''}`} autoPlay playsInline muted />
}

function SmallCall({ now }: { now: Call }) {
  const clock = useClock(now.since)
  const others = now.seats.filter((seat) => !seat.me)
  // What goes out is said first. The buttons for it aren't here.
  const sends = now.screen ? ' · Screen shared' : now.camera ? ' · Camera on' : ''
  // One person can be there with a phone and a laptop.
  const people = new Set(others.map((seat) => seat.user))
  for (const seat of now.seats) if (seat.me) people.delete(seat.user)
  const only = now.direct || !people.size ? '' : people.size === 1 ? ` · ${nameIn(now, others.find((seat) => people.has(seat.user))!)}` : ` · ${people.size} others`
  // What the large window would show: a screen first, the picked one or the newest, and then whoever speaks.
  const newest = [...view.order].reverse()
  const shares = others.filter((seat) => seat.open && seat.screen).sort((a, b) => Number(b.identity === view.picked) - Number(a.identity === view.picked) || newest.indexOf(a.identity) - newest.indexOf(b.identity))
  const faces = others.filter((seat) => seat.open && seat.camera)
  const spoke = useRef<string | null>(view.call === now.call ? view.loudest : null)
  if (!faces.some((seat) => seat.identity === spoke.current && seat.speaking)) spoke.current = faces.find((seat) => seat.speaking)?.identity ?? spoke.current
  const picture = shares[0] ?? faces.find((seat) => seat.identity === spoke.current) ?? faces[0]
  // Lists leave room for it at their end.
  useEffect(() => {
    document.documentElement.toggleAttribute('data-small-call', true)
    return () => void document.documentElement.toggleAttribute('data-small-call', false)
  }, [])
  return (
    <div className="small-call" data-testid="small-call">
      {/* Its words change every second, and a screen reader would say them each time. */}
      <button type="button" className="small-call-main" onClick={() => call.set({ ...now, small: false })}>
        <span className="unseen">Open the call with {now.name}{sends || only}</span>
        {picture ? <Picture key={`${picture.identity} ${Boolean(picture.screen)}`} track={(picture.screen ?? picture.camera)!} contain={Boolean(picture.screen)} /> : <Avatar name={now.name} seed={now.contact ?? now.room} url={now.avatar} size={38} />}
        <span aria-hidden><b>{now.name}</b><small>{statusWords(now) || clock}{sends || only}</small></span>
        <Maximize2 size={16} aria-hidden />
      </button>
      <span className="unseen" role="status">{statusWords(now)}</span>
      <Round icon={now.mic ? <Mic size={18} /> : <MicOff size={18} />} label={now.mic ? 'Mute' : 'Unmute'} on={!now.mic} onClick={() => setMic(!now.mic)} />
      <Round icon={<PhoneOff size={18} />} label="Leave the call" look="end" onClick={() => { giveBack(null); void leaveCall() }} />
    </div>
  )
}

function DeviceDialog({ onClose }: { onClose: () => void }) {
  const kinds = [['audioinput', 'Microphone'], ['videoinput', 'Camera'], ['audiooutput', 'Speaker']] as const
  const [all, setAll] = useState<Record<string, MediaDeviceInfo[]>>({})
  const [, again] = useState(0)
  useEffect(() => {
    const look = () => kinds.forEach(([kind]) => devices(kind).then((list) => setAll((now) => ({ ...now, [kind]: list }))))
    look()
    // The system hides a headset that was connected in the middle of the call, until the person allows it.
    void headsetAllowed().then(look)
    // Someone opens this, finds their headset missing and plugs it in.
    const media = navigator.mediaDevices
    media?.addEventListener('devicechange', look)
    return () => media?.removeEventListener('devicechange', look)
  }, [])
  return (
    <Dialog title="Microphone, camera and speaker" onClose={onClose} footer={<Button look="main" onClick={onClose}>Done</Button>}>
      <div className="stack">
        {kinds.map(([kind, label]) => all[kind]?.length > 0 && (
          <label key={kind} className="field"><span>{label}</span>
            <select value={chosen(kind) ?? 'default'} onChange={async (event) => { await choose(kind, event.target.value); again((n) => n + 1) }}>
              {/* A Mac doesn't list what the system itself uses. */}
              {!all[kind].some(({ deviceId }) => deviceId === (chosen(kind) ?? 'default')) ? <option value={chosen(kind) ?? 'default'}>The one the system uses</option> : canGoBack(kind, all[kind]) && <option value="default">The one the system uses</option>}
              {all[kind].map((device, index) => <option key={device.deviceId} value={device.deviceId}>{device.label || `${label} ${index + 1}`}</option>)}
            </select>
          </label>
        ))}
      </div>
    </Dialog>
  )
}
