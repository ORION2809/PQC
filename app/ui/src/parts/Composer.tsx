import { ArrowUp, Check, Hourglass, Mic, Paperclip, Smile, Trash2, X } from 'lucide-react'
import { type ClipboardEvent, type KeyboardEvent, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { run } from '../engine'
import { disappearWords, FILE_WORDS, gist, length, shortName, size } from '../format'
import { prepare, type Ready, VoiceRecorder } from '../media'
import { fileName } from '../names'
import { app, attempt, say, useStore } from '../store'
import type { Item, RoomInfo, RoomSummary } from '../types'
import { Avatar, Button, Dialog, IconButton } from './basics'
import { EmojiPicker } from './Emoji'

export type Editing = { kind: 'reply' | 'edit'; item: Item } | null

export function Composer({ room, info, draft, editing, onEditing, nameOf }: { room: RoomSummary; info: RoomInfo | null; draft: string; editing: Editing; onEditing: (editing: Editing) => void; nameOf: (user: string) => string }) {
  const me = useStore(app).user_id
  const [text, setText] = useState(draft)
  const [files, setFiles] = useState<File[]>([])
  const [emoji, setEmoji] = useState(false)
  const [voice, setVoice] = useState<VoiceRecorder | null>(null)
  const [asking, setAsking] = useState<{ word: string; start: number } | null>(null)
  const [choice, setChoice] = useState(0)
  const mentions = useRef(new Map<string, string>())
  const box = useRef<HTMLTextAreaElement>(null)
  const picker = useRef<HTMLInputElement>(null)
  const typed = useRef(0)
  const kept = useRef(draft)
  // The microphone goes off with the view: another chat, the lock, a warning in its place.
  const recording = useRef<VoiceRecorder | null>(null)
  const gone = useRef(false)
  useEffect(() => {
    gone.current = false
    return () => {
      gone.current = true
      void recording.current?.cancel()
    }
  }, [])
  async function record() {
    const voice = await attempt(VoiceRecorder.start(() => {}))
    if (gone.current) return void voice?.cancel()
    recording.current = voice ?? null
    setVoice(voice ?? null)
  }

  useLayoutEffect(() => {
    const field = box.current
    if (!field) return
    field.style.height = 'auto'
    field.style.height = `${Math.min(field.scrollHeight, 180)}px`
  }, [text, voice])

  useEffect(() => {
    if (editing?.kind === 'edit') {
      kept.current = text
      setText(editing.item.text ?? '')
    }
    if (editing) box.current?.focus()
  }, [editing])

  // A draft stays with its chat, encrypted on this device.
  const latest = useRef({ text, editing })
  latest.current = { text, editing }
  useEffect(() => {
    if (editing?.kind === 'edit') return
    const wait = setTimeout(() => run('timeline.save_draft', { room: room.id, text }).catch(() => {}), 600)
    return () => clearTimeout(wait)
  }, [text, room.id, editing])
  useEffect(() => () => {
    const { text, editing } = latest.current
    if (editing?.kind !== 'edit') run('timeline.save_draft', { room: room.id, text }).catch(() => {})
    if (typed.current) run('timeline.typing', { room: room.id, on: false }).catch(() => {})
  }, [room.id])

  const people = info?.people.filter((person) => !person.me && !person.invited) ?? []
  const suggestions = asking && !room.direct
    ? people.filter((person) => (person.name ?? shortName(person.user_id)).toLowerCase().startsWith(asking.word.toLowerCase())).slice(0, 5)
    : []

  function write(value: string, caret: number) {
    setText(value)
    const found = /(^|\s)@([\p{L}\p{N}_.-]*)$/u.exec(value.slice(0, caret))
    setAsking(found ? { word: found[2], start: caret - found[2].length - 1 } : null)
    setChoice(0)
    if (Date.now() - typed.current > 3000 && value) {
      typed.current = Date.now()
      run('timeline.typing', { room: room.id, on: true }).catch(() => {})
    }
  }

  function mention(index: number) {
    const person = suggestions[index]
    const name = person.name ?? shortName(person.user_id)
    mentions.current.set(name, person.user_id)
    setText(`${text.slice(0, asking!.start)}@${name} ${text.slice(asking!.start + asking!.word.length + 1)}`)
    setAsking(null)
    box.current?.focus()
  }

  async function send() {
    const words = text.trim()
    if (!words) return
    if (typed.current) run('timeline.typing', { room: room.id, on: false }).catch(() => {})
    typed.current = 0
    if (editing?.kind === 'edit') {
      const { event, transaction } = editing.item
      onEditing(null)
      setText(kept.current)
      if (words !== editing.item.text) await attempt(run('timeline.edit', { room: room.id, event, transaction, text: words }))
      return
    }
    const mentioned = [...mentions.current].filter(([name]) => words.includes(`@${name}`)).map(([, user]) => user)
    const reply_to = editing?.item.event
    setText('')
    onEditing(null)
    mentions.current.clear()
    const sent = await attempt(run('timeline.send', { room: room.id, text: words, reply_to, mentions: mentioned }).then(() => true))
    if (!sent) setText(words)
  }

  function onKeyDown(event: KeyboardEvent) {
    if (suggestions.length) {
      if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
        event.preventDefault()
        return setChoice((choice + (event.key === 'ArrowDown' ? 1 : suggestions.length - 1)) % suggestions.length)
      }
      if (event.key === 'Enter' || event.key === 'Tab') {
        event.preventDefault()
        return mention(choice)
      }
      if (event.key === 'Escape') return setAsking(null)
    }
    if (event.key === 'Escape' && editing) {
      if (editing.kind === 'edit') setText(kept.current)
      onEditing(null)
    }
    // On a phone, Enter makes a new line and the button sends.
    if (event.key === 'Enter' && !event.shiftKey && !event.nativeEvent.isComposing && !matchMedia('(pointer: coarse)').matches) {
      event.preventDefault()
      void send()
    }
  }

  const add = (list: FileList | File[] | null | undefined) => list?.length && setFiles([...list].slice(0, 20))
  const onPaste = (event: ClipboardEvent) => {
    if (event.clipboardData.files.length) {
      event.preventDefault()
      add(event.clipboardData.files)
    }
  }
  useEffect(() => {
    const view = document.querySelector('.conversation')!
    const over = (event: Event) => event.preventDefault()
    const drop = (event: Event) => {
      event.preventDefault()
      add((event as DragEvent).dataTransfer?.files)
    }
    view.addEventListener('dragover', over)
    view.addEventListener('drop', drop)
    return () => {
      view.removeEventListener('dragover', over)
      view.removeEventListener('drop', drop)
    }
  }, [])

  if (voice) {
    return <Recording voice={voice} onEnd={async (ready) => {
      setVoice(null)
      if (ready) await attempt(run('timeline.send_file', { room: room.id, reply_to: editing?.item.event, ...ready }))
      onEditing(null)
    }} />
  }
  return (
    <footer className="composer">
      {suggestions.length > 0 && (
        <ul className="suggestions" role="listbox" aria-label="Mention someone">
          {suggestions.map((person, index) => (
            <li key={person.user_id} role="option" aria-selected={index === choice}>
              <button type="button" onMouseDown={(event) => { event.preventDefault(); mention(index) }}>
                <Avatar name={person.name ?? person.user_id} seed={person.user_id} url={person.avatar} size={26} /> {person.name ?? shortName(person.user_id)}
              </button>
            </li>
          ))}
        </ul>
      )}
      {editing && (
        <div className="editing">
          <span>
            <b>{editing.kind === 'edit' ? 'Edit message' : `Reply to ${editing.item.own ? 'yourself' : (editing.item.name ?? nameOf(editing.item.sender))}`}</b>
            <small>{gist(editing.item, me)}</small>
          </span>
          <IconButton icon={X} label="Stop" size={17} onClick={() => { if (editing.kind === 'edit') setText(kept.current); onEditing(null) }} />
        </div>
      )}
      {Boolean(info?.disappearing) && <p className="disappears"><Hourglass size={12} aria-hidden /> Messages disappear after {disappearWords(info!.disappearing)}</p>}
      <div className="composer-line">
        <IconButton icon={Paperclip} label="Attach files" onClick={() => picker.current?.click()} disabled={editing?.kind === 'edit'} />
        <input ref={picker} type="file" multiple hidden data-testid="files" onChange={(event) => { add(event.target.files); event.target.value = '' }} />
        <div className="composer-field">
          <textarea
            ref={box}
            rows={1}
            value={text}
            placeholder="Message"
            aria-label="Message"
            onChange={(event) => write(event.target.value, event.target.selectionStart)}
            onKeyDown={onKeyDown}
            onPaste={onPaste}
            autoFocus={!matchMedia('(pointer: coarse)').matches}
          />
          <IconButton icon={Smile} label="Emoji" onClick={() => setEmoji(!emoji)} aria-expanded={emoji} />
        </div>
        {text.trim() || editing?.kind === 'edit' ? (
          <IconButton icon={editing?.kind === 'edit' ? Check : ArrowUp} label={editing?.kind === 'edit' ? 'Save' : 'Send'} look="send" onClick={send} />
        ) : (
          <IconButton icon={Mic} label="Record a voice message" look="send soft" onClick={record} />
        )}
      </div>
      {emoji && <EmojiPicker onClose={() => setEmoji(false)} onPick={(one) => { setText((now) => now + one); box.current?.focus() }} />}
      {files.length > 0 && <SendFiles files={files} room={room} replyTo={editing?.item.event} onClose={() => { setFiles([]); onEditing(null) }} />}
    </footer>
  )
}

