import { ArrowUp, Check, Hourglass, Mic, Paperclip, Smile, Trash2, X } from 'lucide-react'
import { type ClipboardEvent, type KeyboardEvent, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { flushSync } from 'react-dom'
import { call, inCall } from '../call'
import { code, run, words as problem } from '../engine'
import { disappearWords, FILE_WORDS, gist, length, shortName, size } from '../format'
import { hush, prepare, type Ready, VoiceRecorder } from '../media'
import { asWritten, askedFor, byName, calledThen, direction, fileName, folded, hasWord, mentionedIn } from '../names'
import { answerOf, app, attempt, captionsOnTheirWay, filesGoOut, captionStays, changing, chats, draftOf, dropVoice, elsewhere, isGoingOut, halfChanged, handOver, inHand, keepAnswer, keepChange, keepDraft, keepVoice, namedIn, leftBehind, leftChoosing, deviceNow, putBack, rooms, say, sendVoice, unsentFiles, unsentVoices, useOne, usePart, useStore, openRoom, stillAnswers } from '../store'
import { CLOSED } from '../phase'
import { closedByApp, PHONE, pastedPicture, watchDrops, whenHidden } from '../system'
import type { Item, Person, RoomInfo, RoomSummary } from '../types'
import { Avatar, Button, composing, Confirm, Dialog, endOfWriting, IconButton, measured, onEnter, useQuiet } from './basics'
import { EmojiPicker } from './Emoji'

/** `quiet`: it was begun before and only came back, so nobody has just asked for the keyboard. */
export type Editing = { kind: 'reply' | 'edit'; item: Item; quiet?: boolean } | null

/** Its names, as long as it has any. */
const idsOf = ({ event, transaction }: Item) => [event, transaction].filter((id) => !!id) as string[]
const nameOfItem = ({ event, transaction }: Item) => event ?? transaction ?? ''
/** One message. It gets the name that the server gives it while somebody changes it, and until then has one of its own. */
const isSame = (one: Item, other: Item) => (!!one.event && one.event === other.event) || (!!one.transaction && one.transaction === other.transaction)

/** The text boxes on the screen, by chat. What the engine refuses later goes back into the one of its chat, also
 *  when that chat was closed and opened again meanwhile. */
type Refused = { words: string; number: number; named: Map<string, string>; editing: Editing; lost: boolean }
const boxes = new Map<string, { current: (refused: Refused) => void }>()
const takers = new Map<string, { current: (files: File[]) => void }>()
/** Chosen in the system's window after the text box had gone. */
function lateFiles(room: RoomSummary, files: File[]) {
  const there = takers.get(room.id)
  if (there) return there.current(files)
  if (!files.length || CLOSED.includes(app.get().phase)) return
  if (rooms.get()?.find((one) => one.id === room.id)?.over) return say(`${files.length === 1 ? 'The file you chose isn’t' : 'The files you chose aren’t'} sent, because nothing can be sent to ${room.name} any more.`, 'error')
  const waiting = unsentFiles.get(room.id)
  const all = [...(waiting?.files ?? []), ...files]
  unsentFiles.set(room.id, { caption: '', original: false, ...waiting, files: all.slice(0, MOST_FILES) })
  if (all.length > MOST_FILES) return say(tooMany(all.length - MOST_FILES), 'error')
  say(`${files.length === 1 ? 'The file you chose waits' : 'The files you chose wait'} in ${room.name}.`)
}
/** What the engine refused when its text box had gone. */
function waitWith(room: RoomSummary, files: File[], { caption, ...more }: { caption: string; original: boolean; reply_to?: string | null }) {
  const waiting = unsentFiles.get(room.id)
  const there = takers.get(room.id)
  const words = [caption, waiting?.caption ?? ''].filter((one) => one.trim()).join('\n')
  // The window for them is made anew from that.
  if (!there || !waiting) unsentFiles.set(room.id, { ...more, ...waiting, files: [...files, ...(waiting?.files ?? [])].slice(0, MOST_FILES), caption: words })
  else captionStays(room.id, caption)
  if (there) there.current(files)
  say(`${files.length === 1 ? `“${fileName(files[0].name)}” wasn’t sent. It waits` : `${files.length} files weren’t sent. They wait`} in ${room.name}.`, 'error')
}
let written = 0
/** The text box that had the keyboard when it went away. */
let wroteIn = { room: '', at: -Infinity }

const CHANGE_WAITS = 'Your change isn’t saved yet. It waits there until you choose “Edit” again.'
const CHANGED_ELSEWHERE = 'You changed this message on another device meanwhile. Look at it there above. If you save again, your words here replace it.'

export function Composer({ room, info, editing, asItIs, cut, onEditing, nameOf, called }: { room: RoomSummary; /** When the message that somebody was changing went away. */ cut: number; info: RoomInfo | null; editing: Editing; asItIs?: Item; onEditing: (editing: Editing) => void; nameOf: (user: string) => string; called: (user: string, name?: string | null) => string }) {
  const me = useStore(app).user_id
  const [text, setText] = useState(() => draftOf(room.id))
  const [files, setFiles] = useState<File[]>(() => unsentFiles.get(room.id)?.files ?? [])
  const [came, setCame] = useState<{ words: string; reply_to?: string | null } | null>(null)
  const covered = usePart(call, (now) => now?.small === false)
  const waiting = useRef(files)
  waiting.current = files
  const [emoji, setEmoji] = useState(false)
  const [voice, setVoice] = useState<VoiceRecorder | null>(null)
  const unsent = useOne(unsentVoices, room.id)?.[0] ?? null
  const [asking, setAsking] = useState<{ word: string; start: number } | null>(null)
  const [choice, setChoice] = useState(0)
  /** People who came after the message that is being changed, and what happens once that's settled. */
  const [newcomers, setNewcomers] = useState<{ people: string[]; at: number; keep: () => void; done: (yes: boolean) => Promise<void> } | null>(null)
  const [quiet] = useQuiet(newcomers && String(newcomers.at))
  /** They have answered, and the engine is at it. */
  const decided = useRef(false)
  // The writer left the chat before they could be asked. Without a word they would believe that it went out.
  const notSent = (people: string[]) => say(`The change wasn’t sent: ${people.length === 1 ? `${nameOf(people[0])} joined` : `${people.length} people joined`} after that message. Edit it again to decide.`, 'error')
  const unasked = useRef<() => void>(undefined)
  unasked.current = newcomers ? () => {
    if (decided.current) return
    newcomers.keep()
    // That names somebody, and the lock screen shows it to everyone. It's said after the lock, without a name.
    if (!CLOSED.includes(app.get().phase)) notSent(newcomers.people)
  } : undefined
  useEffect(() => () => unasked.current?.(), [])
  /** Whom the person picked from the list, and as whom. */
  const mentions = useRef<Map<string, string>>(undefined as never)
  const guessed = useRef(new Set<string>())
  mentions.current ??= namedIn(room.id)
  const box = useRef<HTMLTextAreaElement>(null)
  const picker = useRef<HTMLInputElement>(null)
  const typed = useRef(0)
  /** While the list of who is here is asked for, for what is written meanwhile. */
  /** Whether a name was picked from the list since somebody began to change a message. */
  const pickedAnew = useRef(false)
  const listComes = useRef<Promise<Person[]> | null>(null)
  /** The system's window for choosing files is open, as far as one can tell. A press on the page says that it isn't. */
  const choosing = useRef(false)
  const chooser = useRef<HTMLInputElement>(null)
  useEffect(() => {
    const over = () => { choosing.current = false }
    addEventListener('pointerdown', over, true)
    return () => {
      removeEventListener('pointerdown', over, true)
      if (!choosing.current) return
      if (CLOSED.includes(app.get().phase)) return leftChoosing()
      // The text box went while the system's window stood there: a warning took its place, or another chat.
      chooser.current?.addEventListener('change', () => lateFiles(room, [...(chooser.current?.files ?? [])]), { once: true })
    }
  }, [])
  /** The message that somebody was changing went away under their fingers. What they type on isn't a new message until they stop for a moment. */
  const cutOff = useRef({ cut, last: 0 })
  const goesOn = () => {
    const now = Date.now()
    const { cut: known, last } = cutOff.current
    if (known === cut) return false
    if (now - Math.max(cut, last) > 1200) return (cutOff.current = { cut, last: 0 }), false
    cutOff.current.last = now
    return true
  }
  /** What was half written when a message was picked to be changed. */
  const kept = useRef('')
  /** What that answered, and whom it named. */
  const keptReply = useRef<Editing>(null)
  const keptMentions = useRef(new Map<string, string>())
  const before = useRef<Editing>(null)
  /** The same message as it stood in the chat last, also when another one has been picked since. */
  const shown = useRef<Item>(undefined)
  /** What someone made of a message, when the change didn't go through. */
  // The microphone goes off with the view: another chat, the lock, a warning in its place. Except
  // for the lock, what was said stays.
  const recording = useRef<VoiceRecorder | null>(null)
  const answered = useRef<string | null>(null)
  answered.current = editing?.kind === 'reply' ? editing.item.event : null
  const gone = useRef(false)
  useEffect(() => {
    gone.current = false
    return () => {
      gone.current = true
      if (recording.current) void keepVoice(room.id, recording.current, answered.current)
    }
  }, [])
  /** A voice message that wasn't sent stands above the box, and not in its place. */
  const beside = useRef(false)
  const starting = useRef(false)
  /** How often the app's window was closed while the app went on. */
  const left = useRef(0)
  async function record() {
    if (Date.now() - cut < 1000) return
    // A headset can take a moment. Whoever presses again meanwhile would get a second one that never ends.
    if (starting.current) return
    starting.current = true
    hush()
    const before = inCall(), was = left.current
    const voice = await attempt(VoiceRecorder.start(() => {}))
    // Android's own question for the microphone covers the app, and the page comes back a moment after the answer.
    const hidden = () => PHONE && document.visibilityState === 'hidden'
    for (let waited = 0; voice && hidden() && waited < 15; waited++) await new Promise((then) => setTimeout(then, 100))
    starting.current = false
    if (gone.current || (inCall() && !before)) return void voice?.cancel()
    // They left before the microphone was ready. It would listen to nobody, or to what isn't for anybody.
    if (voice && (hidden() || was !== left.current)) {
      say('The microphone was ready only after you had left Nacre, so nothing is recorded. Try again.')
      return void voice.cancel()
    }
    recording.current = voice ?? null
    setVoice(voice ?? null)
  }
  // Whoever goes into a call speaks to the people there. What they said until then waits here.
  const speaks = usePart(call, (now) => now !== null)
  const busy = Boolean(voice) || files.length > 0
  useEffect(() => {
    if (!busy) return
    const here = {}
    inHand.add(here)
    return () => void inHand.delete(here)
  }, [busy])
  const changes = editing?.kind === 'edit' && Boolean(text.trim()) && text !== editing.item.text
  useEffect(() => {
    if (!changes) return
    const here = {}
    changing.add(here)
    return () => void changing.delete(here)
  }, [changes])
  const waits = (leaves = false) => {
    if (leaves) left.current++
    const voice = recording.current
    if (!voice) return
    recording.current = null
    setVoice(null)
    void keepVoice(room.id, voice, answered.current)
  }
  useEffect(() => { if (speaks) waits() }, [speaks])
  // Android gives an app that isn't in front only silence. The rest of the message would be empty. An iPhone lets it
  // listen on, for calls, and somebody who reads their mail meanwhile doesn't expect that.
  // On a Mac the app goes on when its window is closed, and nobody would see that it still listens.
  useEffect(() => whenHidden(() => waits(true)), [])
  useEffect(() => {
    if (!PHONE) return
    const look = () => { if (document.visibilityState === 'hidden') waits() }
    document.addEventListener('visibilitychange', look)
    return () => document.removeEventListener('visibilitychange', look)
  }, [])

  // To see whether the box can be lower, it has to start again from one line. That moves the whole
  // chat above twice, which a slow phone feels at every letter. So only when it can be.
  const [wide, setWide] = useState(0)
  const sized = useRef<{ field: HTMLTextAreaElement | null; text: string; width: number }>({ field: null, text: '', width: 0 })
  useLayoutEffect(() => {
    const field = box.current
    const was = sized.current
    sized.current = { field, text, width: field?.clientWidth ?? 0 }
    if (!field) return
    const { lineHeight, paddingTop, paddingBottom } = getComputedStyle(field)
    const isOneLine = field.clientHeight < parseFloat(lineHeight) * 1.5 + parseFloat(paddingTop) + parseFloat(paddingBottom)
    const canBeLower = field !== was.field || field.clientWidth !== was.width || !(text.startsWith(was.text) || isOneLine)
    if (canBeLower) field.style.height = 'auto'
    const height = `${Math.min(field.scrollHeight, 180)}px`
    if (field.style.height !== height) field.style.height = height
  }, [text, voice, wide])
  // Turned by hand, or with the details beside it, the same words need more lines or fewer.
  useEffect(() => {
    const field = box.current
    if (!field) return
    const looks = new ResizeObserver(() => setWide(field.clientWidth))
    looks.observe(field)
    return () => looks.disconnect()
  }, [voice])

  /** What messages said here before a change and after it, so that nobody takes that for another device’s. */
  const ownWords = useRef(new Map<string, Set<string>>())
  /** Changes that the message doesn’t show yet. */
  const goingOut = useRef(new Map<string, string>())
  const savedAt = useRef(-Infinity)
  const isOwn = (item: Item, words: string) => idsOf(item).some((id) => ownWords.current.get(id)?.has(words))

  // One of the lines that stand in the place of the box can come and go within a moment, while somebody writes.
  // What they type after that would go nowhere.
  const hadBox = useRef<HTMLTextAreaElement | null>(null)
  useLayoutEffect(() => {
    // It also goes and comes back for a voice message.
    const field = box.current
    if (field === hadBox.current) return
    hadBox.current = field
    if (wroteIn.room === room.id && performance.now() - wroteIn.at < 5000 && document.activeElement === document.body) field?.focus()
    // Whoever opens a chat wants to write. But it can load slowly, and somebody with the keyboard is in its details by then.
    if (!matchMedia('(pointer: coarse)').matches && !document.activeElement?.closest('.conversation, .details, .search, dialog, .menu')) field?.focus()
    // By itself the cursor stands in front of a draft, and what somebody types on would go there.
    if (field && document.activeElement === field) field.setSelectionRange(field.value.length, field.value.length)
  })
  useLayoutEffect(() => () => {
    // Not for somebody who leaves the chat and comes back.
    if (openRoom.get() === room.id && box.current && document.activeElement === box.current) wroteIn = { room: room.id, at: performance.now() }
  }, [room.id])

  // While a message is being changed its text is in the box. What was there before comes back
  // afterwards, whichever way that ends: saved, stopped, or by picking “Reply”.
  useLayoutEffect(() => {
    const was = before.current
    // This device’s last change of it is still on its way, and the message shows the older words yet.
    const words = editing?.kind === 'edit' ? idsOf(editing.item).map((id) => goingOut.current.get(id)).find((one) => one !== undefined) : undefined
    if (words !== undefined && editing && words !== editing.item.text) return onEditing({ ...editing, item: { ...editing.item, text: words } })
    before.current = editing
    // Another message was picked before this change was saved.
    const again = editing?.kind === 'edit' && was?.kind === 'edit' && isSame(editing.item, was.item)
    if (editing && was?.kind === 'edit' && !again && text.trim() && text !== was.item.text) {
      // The server can have it since, and then it has another name.
      keepChange(nameOfItem(shown.current && isSame(shown.current, was.item) ? shown.current : was.item), room.id, text, was.item.text ?? '', mentions.current)
      say(CHANGE_WAITS)
    }
    // “Edit” again, on the message that is being changed: what stands in the box goes on.
    const goesOnHere = again && text !== was!.item.text && !halfChanged.has(nameOfItem(editing.item))
    if (goesOnHere) {
      if (editing.item.text !== was!.item.text && editing.item.text !== text && !isOwn(editing.item, editing.item.text ?? '')) say(CHANGED_ELSEWHERE)
    } else if (editing?.kind === 'edit') {
      if (was?.kind !== 'edit') {
        kept.current = text
        keptReply.current = was && { ...was, quiet: true }
        // A notice stood in the box's place for a while, and this is another box. What is half written still answers something.
        const answers = !was && text.trim() && answerOf(room.id)
        if (answers) keptReply.current = { kind: 'reply', item: chats.get()[room.id]?.items.find((one) => one.event === answers) ?? { id: answers, event: answers, kind: 'text', text: '', sender: '' } as unknown as Item, quiet: true }
        keptMentions.current = mentions.current
      }
      // Whom it names already. With two people of one name, the words alone don't say it.
      guessed.current = new Set()
      const then = calledThen(editing.item.text ?? '', editing.item.mentions ?? [], (user) => [nameOf(user), shortName(user)], editing.item.reply?.sender, guessed.current)
      mentions.current = new Map(editing.item.mentions?.map((user) => [user, then.get(user) ?? nameOf(user)]))
      const ids = idsOf(editing.item)
      // It was changed since, on another device for example. Going on from the older words would undo that.
      const half = ids.map((id) => halfChanged.get(id)).find((one) => one?.room === room.id)
      const fits = half && [null, editing.item.text ?? ''].includes(half.from)
      if (half && !fits && half.text !== editing.item.text) say('This message was changed since then, so your unfinished change isn’t used.')
      setText(fits ? half.text : (editing.item.text ?? ''))
      if (fits && half.named) mentions.current = new Map(half.named)
      ids.forEach((id) => halfChanged.delete(id))
    } else if (was?.kind === 'edit') {
      setText(kept.current)
      mentions.current = keptMentions.current
      if (!editing && keptReply.current) onEditing(keptReply.current)
      keptReply.current = null
    }
    setAsking(null)
    pickedAnew.current = false
  }, [editing])
  useLayoutEffect(() => { if (editing && asItIs) shown.current = asItIs }, [editing, asItIs])
  // After the menu has given the focus back to where it was.
  useEffect(() => {
    if (editing && !editing.quiet) box.current?.focus()
  }, [editing])

  // A draft stays with its chat, encrypted on this device.
  const latest = useRef({ text, editing, asItIs, here: true })
  latest.current = { text, editing, asItIs, here: true }
  useEffect(() => {
    if (editing?.kind !== 'edit') keepDraft(room.id, text)
  }, [text, room.id, editing])
  useEffect(() => () => {
    latest.current.here = false
    const { editing, text, asItIs } = latest.current
    if (editing?.kind === 'edit' && text.trim() && text !== editing.item.text) {
      keepChange(nameOfItem(asItIs ?? editing.item), room.id, text, editing.item.text ?? '', mentions.current)
      const chat = rooms.get()?.find((one) => one.id === room.id)
      if (chat && (chat.over || chat.left)) {
        halfChanged.delete(nameOfItem(asItIs ?? editing.item))
        say('Your change isn’t sent, because nothing can be sent to this chat any more.', 'error')
      } else if (halfChanged.has(nameOfItem(asItIs ?? editing.item))) say(CHANGE_WAITS)
    }
    if (!(editing?.kind === 'edit' ? kept.current : text).trim()) namedIn(room.id).clear()
    keepDraft(room.id, latest.current.editing?.kind === 'edit' ? kept.current : latest.current.text, 0)
    if (typed.current) run('timeline.typing', { room: room.id, on: false }).catch(() => {})
  }, [room.id])

  // What the line above the text box says, also when the chat's setting changes at this moment.
  // What was known when the chat was open the last time isn't what the writer goes by: the engine takes what holds now.
  const disappearing = info && !info.old ? (info.disappearing ?? 0) : undefined
  // Whoever hasn't accepted yet reads it later, and hears of it then.
  const people = info?.people.filter((person) => !person.me) ?? []
  /** Somebody corrects a name in its middle: the rest of it stands behind the cursor. */
  const rest = asking ? /^[\p{L}\p{M}\p{N}]*/u.exec(text.slice(asking.start + asking.word.length + 1))![0] : ''
  const isWhole = (person: Person) => rest !== '' && hasWord(`${person.name ?? ''} ${shortName(person.user_id)}`, asking!.word + rest)
  const begins = (person: Person) => Number(folded(person.name ?? shortName(person.user_id)).startsWith(folded(asking!.word)))
  useEffect(() => void document.getElementById(`suggestion-${choice}`)?.scrollIntoView({ block: 'nearest' }), [choice])
  const suggestions = asking && !room.direct
    // Some people are called by their last name, or by the one in their address.
    ? people.filter((person) => hasWord(`${person.name ?? ''} ${shortName(person.user_id)}`, asking.word)).sort((a, b) => Number(isWhole(b)) - Number(isWhole(a)) || begins(b) - begins(a) || byName(a.name ?? shortName(a.user_id), b.name ?? shortName(b.user_id))).slice(0, 50)
    : []

  // Without the list too: a draft doesn't remember what was picked, and some people type faster.
  const mentionsOf = (words: string, picked = mentions.current, among = people) => room.direct ? [] : mentionedIn(
    words,
    [...picked].map(([user, name]) => ({ user, names: [name] })),
    among.map(({ user_id: user, name }) => ({ user, names: [name ?? '', shortName(user)] })),
  )
  const here = useRef({ info, people })
  here.current = { info, people }
  /** On a new device the list of who is here can come later than the first words, and then they'd name nobody. */
  const whoComes = (words: string): Promise<Person[]> | null => {
    const { info, people } = here.current
    if (room.direct || (info && info.complete !== false) || !/[@＠][\p{L}\p{N}]/u.test(words)) return null
    const list = run<RoomInfo>('rooms.info', { room: room.id }).then((now) => now.people.filter((person) => !person.me), () => people)
    return Promise.race([list, new Promise<Person[]>((done) => setTimeout(done, 4000, people))])
  }
  const mentionsSoon = async (words: string) => {
    const picked = new Map(mentions.current)
    // Two who have other names since: once one of those is taken out, nobody knows who of them is left.
    const guesses = [...guessed.current]
    if (guesses.some((user) => picked.has(user) && !words.includes(`@${picked.get(user)}`))) guesses.forEach((user) => picked.delete(user))
    return mentionsOf(words, picked, await whoComes(words) ?? here.current.people)
  }

  function write(value: string, caret: number) {
    setText(value)
    const word = askedFor(value.slice(0, caret))
    setAsking(word === undefined ? null : { word, start: caret - word.length - 1 })
    setChoice(0)
    if (Math.abs(Date.now() - typed.current) > 3000 && value) {
      typed.current = Date.now()
      run('timeline.typing', { room: room.id, on: true }).catch(() => {})
    }
  }

  function mention(index: number) {
    const person = suggestions[index]
    const name = person.name ?? shortName(person.user_id)
    // Picked by mistake, and taken out again: of two people with the same name, only the last one is meant.
    for (const [user, other] of mentions.current) if (other === name && !text.slice(0, asking!.start).includes(`@${name}`) && !text.slice(asking!.start + 1).includes(`@${name}`)) mentions.current.delete(user)
    mentions.current.set(person.user_id, name)
    pickedAnew.current = true
    const from = asking!.start, end = from + asking!.word.length + 1
    const to = isWhole(person) ? end + rest.length : end
    if (!(box.current?.value === text && typeIn(box.current, `@${name} `, from, to))) put(`${text.slice(0, from)}@${name} `, text.slice(to))
    setAsking(null)
  }

  async function send() {
    // “Save” was pressed in the moment when the message went away. What stands in the box by then is something else.
    if (editing?.kind !== 'edit' && Date.now() - cut < 1000) return
    const words = asWritten(text)
    if (!words) return void (editing?.kind === 'edit' && say('A message can’t be empty. You can delete it instead.', 'error'))
    setAsking(null)
    if (typed.current) run('timeline.typing', { room: room.id, on: false }).catch(() => {})
    typed.current = 0
    endOfWriting()
    // The button that was pressed has the keyboard now, and the next space would start a recording.
    if (!matchMedia('(pointer: coarse)').matches) box.current?.focus()
    if (editing?.kind === 'edit') {
      const { event, transaction } = editing.item
      // Another device of this person's changed it while these words were written. Saved without a
      // word, they would undo that.
      const since = asItIs?.text
      if (since !== undefined && ![editing.item.text, words].includes(since) && words !== editing.item.text && !isOwn(asItIs!, since)) {
        keepChange(nameOfItem(asItIs!), room.id, words, since, mentions.current)
        say(CHANGED_ELSEWHERE)
        return onEditing({ kind: 'edit', item: asItIs! })
      }
      savedAt.current = performance.now()
      onEditing(null)
      const named = mentionsSoon(words)
      // Of two with one name they can have picked the other one now. The words are the same.
      const others = pickedAnew.current && mentionsOf(words).some((user) => !editing.item.mentions?.includes(user))
      if (words === editing.item.text && !others) return
      const ids = new Set([...idsOf(editing.item), ...(asItIs ? idsOf(asItIs) : [])])
      for (const id of ids) {
        ownWords.current.set(id, new Set([...(ownWords.current.get(id) ?? []), editing.item.text ?? '', words]))
        goingOut.current.set(id, words)
      }
      const isThere = () => ids.forEach((id) => goingOut.current.get(id) === words && goingOut.current.delete(id))
      // After a break only the newest messages are loaded, and this one can be further up. The engine knows it.
      const names = mentions.current
      const kept = (from: string) => keepChange(nameOfItem(asItIs ?? editing.item), room.id, words, from, names)
      // Every answer names the person it answers. One that still waits is written anew, and would lose that.
      const answered = [editing.item.reply?.sender].filter((user) => !event && user && user !== me && editing.item.mentions?.includes(user)) as string[]
      // In a group whose people aren't here yet the names can take seconds, and closing the app asks about it from the start.
      const ready = (async () => ({ room: room.id, event, transaction, text: words, mentions: [...new Set([...await named, ...answered])], ...(!asItIs && { began: editing.item.text }) }))()
      const goes = isGoingOut(ready.then((change) => run<{ newcomers?: string[]; changed?: string } | null>('timeline.edit', change)))
      // The lock can come first. Then it's said that a change was lost.
      kept(editing.item.text ?? '')
      const mine = halfChanged.get(nameOfItem(asItIs ?? editing.item))
      const change = await ready
      // Meanwhile they can have begun anew, and gone away again.
      if (mine && halfChanged.get(nameOfItem(asItIs ?? editing.item)) === mine) halfChanged.delete(nameOfItem(asItIs ?? editing.item))
      const answer = await attempt(goes.then((answer) => answer ?? {}))
      // It shows a moment after that. If it didn’t go, the older words are right.
      if (answer && answer.changed === undefined && !answer.newcomers?.length) setTimeout(isThere, 2000)
      else isThere()
      if (answer?.changed !== undefined) {
        kept(answer.changed)
        say(CHANGED_ELSEWHERE)
        if (latest.current.here && !latest.current.editing && !latest.current.text) onEditing({ kind: 'edit', item: { ...editing.item, text: answer.changed } })
        return
      }
      if (answer?.newcomers?.length) {
        const { newcomers } = answer
        // The words wait for the next “Edit”.
        const keep = () => kept(editing.item.text ?? '')
        const missed = (people: string[]) => {
          keep()
          notSent(people)
        }
        if (!latest.current.here) return missed(newcomers)
        const ask = (people: string[]): void => setNewcomers({ people, at: Date.now(), keep, done: async (yes): Promise<void> => {
          decided.current = true
          // A call or a notification took the question away. Nobody has answered it.
          const byApp = closedByApp()
          const answer = yes ? await attempt(run<{ newcomers?: string[] } | null>('timeline.edit', { ...change, also_to: people }).then((answer) => answer ?? {})) : undefined
          // Someone else came while the question stood there.
          if (answer?.newcomers?.length) {
            decided.current = false
            return latest.current.here ? ask(answer.newcomers) : missed(answer.newcomers)
          }
          if (!answer) keep()
          if (byApp) notSent(people)
          decided.current = false
          setNewcomers(null)
        } })
        // Another change still waits for its answer. There's room for one question.
        unasked.current?.()
        return ask(newcomers)
      }
      if (answer) return
      // Whoever writes something else by now keeps the box. The words wait for the next “Edit”.
      kept(editing.item.text ?? '')
      if (latest.current.here && !latest.current.editing && !latest.current.text) onEditing({ ...editing })
      return
    }
    // The second of two quick presses on “Save”. What came back into the box isn’t finished.
    if (performance.now() - savedAt.current < 700 && text === kept.current) return
    const list = whoComes(words)
    if (list) {
      const comes = Promise.resolve(listComes.current).then(() => list)
      listComes.current = comes
      void comes.then(() => { if (listComes.current === comes) listComes.current = null })
    }
    const comes = listComes.current
    const mentioned = mentionsOf(words)
    const reply_to = editing?.item.event
    const picked = new Map(mentions.current)
    const number = ++written
    setText('')
    latest.current.text = ''
    onEditing(null)
    mentions.current.clear()
    let lost = false
    const send = async () => run('timeline.send', { room: room.id, text: words, reply_to, mentions: comes ? mentionsOf(words, picked, await comes) : mentioned, disappearing })
    const sent = await handOver(room.id, words, () => attempt(send().then(() => true, (error) => {
      // An answer from long ago, and what it answers is neither here nor on the server any more.
      lost = !!editing && !editing.item.sender && code(error) === 'not_found'
      throw lost ? new Error('What this answers isn’t here any more. Your words are back in the box, without it.') : elsewhere(room.id, 'Your message', error)
    })))
    if (sent) return
    const there = boxes.get(room.id)
    if (there) return there.current({ words, number, named: picked, editing, lost })
    if (editing?.item.event && !lost && !draftOf(room.id).trim()) keepAnswer(room.id, editing.item.event)
    keepDraft(room.id, putBack(room.id, { number, words }, draftOf(room.id)), 0)
  }

  /** It goes back into the box, before what was typed since. Of several, the first one stays on top. */
  const refused = useRef((_: Refused) => {})
  refused.current = ({ words, number, named, editing, lost }) => {
    const whose = latest.current.editing?.kind === 'edit' ? keptMentions : mentions
    named.forEach((name, user) => whose.current.set(user, name))
    const before = (now: string) => putBack(room.id, { number, words }, now)
    const { editing: doing, text: now } = latest.current
    // A message that is being changed has the box now.
    if (doing?.kind === 'edit') {
      if (editing && !lost && !keptReply.current && !kept.current) keptReply.current = editing
      kept.current = before(kept.current)
    } else {
      setText((latest.current.text = before(now)))
      // The account can close before the box shows it.
      keepDraft(room.id, latest.current.text)
      // It was an answer, and still is one.
      if (editing && !lost && !doing && !now) onEditing(editing)
    }
  }
  useEffect(() => {
    boxes.set(room.id, refused)
    return () => { if (boxes.get(room.id) === refused) boxes.delete(room.id) }
  }, [room.id])

  /** Someone goes on writing between the two, and can be quicker than the next picture on the screen. */
  function put(before: string, after: string) {
    flushSync(() => setText(before + after))
    box.current?.focus()
    box.current?.setSelectionRange(before.length, before.length)
  }

  /** The way the keyboard would, so that it can be undone. What the page puts into the box by itself makes
   *  the browser forget everything that was typed before. */
  function typeIn(field: HTMLTextAreaElement, piece: string, from: number, to: number) {
    field.focus()
    field.setSelectionRange(from, to)
    const wanted = field.value.slice(0, from) + piece + field.value.slice(to)
    return document.execCommand('insertText', false, piece) && field.value === wanted
  }

  /** Where the last emoji went, while the box has no cursor. */
  const spot = useRef({ text, at: text.length })
  /** Puts something where the cursor is. */
  function insert(piece: string) {
    setAsking(null)
    const field = box.current
    if (!field) return setText((now) => now + piece)
    // On glass the box would bring up the keyboard, and the next tap would land on that.
    if (document.activeElement !== field && matchMedia('(pointer: coarse)').matches) {
      const at = spot.current.text === text ? spot.current.at : field.selectionEnd
      const now = text.slice(0, at) + piece + text.slice(at)
      spot.current = { text: now, at: at + piece.length }
      write(now, at)
      return setAsking(null)
    }
    if (field.value === text && typeIn(field, piece, field.selectionStart, field.selectionEnd)) return
    put(text.slice(0, field.selectionStart) + piece, text.slice(field.selectionEnd))
  }
  const inserts = useRef(insert)
  inserts.current = insert

  function onKeyDown(event: KeyboardEvent) {
    if (goesOn() && event.key === 'Enter') return event.preventDefault()
    if (composing(event)) return
    // Whoever has moved the cursor away from the “@” means the text, and not the list.
    const caret = box.current?.selectionStart
    if (asking && caret !== asking.start + 1 + asking.word.length) setAsking(null)
    else if (suggestions.length) {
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
    // It closes one thing at a time.
    if (event.key === 'Escape' && emoji) return setEmoji(false)
    if (event.key === 'Escape' && editing) {
      // The same key closes the emojis and the names, and one press too many would throw the new words away. “Stop” does.
      if (editing.kind === 'edit' && text.trim() && text !== editing.item.text) {
        keepChange(nameOfItem(asItIs ?? editing.item), room.id, text, editing.item.text ?? '', mentions.current)
        say(CHANGE_WAITS)
      }
      onEditing(null)
    }
    // On a phone, Enter makes a new line and the button sends.
    if (event.key === 'Enter' && !event.shiftKey && !matchMedia('(pointer: coarse)').matches) {
      event.preventDefault()
      // Held down it would send what comes into the box after that.
      if (!event.repeat) void send()
    }
  }

  /** `more`: so many that nobody even read. */
  const add = (list: FileList | File[] | null | undefined, more = 0) => {
    if (!list?.length) return
    // Whoever drags a second photo into the window wants to send both.
    const all = [...waiting.current, ...list]
    // Those that can't be read aren't among them, and don't make room for others.
    const over = Math.max(0, all.length - MOST_FILES) + more
    if (over) say(tooMany(over), 'error')
    setFiles((waiting.current = all.slice(0, MOST_FILES)))
  }
  const taker = useRef((_: File[]) => {})
  taker.current = add
  useEffect(() => {
    takers.set(room.id, taker)
    return () => { if (takers.get(room.id) === taker) takers.delete(room.id) }
  }, [room.id])
  const onPaste = (event: ClipboardEvent) => {
    const { files } = event.clipboardData
    // Tables and documents bring a picture of themselves along with their words. A file that was
    // copied brings its name.
    const lines = event.clipboardData.getData('text/plain').split(/\r?\n|\r/).filter((line) => line.trim())
    // Nothing at all: on Linux that can be a picture.
    if (!files.length && !lines.length) return void pastedPicture().then((picture) => { if (picture && !gone.current) taker.current([picture]) })
    if (!files.length || !lines.every((line) => line.startsWith('file:') || [...files].some(({ name }) => line.endsWith(name)))) return
    event.preventDefault()
    add(files)
  }
  useEffect(() => {
    const view = document.querySelector('.conversation')!
    // Words that someone drags into the box go there by themselves.
    const words = (event: Event) => (event.target === box.current || (event.target as Element).matches?.('.dialog textarea')) && !(event as DragEvent).dataTransfer?.types.includes('Files')
    const over = (event: Event) => { if (!words(event)) event.preventDefault() }
    const drop = (event: Event) => {
      if (words(event)) return
      event.preventDefault()
      add((event as DragEvent).dataTransfer?.files)
    }
    view.addEventListener('dragover', over)
    view.addEventListener('drop', drop)
    const stop = watchDrops((files, unread, more, links) => {
      // Reading them takes a while, and another chat can be open by then.
      if (files.length && gone.current) lateFiles(room, files)
      else if (files.length) add(files, more)
      if (links.length) inserts.current(links.join(' '))
      if (unread) say(`${unread === 1 ? 'One file' : `${unread} files`} can’t be read, or ${unread === 1 ? 'is' : 'are'} too large to send.`, 'error')
    })
    return () => {
      stop()
      view.removeEventListener('dragover', over)
      view.removeEventListener('drop', drop)
    }
  }, [])

  async function sendSound(ready: Ready & { reply_to?: string | null }, alone = true) {
    // Someone can pick a message to change while they speak. That waits until the voice message is gone.
    // What stands beside it in the box can be an answer to something else, and goes on being one.
    const answered = editing?.kind === 'reply' && (alone || editing.item.event === ready.reply_to) ? editing : null
    if (answered) onEditing(null)
    const sent = await sendVoice(room.id, ready, { reply_to: answered?.item.event, disappearing })
    if (!latest.current.here) return
    if (!sent && answered && !latest.current.editing) onEditing(answered)
  }
  // Over everything in here: a photo can be dropped on the chat while someone speaks. A call covers it.
  const chosen = files.length > 0 && !covered && (
    <SendFiles files={files} onPaste={onPaste} mentionsOf={mentionsSoon} onLeft={setFiles} onBack={(back, words, reply_to, original) => {
        // Another window stands there by now, and it may be sending what is in it.
        if (waiting.current.length) setCame({ words, reply_to })
        else unsentFiles.set(room.id, { files: back, caption: words, original, reply_to })
        setFiles((there) => [...back, ...there])
      }} onCame={() => setCame(null)} came={came} stands={() => latest.current.here} room={room} disappearing={disappearing} replyTo={editing?.kind === 'reply' ? editing.item.event : null} onClose={(sent) => { unsentFiles.delete(room.id); setFiles([]); if (sent && editing?.kind === 'reply') onEditing(null) }} />
  )
  const question = newcomers && quiet && (
    <Confirm key={newcomers.at} sudden title={newcomers.people.length === 1 ? `Send it to ${nameOf(newcomers.people[0])} too?` : `Send it to ${newcomers.people.length} more people?`} action="Send" onDone={newcomers.done}>
      <p>A changed message goes out with all its words. {newcomers.people.length === 1 ? 'This person' : 'These people'} joined after you wrote it, and may not have it: {newcomers.people.slice(0, 30).map((user) => `${nameOf(user)} (${user})`).join(', ')}{newcomers.people.length > 30 ? ` and ${newcomers.people.length - 30} more` : ''}.</p>
    </Confirm>
  )
  if (voice) {
    return <><Recording voice={voice} onStop={() => (recording.current = null)} onEnd={(ready, thrown) => {
      setVoice(null)
      if (ready) void sendSound(ready)
      // Too short, or no sound: they try again, and it still answers the same message.
      else if (thrown && editing?.kind === 'reply') onEditing(null)
    }} />{chosen}{question}</>
  }
  // Its writer can have corrected it meanwhile. The answer quotes what it says now.
  const its = editing?.kind === 'reply' ? (asItIs ?? editing.item) : editing?.item
  const about = editing && its && (
    <div className="editing" id="written-about">
      <span>
        <b>{editing.kind === 'edit' ? 'Edit message' : `Reply to ${!editing.item.sender ? 'an earlier message' : editing.item.own ? 'yourself' : called(editing.item.sender, editing.item.name)}`}</b>
        {editing.item.sender && <small dir={direction(its.text)}>{gist(its, me)}</small>}
      </span>
      <IconButton icon={X} label="Stop" size={17} onClick={() => {
        // The voice message that waits below it isn't an answer any more either.
        if (unsent && editing.kind === 'reply' && !beside.current) unsent.reply_to = null
        onEditing(null)
        if (!matchMedia('(pointer: coarse)').matches) box.current?.focus()
      }} />
    </div>
  )
  // Whoever spoke for three minutes doesn't want to say it all again.
  const notSentYet = unsent && editing?.kind !== 'edit' && (
    <div className="composer-line recording" role="status">
      <IconButton icon={Trash2} label="Throw away" onClick={() => {
        dropVoice(room.id, unsent)
        if (editing?.kind === 'reply' && editing.item.event === unsent.reply_to) onEditing(null)
      }} />
      <span className="recording-time">{length(unsent.duration ?? 0)}</span>
      <span className="recording-words">Not sent</span>
      <IconButton icon={ArrowUp} label="Send voice message" look="send" onClick={() => sendSound(unsent, !beside.current)} />
    </div>
  )
  // It can come back while somebody writes already. The box doesn't go away under their fingers.
  if (!unsent) beside.current = false
  else if (text.trim()) beside.current = true
  if (notSentYet && !beside.current) {
    return <>
      <footer className="composer" ref={measured}>
        {/* The voice message answers it, or what is written after that one is thrown away. */}
        {about}
        {notSentYet}
      </footer>{chosen}{question}
    </>
  }
  return <>
    <footer className="composer" ref={measured}>
      {suggestions.length > 0 && (
        <ul id="suggestions" className="suggestions" role="listbox" aria-label="Mention someone">
          {suggestions.map((person, index) => (
            <li key={person.user_id} id={`suggestion-${index}`} role="option" aria-selected={index === choice}>
              <button type="button" onMouseDown={(event) => { event.preventDefault(); mention(index) }}>
                <Avatar name={person.name ?? person.user_id} seed={person.user_id} url={person.avatar} size={26} /> {called(person.user_id, person.name)}
              </button>
            </li>
          ))}
        </ul>
      )}
      {about}
      <span className="unseen" role="status">{suggestions.length > 0 && `${suggestions.length === 1 ? '1 person' : `${suggestions.length} people`} to mention, ${called(suggestions[choice]?.user_id ?? '', suggestions[choice]?.name)} is chosen. Enter puts the name in.`}</span>
      {(() => {
        const old = editing?.kind === 'edit' ? editing.item : null
        // A change goes with the message, whatever the chat says by now.
        const words = old?.expires_at ? 'This message still disappears when it would have before' : !info?.disappearing ? null : old ? 'This message keeps the time that it was written with, and stays if it had none' : `Messages disappear after ${disappearWords(info.disappearing)}`
        return words && <p className="disappears" id="written-until"><Hourglass size={12} aria-hidden /> {words}</p>
      })()}
      {notSentYet}
      <div className="composer-line">
        <IconButton icon={Paperclip} label="Attach files" onClick={() => {
          choosing.current = true
          chooser.current = picker.current
          const input = picker.current!
          // A voice message can take the place of the text box meanwhile, and then the page doesn't hear what was chosen.
          input.onchange = () => {
            if (input.isConnected || gone.current) return
            choosing.current = false
            add([...(input.files ?? [])])
          }
          picker.current?.addEventListener('cancel', () => { choosing.current = false }, { once: true })
          picker.current?.click()
        }} disabled={editing?.kind === 'edit'} />
        <input ref={picker} type="file" multiple hidden data-testid="files" onChange={(event) => { choosing.current = false; add(event.target.files); event.target.value = '' }} />
        <div className="composer-field">
          <textarea
            dir="auto"
            ref={box}
            rows={1}
            value={text}
            placeholder="Message"
            aria-label="Message"
            aria-describedby="written-about written-until"
            onChange={(event) => write(event.target.value, event.target.selectionStart)}
            onKeyDown={onKeyDown}
            onPaste={onPaste}
            aria-autocomplete={room.direct ? undefined : 'list'}
            aria-controls={suggestions.length ? 'suggestions' : undefined}
            aria-activedescendant={suggestions.length ? `suggestion-${choice}` : undefined}
            onFocus={() => { spot.current = { text: '', at: 0 } }}
            // The names go with the cursor. Another window in front takes nothing away.
            onBlur={() => document.hasFocus() && setAsking(null)}
            onSelect={({ currentTarget: { value, selectionStart: at } }) => asking && value === text && (at <= asking.start || at > asking.start + 1 + asking.word.length) && setAsking(null)}
          />
          <IconButton icon={Smile} label="Emoji" onClick={() => setEmoji(!emoji)} aria-expanded={emoji} />
        </div>
        {text.trim() || editing?.kind === 'edit' ? (
          <IconButton key="send" icon={editing?.kind === 'edit' ? Check : ArrowUp} label={editing?.kind === 'edit' ? 'Save' : 'Send'} look="send" onClick={send} onMouseDown={(event) => event.preventDefault()} />
        ) : (
          <IconButton key="speak" icon={Mic} label="Record a voice message" look="send soft" onClick={record} />
        )}
      </div>
      {emoji && <EmojiPicker onClose={() => setEmoji(false)} onPick={insert} />}
    </footer>{chosen}{question}
  </>
}

/** `onStop`: sent or thrown away. The sound may take a moment to be ready after that. */
function Recording({ voice, onStop, onEnd }: { voice: VoiceRecorder; onStop: () => void; onEnd: (ready: Ready | null, thrown: boolean) => void }) {
  const [, tick] = useState(0)
  useEffect(() => {
    const timer = setInterval(() => tick((n) => n + 1), 200)
    return () => clearInterval(timer)
  }, [])
  const elapsed = voice.elapsed()
  // The button that was pressed went with the text box. Not on one of these, or the next space would send it.
  const line = useRef<HTMLDivElement>(null)
  useEffect(() => { if (document.activeElement === document.body || !document.activeElement) line.current?.focus({ preventScroll: true }) }, [])
  // Two quick taps are one.
  const ending = useRef(false)
  const end = (work: () => Promise<Ready | null>, thrown = false) => async () => {
    if (ending.current) return
    ending.current = true
    onStop()
    onEnd((await attempt(work())) ?? null, thrown)
  }
  // Pulled out, or taken away. What was said until then can still go.
  const gone = voice.stopped() && !ending.current
  return (
    <footer className="composer" ref={measured}>
      <div className="composer-line recording" ref={line} tabIndex={-1} aria-label="Recording">
        <IconButton icon={Trash2} label="Throw away" onClick={end(async () => { await voice.cancel(); return null }, true)} />
        {!gone && <span className="recording-dot" aria-hidden />}
        <span className="recording-time" role="timer">{length(elapsed)}</span>
        <span className="recording-words" role="status">{gone ? 'The microphone stopped' : 'Recording'}</span>
        <IconButton icon={ArrowUp} label="Send voice message" look="send" onClick={end(async () => {
          if (voice.elapsed() >= 600) return voice.finish()
          await voice.cancel()
          say('That was too short to send.')
          return null
        })} />
      </div>
    </footer>
  )
}

const MOST_FILES = 20
const tooMany = (over: number) => `${MOST_FILES} files can go at a time, so ${over === 1 ? 'the last one is' : `the last ${over} are`} left out.`

/** `onLeft` gets the files that didn't go, so that trying again sends only those. `onBack` gets them when others may have been picked meanwhile. `onClose` hears whether any did. */
function SendFiles({ files, came, onCame, onPaste, mentionsOf, onLeft, onBack, stands, room, disappearing, replyTo, onClose }: { files: File[]; /** Whether the text box that this belongs to is still there. */ stands: () => boolean; onPaste: (event: ClipboardEvent) => void; mentionsOf: (words: string) => Promise<string[]>; onLeft: (files: File[]) => void; onBack: (files: File[], words: string, reply_to: string | null | undefined, original: boolean) => void; /** What was written for files that came back while others were picked. */ came: { words: string; reply_to?: string | null } | null; onCame: () => void; room: RoomSummary; disappearing?: number; replyTo?: string | null; onClose: (sent: boolean) => void }) {
  const [caption, setCaption] = useState(() => unsentFiles.get(room.id)?.caption ?? '')
  const sending = useRef(false)
  const answers = useRef(replyTo ?? unsentFiles.get(room.id)?.reply_to)
  /** What came back from files that went out before, while these were on their way. */
  const late = useRef<typeof came>(null)
  useEffect(() => {
    if (!came) return
    if (sending.current) late.current = came
    setCaption((now) => [came.words, now].filter((one) => one.trim()).join('\n'))
    if (!sending.current) answers.current ??= came.reply_to
    onCame()
  }, [came])
  const [original, setOriginal] = useState(() => unsentFiles.get(room.id)?.original ?? false)
  const [busy, setBusy] = useState(false)
  const [previews, setPreviews] = useState<string[]>([])
  const pictures = files.some((file) => /^(image|video)\//.test(file.type))
  /** Those that may still say where they were made. The person decides. */
  const [doubtful, setDoubtful] = useState<File[] | null>(null)
  useEffect(() => {
    const urls = files.map((file) => (/^(image|video)\//.test(file.type) ? URL.createObjectURL(file) : ''))
    setPreviews(urls)
    // A moment later, because the ones on the screen may still be loading.
    return () => void setTimeout(() => urls.forEach((url) => url && URL.revokeObjectURL(url)), 2000)
  }, [files])

  
  // What they answer went away behind this window. The text box says so.
  const answered = useRef(replyTo)
  useEffect(() => {
    if (answered.current && !replyTo && !sending.current) {
      answers.current = null
      const waiting = unsentFiles.get(room.id)
      if (waiting) unsentFiles.set(room.id, { ...waiting, reply_to: null })
    }
    answered.current = replyTo
  }, [replyTo])
  // The whole page can be drawn anew, for example in another time zone. They stand there again then.
  useEffect(() => { if (!sending.current) unsentFiles.set(room.id, { files, caption, original, reply_to: answers.current }) }, [files, caption, original])
  /** Another one can come while the first ones go out. */
  const now = useRef(files)
  now.current = files
  const went = useRef(false)
  const open = useRef(true)
  /** What goes out is no longer what stands in the text box: other files can be picked there, also after a call that covered this. */
  const hidden = useRef(() => {})
  const away = useRef(false)
  hidden.current = () => { if (sending.current && !away.current && !closed.current && stands()) onClose(true) }
  useEffect(() => { open.current = true; return () => { open.current = false; setTimeout(() => hidden.current()) } }, [])
  /** Only the person stops them. The window can also go because of a call, a notification, another chat or a warning. */
  const closed = useRef(false)
  const close = () => {
    // They stay with their chat, and stand there again after the call.
    if (closedByApp() && !sending.current) return void unsentFiles.set(room.id, { files: now.current, caption, original, reply_to: answers.current })
    closed.current ||= !closedByApp()
    onClose(went.current || !closed.current)
  }
  const [throwing, setThrowing] = useState(false)
  const writing = useRef<HTMLTextAreaElement>(null)
  // As high as its words, up to four lines.
  useLayoutEffect(() => {
    const field = writing.current
    if (!field) return
    const { lineHeight, paddingTop, paddingBottom, borderTopWidth } = getComputedStyle(field)
    const edges = parseFloat(paddingTop) + parseFloat(paddingBottom)
    field.style.height = 'auto'
    field.style.height = `${Math.min(field.scrollHeight, 4 * parseFloat(lineHeight) + edges) + 2 * parseFloat(borderTopWidth)}px`
  }, [caption, doubtful, throwing])
  /** “Back”, Escape and a press beside the window. While they go out they go on without it, and what somebody has put together doesn't go by a slip. */
  const aside = () => {
    if (sending.current) {
      away.current = true
      return onClose(true)
    }
    // Nobody pressed anything here: a notification brought them to this chat.
    if (closedByApp()) return close()
    if (files.length > 1 || caption.trim()) return setThrowing(true)
    close()
  }
  // While a recovery key isn’t finished, the chats can be open without a connection, and files wait like words do.
  const isShut = () => CLOSED.includes(app.get().phase)
  // And what was chosen in one account doesn't go out from the next.
  const device = useRef(deviceNow()).current
  const stopped = () => closed.current || isShut() || device !== deviceNow()
  const byLock = (count: number, ended = false, words = '') => {
    if (['locked', 'needs_password'].includes(app.get().phase)) leftBehind(count)
    // The server has ended the session, and the page hears of it in a moment.
    else if (ended) (leftBehind(count), captionStays(room.id, words))
    else if (closed.current && !isShut()) say(count === 1 ? 'One file wasn’t sent.' : `${count} files weren’t sent.`)
  }
  /** What the engine doesn't have yet would be lost with a sign-out, also when this window is closed. */
  const send = (these = files, anyway = original) => {
    void isGoingOut(give(these, anyway))
  }
  async function give(these: File[], anyway: boolean) {
    if (sending.current) return
    captionsOnTheirWay.set(room.id, caption)
    // Until the engine has them, they're only here. The next start says so, and nothing about them or the chat.
    filesGoOut(these.length)
    try {
      await giveAll(these, anyway)
    } finally {
      filesGoOut(-these.length)
      captionsOnTheirWay.delete(room.id)
    }
  }
  async function giveAll(these: File[], anyway: boolean) {
    sending.current = true
    unsentFiles.delete(room.id)
    setBusy(true)
    const left: File[] = []
    const unclear: File[] = []
    let words = caption
    for (const [index, file] of these.entries()) {
      // Closing the window stops before the next file. So does the lock, and nobody has pressed that.
      if (stopped()) return byLock(left.length + unclear.length + these.length - index)
      try {
        const { ready, clean } = await prepare(file, anyway)
        if (!clean) {
          unclear.push(file)
          continue
        }
        const named = await mentionsOf(words)
        if (stopped()) return byLock(left.length + unclear.length + these.length - index)
        // A long chat that nobody looks at is closed in the engine, also between two files.
        await run('timeline.need', { room: room.id })
        const before = new Set(chats.get()[room.id]?.items.map((item) => item.transaction))
        captionsOnTheirWay.delete(room.id)
        const reply_to = await stillAnswers(room.id, answers.current)
        await run('timeline.send_file', { room: room.id, ...ready, disappearing, caption: words || undefined, mentions: named, reply_to })
        // “Cancel” was pressed while the engine was given this one.
        if (closed.current && !isShut()) {
          const mine = () => chats.get()[room.id]?.items.findLast((item) => item.own && item.file && item.transaction && !before.has(item.transaction))
          for (let tries = 0; !mine() && tries < 20; tries++) await new Promise((done) => setTimeout(done, 50))
          const item = mine()
          const gone = item && await run<{ cancelled: boolean }>('timeline.cancel', { room: room.id, event: item.event, transaction: item.transaction }).catch(() => null)
          if (gone?.cancelled) return byLock(left.length + unclear.length + these.length - index)
          const others = left.length + unclear.length + these.length - index - 1
          return say(`“${fileName(file.name)}” had already gone out.${others ? ` ${others === 1 ? 'The other file wasn’t' : `The other ${others} files weren’t`} sent.` : ''} You can delete it in the chat.`)
        }
        went.current = true
        words = ''
        answers.current = null
      } catch (error) {
        // The app locked while the engine was given this one.
        if (isShut() || code(error) === 'signed_out') return byLock(left.length + unclear.length + these.length - index, code(error) === 'signed_out', words)
        say(files.length > 1 ? `${file.name}: ${problem(error)}` : problem(error), 'error')
        left.push(file)
        // One file can be too big, or not be there any more. Anything else stands in the way of the others as well.
        if (!['too_big', 'file'].includes(code(error))) {
          left.push(...these.slice(index + 1))
          break
        }
      }
    }
    // Those that didn't go, also from an earlier try.
    const rest = now.current.filter((file) => !these.includes(file) || left.includes(file) || unclear.includes(file))
    if (isShut() && rest.length) return leftBehind(rest.length)
    if (!open.current) {
      // Only out of sight: what is left stands there again, with what was picked since.
      if (stands() && !closed.current) {
        if (!rest.length) return
        return onBack(rest, words, answers.current, anyway)
      }
      // They went to another chat, or a warning took the place of the text box. All of it waits there.
      if (rest.length && !isShut() && !closed.current && device === deviceNow()) return waitWith(room, rest, { caption: words, original: anyway, reply_to: answers.current })
      if (rest.length && !isShut()) say(`${rest.length === 1 ? `“${fileName(rest[0].name)}” wasn’t` : `${rest.length} files weren’t`} sent to ${room.name}. Pick ${rest.length === 1 ? 'it' : 'them'} again.`, 'error')
      return
    }
    if (!rest.length) return onClose(went.current)
    sending.current = false
    setCaption([late.current?.words ?? '', words].filter((one) => one.trim()).join('\n'))
    answers.current ??= late.current?.reply_to
    late.current = null
    onLeft(rest)
    setDoubtful(unclear.length ? unclear : null)
    setBusy(false)
  }
  /** The person keeps these to themselves. What else didn't go stays in the window. */
  function without(these: File[]) {
    const rest = files.filter((file) => !these.includes(file))
    if (!rest.length) return onClose(went.current)
    onLeft(rest)
    setDoubtful(null)
  }
  if (throwing) {
    return (
      <Dialog title={files.length === 1 ? 'Don’t send it?' : `Don’t send these ${files.length} files?`} onClose={() => setThrowing(false)} footer={
        <>
          <Button look="plain" onClick={close}>Don’t send</Button>
          <Button look="main" onClick={() => setThrowing(false)}>Go back</Button>
        </>
      }>
        <p>{caption.trim() ? 'What you picked and wrote here goes away.' : 'What you picked goes away. It stays where you picked it from.'}</p>
      </Dialog>
    )
  }
  if (doubtful) {
    const one = doubtful.length === 1
    return (
      <Dialog title="Send as it is?" onClose={close} onAside={aside} footer={
        <>
          <Button look="plain" busy={busy} onClick={() => send(doubtful, true)}>Send anyway</Button>
          <Button look="main" onClick={() => (sending.current ? close() : without(doubtful))}>Don’t send</Button>
        </>
      }>
        <p>{one ? `“${fileName(doubtful[0].name)}” may say` : `${doubtful.length} of the files may say`} where and with which device {one ? 'it was' : 'they were'} made, and Nacre can’t take that out of {one ? 'this kind of file' : 'them'}.{went.current && doubtful.length === files.length && ' The others are on their way.'}</p>
      </Dialog>
    )
  }
  return (
    <Dialog title={files.length === 1 ? `Send ${FILE_WORDS[files[0].type.split('/')[0]]?.toLowerCase() ?? 'file'} to ${room.name}` : `Send ${files.length} files to ${room.name}`} onClose={close} onAside={aside} footer={
      <>
        <Button look="plain" onClick={close}>Cancel</Button>
        <Button look="main" busy={busy} onClick={() => send()}>Send</Button>
      </>
    }>
      <div className={`file-previews ${files.length === 1 ? 'one' : ''}`}>
        {files.map((file, index) => (
          <figure key={index}>
            {previews[index] && file.type.startsWith('video/') ? <video src={previews[index]} muted playsInline preload="metadata" onLoadedMetadata={({ currentTarget: one }) => { one.currentTime = 0.1 }} /> : previews[index] ? <img draggable={false} src={previews[index]} alt="" onError={() => setPreviews((all) => all.map((one, at) => (at === index ? '' : one)))} /> : <span className="file-icon"><Paperclip size={20} aria-hidden /></span>}
            <figcaption><b>{file.name}</b><small>{size(file.size)}</small></figcaption>
          </figure>
        ))}
      </div>
      <textarea ref={writing} dir="auto" rows={1} value={caption} readOnly={busy} onChange={(event) => setCaption(event.target.value)} onPaste={onPaste} placeholder="Add a caption" aria-label="Caption" enterKeyHint="send" onKeyDown={(event) => event.shiftKey || onEnter(send)(event)} autoFocus />
      {pictures && (
        <label className="check"><input type="checkbox" checked={original} disabled={busy} onChange={(event) => setOriginal(event.target.checked)} />
          <span>Send the original<small>It keeps what the camera wrote into it, like the place and the device.</small></span></label>
      )}
    </Dialog>
  )
}
