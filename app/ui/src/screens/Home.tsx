import { useEffect, useRef, useState } from 'react'
import { letterOf, Mark } from '../parts/basics'
import { Boundary, Failed } from '../parts/Boundary'
import { connection, leaving, openChat, openOrShow, openRoom, rooms, say, usePart, useStore } from '../store'
import { MAC, OPEN_WINDOWS, PHONE } from '../system'
import { ChatList } from './ChatList'
import { Conversation } from './Conversation'
import { NewChat } from './NewChat'
import { Settings } from './Settings'
import { Shell } from './Start'

export type Sheet = null | 'new' | 'settings'

export function Home() {
  const room = useStore(openRoom)
  const list = useStore(rooms)
  const offline = usePart(connection, (now) => now === 'offline')
  const [sheet, setSheet] = useState<Sheet>(null)

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      const key = letterOf(event)
      // On a Mac, Ctrl and Option move within the words that somebody writes.
      const command = (MAC ? event.metaKey : event.metaKey || event.ctrlKey) && !event.altKey
      const writes = MAC && (event.target as Element).matches?.('input, textarea')
      // They stand last on the page, a hundred messages away.
      const urgent = event.key === 'F6' && document.querySelector<HTMLElement>('.incoming[open] .go, .small-call button')
      if (urgent) {
        event.preventDefault()
        urgent.focus()
      }
      // What somebody wrote or picked in a window would go with it.
      const free = !document.querySelector(OPEN_WINDOWS)
      // Nobody sees which chat is open behind a call that fills the window.
      const behind = Boolean(document.querySelector('.call'))
      if (command && key === 'n') {
        event.preventDefault()
        if (free) setSheet('new')
      }
      if (command && key === ',') {
        event.preventDefault()
        if (free) setSheet('settings')
      }
      if (command && key === 'k') {
        event.preventDefault()
        if (behind) return
        const field = () => document.querySelector<HTMLInputElement>('.chat-list input[type=search]')
        // In a narrow window the open chat covers the list. Without this the name would go out as a message.
        if (openRoom.get() && !field()?.getClientRects().length && !document.querySelector(OPEN_WINDOWS)) {
          if (history.state?.chat) history.back()
          else openRoom.set(null)
          let tries = 0
          const look = setInterval(() => {
            if (field()?.getClientRects().length) field()!.focus()
            else if (++tries < 20) return
            clearInterval(look)
          }, 50)
        }
        field()?.focus()
      }
      if (event.altKey && !writes && !behind && (event.key === 'ArrowDown' || event.key === 'ArrowUp') && !document.querySelector(OPEN_WINDOWS)) {
        // As they stand in the list: pinned ones first, and only those of the chosen kind.
        const all = [...document.querySelectorAll<HTMLElement>('.chat-list [data-room]')]
        const at = all.findIndex((one) => one.dataset.room === openRoom.get())
        const next = all[at + (event.key === 'ArrowDown' ? 1 : -1)]
        if (next) {
          event.preventDefault()
          next.scrollIntoView({ block: 'nearest' })
          void openChat(next.dataset.room!)
        }
      }
    }
    addEventListener('keydown', onKey)
    return () => removeEventListener('keydown', onKey)
  }, [])

  // The system's back gesture leaves a chat before it leaves the app.
  useEffect(() => {
    if (!room) return
    history.pushState({ chat: room }, '')
    const back = () => openRoom.set(null)
    addEventListener('popstate', back)
    return () => removeEventListener('popstate', back)
  }, [Boolean(room)])

  // On a phone, or enlarged, the list takes the place of the chat. Whoever goes by the keyboard goes on where they were.
  const last = useRef<string | null>(null)
  useEffect(() => {
    if (room) {
      last.current = room
      // There the row that was tapped is gone, and a screen reader would say nothing of the chat that came instead.
      // With a mouse or a keyboard the text box takes it, as soon as it's there.
      const at = document.activeElement
      if (matchMedia('(max-width: 760px) and (pointer: coarse)').matches && (!at || at === document.body || at.closest('.chat-list'))) document.querySelector<HTMLElement>('.conversation-title')?.focus({ preventScroll: true })
      return
    }
    const at = last.current
    last.current = null
    if (at && (document.activeElement === document.body || !document.activeElement)) document.querySelector<HTMLElement>(`.chat-list [data-room="${CSS.escape(at)}"]`)?.focus({ preventScroll: true })
  }, [room])

  const here = list?.find((one) => one.id === room)
  // Someone else took us out of the chat that is open.
  const had = useRef<{ id: string; name: string; direct: boolean } | null>(null)
  // Whoever is asked back into a chat finds the question in the list, and can't write until then. Right
  // after they accepted, the list can still say that they're invited.
  const again = Boolean(here?.invited && had.current?.id === room)
  const open = again ? undefined : here
  useEffect(() => {
    if (!room) had.current = null
    if (again) {
      openOrShow(here!.id)
      say(`You’re invited to ${here!.name} again.`)
    } else if (open) {
      if (!open.invited) had.current = open
    } else if (list && room && had.current?.id === room) {
      openRoom.set(null)
      if (!leaving.has(room)) say(had.current.direct ? `You’re no longer in the chat with ${had.current.name}.` : `You’re no longer in ${had.current.name}.`)
    }
  }, [open, again, list, room])
  return (
    <div className="home" data-open={Boolean(open)}>
      <span className="unseen" role="status">{offline && (navigator.onLine ? 'The server can’t be reached. What you write waits until it can.' : 'No connection. What you write waits until there is one.')}</span>
      <Boundary instead={(again) => <section className="chat-list"><Failed what="The list of chats" again={again} /></section>}>
        <ChatList onSheet={setSheet} />
      </Boundary>
      {room && open ? (
        <Boundary key={room} instead={(again) => <main className="conversation"><Failed what="This chat" again={again} back={() => openRoom.set(null)} /></main>}>
          <Conversation room={open} />
        </Boundary>
      ) : (
        <aside className="nothing-open" aria-label="Nothing open">
          <div className="hero">
            <span className="hero-shell" aria-hidden><Shell /><Mark size={56} /></span>
            <h2>Pick a chat</h2>
            <p>{PHONE ? 'Or start a new one.' : `Or press ${MAC ? '⌘' : 'Ctrl'} N to start a new one.`} Messages, files and calls are encrypted so that only the people in a chat can open them.</p>
            {!PHONE && <div className="hero-keys" aria-hidden>
              <span><kbd>{MAC ? '⌘' : 'Ctrl'}</kbd><kbd>N</kbd></span><span>New chat</span>
              <span><kbd>{MAC ? '⌘' : 'Ctrl'}</kbd><kbd>K</kbd></span><span>Search</span>
              <span><kbd>{MAC ? '⌥' : 'Alt'}</kbd><kbd>↑</kbd><kbd>↓</kbd></span><span>Next chat</span>
              <span><kbd>{MAC ? '⌘' : 'Ctrl'}</kbd><kbd>,</kbd></span><span>Settings</span>
            </div>}
          </div>
        </aside>
      )}
      {sheet === 'new' && <NewChat onClose={() => setSheet(null)} />}
      {sheet === 'settings' && <Settings onClose={() => setSheet(null)} />}
    </div>
  )
}