function Recording({ voice, onEnd }: { voice: VoiceRecorder; onEnd: (ready: Ready | null) => void }) {
  const [, tick] = useState(0)
  useEffect(() => {
    const timer = setInterval(() => tick((n) => n + 1), 200)
    return () => clearInterval(timer)
  }, [])
  const elapsed = voice.elapsed()
  return (
    <footer className="composer">
      <div className="composer-line recording" role="status">
        <IconButton icon={Trash2} label="Throw away" onClick={async () => { await voice.cancel(); onEnd(null) }} />
        <span className="recording-dot" aria-hidden />
        <span className="recording-time">{length(elapsed)}</span>
        <span className="recording-words">Recording</span>
        <IconButton icon={ArrowUp} label="Send voice message" look="send" onClick={async () => {
          if (voice.elapsed() < 600) {
            await voice.cancel()
            say('That was too short to send.')
            return onEnd(null)
          }
          onEnd(await voice.finish())
        }} />
      </div>
    </footer>
  )
}

function SendFiles({ files, room, replyTo, onClose }: { files: File[]; room: RoomSummary; replyTo?: string | null; onClose: () => void }) {
  const [caption, setCaption] = useState('')
  const [original, setOriginal] = useState(false)
  const [busy, setBusy] = useState(false)
  const [previews, setPreviews] = useState<string[]>([])
  const pictures = files.some((file) => /^(image|video)\//.test(file.type))
  /** Those that may still say where they were made. The person decides. */
  const [doubtful, setDoubtful] = useState<File[] | null>(null)
  const captioned = useRef(false)
  useEffect(() => {
    const urls = files.map((file) => (file.type.startsWith('image/') ? URL.createObjectURL(file) : ''))
    setPreviews(urls)
    return () => urls.forEach((url) => url && URL.revokeObjectURL(url))
  }, [files])

  async function send(these = files, anyway = original) {
    setBusy(true)
    const left: File[] = []
    for (const file of these) {
      const done = await attempt(prepare(file, anyway).then(async ({ ready, clean }) => {
        if (!clean) return left.push(file)
        const first = captioned.current ? {} : { caption, reply_to: replyTo ?? undefined }
        await run('timeline.send_file', { room: room.id, ...ready, ...first })
        return (captioned.current = true)
      }))
      if (!done) return setBusy(false)
    }
    if (!left.length) return onClose()
    setDoubtful(left)
    setBusy(false)
  }
  if (doubtful) {
    const one = doubtful.length === 1
    return (
      <Dialog title="Send as it is?" onClose={onClose} footer={
        <>
          <Button look="plain" busy={busy} onClick={() => send(doubtful, true)}>Send anyway</Button>
          <Button look="main" onClick={onClose}>Don’t send</Button>
        </>
      }>
        <p>{one ? `“${fileName(doubtful[0].name)}” may say` : `${doubtful.length} of the files may say`} where and with which device {one ? 'it was' : 'they were'} made, and Nacre can’t take that out of {one ? 'this kind of file' : 'them'}.{doubtful.length < files.length && ' The others are on their way.'}</p>
      </Dialog>
    )
  }
  return (
    <Dialog title={files.length === 1 ? `Send ${FILE_WORDS[files[0].type.split('/')[0]]?.toLowerCase() ?? 'file'}` : `Send ${files.length} files`} onClose={onClose} footer={
      <>
        <Button look="plain" onClick={onClose}>Cancel</Button>
        <Button look="main" busy={busy} onClick={() => send()}>Send</Button>
      </>
    }>
      <div className={`file-previews ${files.length === 1 ? 'one' : ''}`}>
        {files.map((file, index) => (
          <figure key={index}>
            {previews[index] ? <img src={previews[index]} alt="" /> : <span className="file-icon"><Paperclip size={20} aria-hidden /></span>}
            <figcaption><b>{file.name}</b><small>{size(file.size)}</small></figcaption>
          </figure>
        ))}
      </div>
      <input value={caption} onChange={(event) => setCaption(event.target.value)} placeholder="Add a caption" aria-label="Caption" onKeyDown={(event) => event.key === 'Enter' && send()} autoFocus />
      {pictures && (
        <label className="check"><input type="checkbox" checked={original} onChange={(event) => setOriginal(event.target.checked)} />
          <span>Send the original<small>It keeps what the camera wrote into it, like the place and the device.</small></span></label>
      )}
    </Dialog>
  )
}
