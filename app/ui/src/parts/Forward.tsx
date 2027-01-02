import { Search } from 'lucide-react'
import { useEffect, useMemo, useRef, useState } from 'react'
import { giveBack } from '../focus'
import { people, shortName } from '../format'
import { code, run } from '../engine'
import { mediaUrl, sentOn, stillOf, toBase64 } from '../media'
import { plainName } from '../pictures'
import { isCalled } from '../names'
import { app, attempt, forwardLeft, isGoingOut, deviceNow, isGoneFor, rooms, say, useStore } from '../store'
import { closedByApp } from '../system'
import type { Item } from '../types'
import { sameNames, whose } from '../whose'
import { Avatar, Dialog, Empty } from './basics'

const wordsOf = ({ type, text, file }: Item) => JSON.stringify([type, text, file?.name, file?.info?.mimetype, file?.source])

/** Forwarding encrypts the message again for the other chat. It says that it was forwarded, not who wrote it. */
export function ForwardDialog({ item, room: from, onClose }: { item: Item; room: string; onClose: () => void }) {
  const now = useStore(rooms) ?? []
  // In the order of when it opened. Otherwise a message that arrives moves another chat under the finger.
  const [order] = useState(() => now.map((room) => room.id))
  // The same when somebody in between takes a name that fits what was typed.
  const [names] = useState(() => new Map(now.map((room) => [room.id, room.name])))
  const device = useRef(deviceNow()).current
  const place = (id: string) => (order.includes(id) ? order.indexOf(id) : order.length)
  const list = [...now].sort((one, other) => place(one.id) - place(other.id))
  const same = useMemo(() => sameNames(list), [list])
  const [query, setQuery] = useState('')
  const [busy, setBusy] = useState<string | null>(null)
  const here = useRef(true)
  /** They closed it themselves, because it was the wrong chat for example. A press on a notification closes it too, and means nothing. */
  const closed = useRef(false)
  /** They heard that it may say where it was made, and chose the chat once more. */
  const heard = useRef(false)
  useEffect(() => { here.current = true; return () => void (here.current = false) }, [])
  // Somebody took it back, or its time was over, while the person looks for the chat.
  const stands = item.kind === 'message'
  const gone = useRef(false)
  useEffect(() => {
    if (stands) return
    gone.current = true
    say('That message isn’t here any more.')
    onClose()
  }, [stands])
  // When its time is over, its row goes, and this window with it. What is under way then doesn’t go out either.
  const last = useRef(item)
  const went = useRef(false)
  last.current = item
  // Whoever wrote it can change it while the person looks for the chat, and that would go out in the person's name.
  const chosen = useRef(wordsOf(item)).current
  const isAnother = () => {
    if (wordsOf(last.current) === chosen) return false
    say('That message was changed meanwhile. Look at it again before you forward it.')
    if (here.current) onClose()
    return true
  }
  const isGone = () => {
    const end = last.current.expires_at
    // Somebody else can have signed in meanwhile.
    return gone.current || device !== deviceNow() || Boolean(end && end <= Date.now())
  }
  useEffect(() => () => {
    if (isGone() && !gone.current && !closed.current && !went.current && app.get().phase === 'ready') say('That message isn’t here any more.')
  }, [])
  const shown = list.filter((room) => !room.invited && !room.over && !room.left && !room.blocked && room.encrypted && isCalled(query.trim().replace(/^[@＠]/, ''), names.get(room.id) ?? room.name, room.contact && (query.includes(':') ? room.contact : shortName(room.contact))))

  async function send(room: string, name: string) {
    setBusy(room)
    let locked = false
    const sent = await attempt(isGoingOut((async () => {
      await run('timeline.need', { room })
      // One that isn't loaded any more can have been deleted without this window hearing of it.
      const stillThere = async () => {
        if (!gone.current && item.event && await isGoneFor(from, item.event)) {
          gone.current = true
          say('That message isn’t here any more.')
        }
        return !isGone()
      }
      if (!await stillThere()) return false
      if (item.type === 'text' || !item.file) {
        if (closed.current || isAnother()) return false
        went.current = true
        await run('timeline.send', { room, text: item.text, forwarded: true })
      } else {
        const { info, name: file, source, waveform } = item.file
        const { file: bytes, clean } = await sentOn(await fetch(await mediaUrl(source, info?.mimetype)).then((answer) => answer.blob()), info?.mimetype)
        if (!clean && !heard.current) {
          heard.current = true
          say(`“${file}” may say where and with what it was made. Choose the chat again to send it as it is.`)
          return false
        }
        const data = await toBase64(bytes)
        const still = await stillOf(bytes)
        if (!await stillThere() || closed.current || isAnother()) return false
        went.current = true
        // What a camera calls a picture says when it was made.
        const plain = item.type === 'image' || item.type === 'video' ? plainName(file, item.type === 'video' ? 'Video' : 'Photo') : file
        await run('timeline.send_file', { room, name: plain, mime: info?.mimetype ?? 'application/octet-stream', data, caption: item.text, width: info?.w, height: info?.h, duration: info?.duration, waveform: waveform?.map((level) => level / 1024), ...still, forwarded: true })
      }
      // The engine closes it by itself later on. The person can be in that chat by now.
      return true
    })()).catch((error) => { locked = code(error) === 'locked'; throw error }))
    // While it's locked nobody sees that, and afterwards nothing would say so.
    if (locked || (!sent && app.get().phase === 'locked')) forwardLeft()
    setBusy(null)
    if (!sent) went.current = false
    if (sent) {
      say(`On its way to ${name}`)
      // Someone can have closed this one and opened the next.
      if (here.current) onClose()
    }
  }
  useEffect(() => { if (busy === null) giveBack() }, [busy])
  return (
    <Dialog title="Forward to" onClose={() => { closed.current = !closedByApp(); onClose() }}>
      <div className="search">
        <Search size={17} aria-hidden />
        <input type="search" placeholder="Search chats" aria-label="Search chats" value={query} onChange={(event) => setQuery(event.target.value)} autoFocus />
      </div>
      <div className="people">
        {shown.map((room) => (
          <button key={room.id} type="button" className="person" onClick={() => send(room.id, room.name)} disabled={busy !== null}>
            <Avatar name={room.name} seed={room.contact ?? room.id} url={room.avatar} size={40} />
            <span><b>{room.name}</b><small>{room.direct ? room.contact : same.has(room.id) ? whose(room) : people(room.people)}</small></span>
            {busy === room.id && <span className="spinner" />}
          </button>
        ))}
        {!shown.length && <Empty title="No chat found">You can forward to the chats that you have. Start one with the person first.</Empty>}
      </div>
    </Dialog>
  )
}
