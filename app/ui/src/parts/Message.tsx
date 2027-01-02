import { Ban, Check, CheckCheck, Clock3, Copy, CornerUpLeft, Ellipsis, FileText, Forward, Hourglass, LockKeyholeOpen, Pause, Pencil, Phone, PhoneMissed, Play, RotateCcw, ShieldAlert, SmilePlus, Trash2, TriangleAlert, UserRound, Video } from 'lucide-react'
import { type MouseEvent, type PointerEvent as ReactPointerEvent, type ReactNode, type SyntheticEvent, createContext, memo, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react'
import { flushSync } from 'react-dom'
import { code, run } from '../engine'
import { clock, exactly, FILE_WORDS, gist, isOnlyEmoji, length, letters, machine, membership, membershipOfMany, profileChange, size, thumbnail, shortName, counted } from '../format'
import { callWords, setting } from '../notes'
import { COMES_BY_ITSELF, DRAWN_SMALL, heardUntil, hold as keep, mediaUrl, playUrl, plays, askedLast, quietSince, useSame, silence, useDeletedThere, useNotHere, VoiceRecorder, letGo } from '../media'
import { shownName } from '../pictures'
import { calledThen, direction, elsewhere, fileName, INDIC, links, pieces, plainName, steady, unpiled } from '../names'
import { attempt, beingWritten, isGoneFor, notToBeSent, saves, say, today, useStore } from '../store'
import { APPLE_TOUCH, openLink, saveFile } from '../system'
import type { FileInfo, Item, Quote } from '../types'
import { Avatar, Confirm, IconButton, Menu, modal, spot, useHold, useNear } from './basics'
import { ForwardDialog } from './Forward'

/** Others decide how many reactions, readers and bars there are. More than this helps nobody. */
const MOST = 30

export const QUICK = ['👍', '❤️', '😂', '😮', '😢', '🙏']

const WARNINGS: Record<string, string> = {
  identity_changed: 'The sender’s security identity changed after you verified them.',
  unapproved_device: 'Sent from a device that its owner hasn’t approved.',
  unknown_device: 'Sent from a device that isn’t known any more.',
  wrong_sender: 'The name on this message doesn’t match the device that sent it.',
  not_protected: 'This wasn’t encrypted.',
  unknown_source: 'The key for this message came from elsewhere, so its sender can’t be checked.',
}
const PROBLEMS: Record<string, string> = {
  identity_changed: 'Not sent: someone’s security identity changed.',
  device_not_approved: 'Not sent: approve this device first.',
  file_missing: 'Not sent: the file isn’t there any more. Remove this and choose the file again.',
  not_protected: 'Not sent: this chat isn’t encrypted.',
  someone_else: 'Not sent: this chat is for two, and someone else is in it now.',
  not_let_in: 'Not sent: someone is in this group whom nobody you know let in.',
  joined_since: 'Not sent: someone joined this group since you wrote it. “Try again” sends it to them, too.',
  contact_left: 'Not sent: they aren’t in this chat any more.',
  contact_blocked: 'Not sent: you blocked them.',
  needs_update: 'Not sent yet: they have to update Nacre first.',
  keys_incomplete: 'Not sent yet: their security keys are incomplete.',
  no_keys: 'Not sent yet: they have no device right now that could open it. It goes by itself once they do.',
  no_room: 'Not sent: you’ve sent as many files as the server takes from one person for now. Try again tomorrow, or when the server has deleted older ones.',
  too_much_kept: 'Not sent: you keep as much on this server as one person may. Whoever runs the server can give you more room.',
  no_room_for_files: 'Not sent: the server has no room for files right now. Messages still go. Try this one again later.',
  server_full: 'Not sent yet: the server has no room right now. It goes by itself once there is.',
  too_large: 'Not sent: the server doesn’t take a file this large.',
  other: 'Not sent.',
}

/** The name of a person, or another one for them, with the address if someone could take them for somebody else. */
export type Called = (user: string, name?: string | null) => string

export function Note({ item, all, me, nameOf, called, title, timer }: { item: Item; /** Those that say the same of others. */ all?: Item[]; me: string; nameOf: (user: string) => string; called: Called; title: string; timer?: number | null }) {
  if (item.kind === 'profile') return <div className="note">{item.change === 'picture' ? `${nameOf(item.sender)} changed their picture` : profileChange(item)}</div>
  const by = item.sender === me ? 'You' : called(item.sender, item.name)
  if (all) return <div className="note">{membershipOfMany(item.change, all.map((one) => called(one.person ?? '', one.person_name)), by)}</div>
  const who = item.person === me ? 'You' : called(item.person ?? '', item.person_name)
  return <div className="note">{item.kind === 'state' ? setting(item, by, (user) => (user === me ? 'you' : called(user)), title, timer) : membership(item.change, who, by)}</div>
}

type Props = {
  item: Item
  /** The chat's id, and whether it's for two. The summary itself changes with every message in it. */
  room: string
  direct: boolean
  /** The chat can only be read. */
  over: boolean
  /** There's a text box now. While a question about someone stands in its place, nothing can be answered. */
  writable: boolean
  me: string
  nameOf: (user: string) => string
  called: Called
  firstOfGroup: boolean
  lastOfGroup: boolean
  /** Someone else here has the same name. */
  twin: boolean
  /** Nothing could open this message, and it was written just as this person came into the chat. */
  early: boolean
  readBy: string[]
  read: boolean
  /** The message that this one answers has disappeared. */
  quoteOver: boolean
  /** How a call ended, see notes.ts. */
  ended?: string
  onReply: (item: Item) => void
  onEdit: (item: Item) => void
  onJump: (event: string) => void
  /** Not in the list right now, and drawn only for the window that is open on it or the sound that it plays. */
  aside?: boolean
}

/** After a break in the connection the older messages leave the list for a moment. Those that somebody is busy with
 *  stay where they are, see `aside`. */
export const Busy = createContext<(item: Item, by: 1 | -1) => void>(() => {})
/** The message that a file is in. */
const Within = createContext<{ room: string; item: Item } | null>(null)
const InRow = createContext<() => () => void>(() => () => {})
function useStays(open: boolean) {
  const stay = useContext(InRow)
  useEffect(() => (open ? stay() : undefined), [open, stay])
}

/** In a long chat only the rows that changed are drawn again, so every prop has to stay the same
 *  thing for as long as it says the same. */
export const MessageRow = memo(function MessageRow({ item, room, direct, over, writable, me, nameOf, called, firstOfGroup, lastOfGroup, twin, early, readBy, read, quoteOver, ended, aside, onReply, onEdit, onJump }: Props) {
  // In another time zone each time is another one.
  useStore(today)
  const [menu, setMenu] = useState<{ x: number; y: number; marked?: string; link?: string } | null>(null)
  const marked = useRef('')
  /** A phone shows no words beside the finger, so who reacted and who has read it stand in a menu too. */
  const [who, setWho] = useState<{ x: number; y: number; people: string[] } | null>(null)
  const [deleting, setDeleting] = useState(false)
  const [forwarding, setForwarding] = useState(false)
  const busy = useContext(Busy)
  const now = useRef(item)
  now.current = item
  const stay = useCallback(() => {
    const mine = now.current
    busy(mine, 1)
    return () => busy(mine, -1)
  }, [busy])
  // Also while a menu is open: the chat can be loaded anew just then, and it would close under somebody's finger.
  const isBusy = Boolean(deleting || forwarding || menu || who)
  useEffect(() => (isBusy ? stay() : undefined), [isBusy, stay])
  const hold = useHold(({ x, y, target }) => isMessage && setMenu({ x, y, link: linkAt(target) }))
  const which = { room, event: item.event ?? undefined, transaction: item.transaction ?? undefined }
  const cancel = async () => {
    if ((await attempt(run<{ cancelled: boolean }>('timeline.cancel', which)))?.cancelled) notToBeSent.set(item.transaction ?? null)
  }
  const within = useMemo(() => ({ room, item }), [room, item])
  // Deleted at that moment: nothing in the menu is about it any more.
  const isOver = item.kind !== 'message'
  useEffect(() => { if (isOver) setMenu(null) }, [isOver])
  // What is taken back goes on after the lock.
  const react = (key: string) => void attempt(run('timeline.react', { ...which, key }), !item.reactions?.some((one) => one.key === key && one.mine))
  const name = item.name ?? nameOf(item.sender)

  if (item.kind === 'call') return ended === 'met' ? null : <CallNote item={item} words={callWords(item, direct || !item.sender ? name : called(item.sender, item.name), direct, ended)} missed={direct && ended === 'missed'} />

  const isMessage = item.kind === 'message'
  const bare = isMessage && item.type === 'text' && isOnlyEmoji(item.text ?? '') && !item.reply
  const picture = isMessage && (item.type === 'image' || item.type === 'video')
  const canForward = isMessage && Boolean(item.event)
  const canAct = canForward && !over
  const canAnswer = canAct && writable
  // It hasn't gone out yet. The queue sends the new words in place of the old ones.
  const waits = isMessage && !item.event && item.state !== 'failed'

  return (
    <Within.Provider value={within}><InRow.Provider value={stay}>
    <div className={aside ? 'message aside' : 'message'} role="article" aria-label={`${item.own ? 'You' : name}, ${clock(item.at)}`} data-own={item.own} data-first={firstOfGroup} data-last={lastOfGroup} data-event={aside ? undefined : (item.event ?? undefined)} data-state={item.state}>
      {!item.own && !direct && <span className="message-avatar">{lastOfGroup && <Avatar name={name} seed={item.sender} url={item.avatar} size={30} />}</span>}
      <div className="message-column">
        {firstOfGroup && !item.own && !direct && <span className="message-name">{name}{twin && <small> {item.sender}</small>}</span>}
        <div className="bubble-line">
          <div
            className={`bubble ${bare ? 'bare' : ''} ${picture ? 'picture' : ''} ${isMessage ? '' : 'quiet'}`}
            onContextMenu={(event) => {
              if (!isMessage) return
              event.preventDefault()
              setMenu({ ...spot(event), marked: marked.current, link: linkAt(event.target) })
            }}
            // Before the press takes it away, or marks another word by itself as on a Mac.
            onMouseDown={({ clientX, clientY }) => { marked.current = onWord(clientX, clientY) ? getSelection()!.toString().trim() : '' }}
            {...hold}
            // On a word it marks that word, to copy it.
            onDoubleClick={({ clientX, clientY, target }) => canAnswer && !onWord(clientX, clientY) && !(target as Element).closest('button, a, .sound') && onReply(item)}
          >
            {item.forwarded && isMessage && <span className="forwarded"><Forward size={13} aria-hidden /> Forwarded</span>}
            {item.reply && <Quoted quote={item.reply} over={quoteOver} me={me} called={called} onJump={onJump} />}
            <Body item={item} nameOf={nameOf} early={early} />
            <span className="meta" title={exactly(item.at)}>
              {item.expires_at && <Hourglass size={11} aria-label="Disappears" />}
              {item.edited && isMessage && <span>edited</span>}
              <time dateTime={machine(item.at)}>{clock(item.at)}</time>
              {item.own && isMessage && <Delivery item={item} read={read} />}
            </span>
          </div>
          {/* Without a pointer there's no other way to its menu. */}
          {isMessage && !canAct && (
            <span className="message-tools">
              <IconButton icon={Ellipsis} label="More" size={17} onClick={(event) => setMenu(spot(event))} />
            </span>
          )}
          {canAct && (
            <span className="message-tools">
              <IconButton icon={SmilePlus} label="React" aria-haspopup="menu" aria-description="Also forward, copy, edit and delete" size={17} onMouseDown={(event) => event.preventDefault()} onClick={(event) => setMenu(spot(event))} />
              {writable && <IconButton icon={CornerUpLeft} label="Reply" size={17} onClick={() => onReply(item)} />}
            </span>
          )}
        </div>
        {item.reactions?.length > 0 && (
          <div className="reactions">
            {item.reactions.slice(0, MOST).map(({ key, mine, people }) => (
              <Reaction key={key} sign={unpiled([...key].slice(0, 16).join(''))} mine={mine} names={people.slice(0, MOST).map((one) => (one === me ? 'You' : called(one)))} count={people.length} over={over} onPress={() => react(key)} onWho={(at) => setWho({ ...at, people })} />
            ))}
            {item.reactions.length > MOST && <small>+{item.reactions.length - MOST}</small>}
          </div>
        )}
        {item.warning && isMessage && <p className="warning"><ShieldAlert size={13} aria-hidden /> {WARNINGS[item.warning] ?? 'Something about this message couldn’t be checked.'}</p>}
        {item.state === 'waiting' && item.problem && (
          <p className="warning"><Clock3 size={13} aria-hidden /> {(PROBLEMS[item.problem] ?? PROBLEMS.other).replace(/^Not sent( yet)?/, item.event ? 'The others don’t have your change yet' : '$&')}</p>
        )}
        {item.state === 'failed' && (
          <p className="warning failed" role="alert">
            <TriangleAlert size={13} aria-hidden /> {PROBLEMS[item.problem ?? 'other']}
            {!over && !['file_missing', 'too_large'].includes(item.problem ?? '') && <button type="button" onClick={() => attempt(run('timeline.retry', which))}><RotateCcw size={12} aria-hidden /> Try again</button>}
            <button type="button" onClick={cancel}>Remove</button>
          </p>
        )}
        {readBy.length > 0 && !direct && (
          <span className="readers" role="button" tabIndex={0} onClick={(event) => setWho({ ...spot(event), people: readBy })} onKeyDown={(event) => ['Enter', ' '].includes(event.key) && (event.preventDefault(), true) && setWho({ ...spot({ clientX: 0, clientY: 0, currentTarget: event.currentTarget }), people: readBy })} title={`Read by ${readBy.slice(0, MOST).map((user) => called(user)).join(', ')}${readBy.length > MOST ? ` and ${readBy.length - MOST} more` : ''}`}>
            <span className="unseen">Read by {readBy.slice(0, 5).map((user) => called(user)).join(', ')}{readBy.length > 5 && ` and ${readBy.length - 5} more`}</span>
            {readBy.slice(0, 5).map((user) => <Avatar key={user} name={nameOf(user)} seed={user} size={16} />)}
          </span>
        )}
      </div>
      {menu && (
        <Menu
          at={menu}
          onClose={() => setMenu(null)}
          head={canAct && (
            <div className="quick" role="group" aria-label="React">
              {QUICK.map((key) => <button key={key} type="button" role="menuitem" onClick={() => { setMenu(null); react(key) }} aria-label={`React with ${key}`}>{key}</button>)}
            </div>
          )}
          entries={[
            canAnswer ? { icon: CornerUpLeft, label: 'Reply', run: () => onReply(item) } : null,
            menu.marked ? { icon: Copy, label: 'Copy selection', run: () => copy(menu.marked!) } : null,
            menu.link ? { icon: Copy, label: 'Copy link', run: () => copy(menu.link!) } : null,
            item.text ? { icon: Copy, label: 'Copy text', run: () => copy(item.text!) } : null,
            canForward ? { icon: Forward, label: 'Forward', run: () => setForwarding(true) } : null,
            item.editable && item.type === 'text' && (canAnswer || (waits && writable && !over)) ? { icon: Pencil, label: 'Edit', run: () => onEdit(item) } : null,
            item.own && item.event && !over ? { icon: Trash2, label: 'Delete for everyone', danger: true, run: () => setDeleting(true) } : null,
            !item.event ? { icon: Trash2, label: 'Don’t send', danger: true, run: () => void cancel() } : null,
          ]}
        />
      )}
      {who && <Who {...who} me={me} called={called} onClose={() => setWho(null)} />}
      {deleting && (
        <Confirm title="Delete for everyone?" action="Delete" danger onDone={async (yes) => {
          if (yes) await attempt(run('timeline.delete', which))
          setDeleting(false)
        }}>
          <p>The message goes from the devices in this chat as soon as they’re online. One that stays away for a month can keep it. Whoever was removed from the chat before keeps it. The server keeps a locked copy a little longer, of files until it deletes them anyway. Someone may have read or copied it already.</p>
        </Confirm>
      )}
      {forwarding && <ForwardDialog item={item} room={room} onClose={() => setForwarding(false)} />}
    </div>
    </InRow.Provider></Within.Provider>
  )
})

/** With a mouse, the keyboard stays where it was. Whoever writes on would take the reaction back with the next space. */
function Reaction({ sign, mine, names, count, over, onPress, onWho }: { sign: string; mine: boolean; names: string[]; count: number; over: boolean; onPress: () => void; onWho: (at: { x: number; y: number }) => void }) {
  const hold = useHold(onWho)
  return (
    <button type="button" aria-pressed={mine} onMouseDown={(event) => event.preventDefault()} onClick={onPress} disabled={over} title={names.join(', ')} aria-label={`${sign}, ${names.map((one) => (one === 'You' ? 'you' : one)).join(', ')}`} {...hold} onContextMenu={(event) => { event.preventDefault(); onWho(spot(event)) }}>
      {sign}{count > 1 && <small>{count}</small>}
    </button>
  )
}

function Who({ x, y, people, me, called, onClose }: { x: number; y: number; people: string[]; me: string; called: Called; onClose: () => void }) {
  const all = people.map((user) => ({ user, name: user === me ? 'You' : called(user) }))
  const label = ({ user, name }: (typeof all)[number]) => (all.filter((one) => one.name === name).length > 1 ? `${name} (${user})` : name)
  return <Menu at={{ x, y }} onClose={onClose} entries={all.map(label).map((label) => ({ icon: UserRound, label, run: () => {} }))} />
}

export const copy = (text: string) => navigator.clipboard.writeText(text).then(() => say('Copied'), () => say('That couldn’t be copied.', 'error'))
const linkAt = (target: EventTarget) => {
  const link = (target as Element).closest<HTMLElement>('a[href], .unclear-link')
  return link instanceof HTMLAnchorElement ? link.href : link?.dataset.href
}

/** Whether a word that is marked lies under this point. Beside the words the browser marks the nearest one. */
function onWord(x: number, y: number) {
  const marked = getSelection()
  if (!marked?.rangeCount || marked.isCollapsed) return false
  return [...marked.getRangeAt(0).getClientRects()].some((box) => x >= box.left && x <= box.right && y >= box.top && y <= box.bottom)
}

function Delivery({ item, read }: { item: Item; read: boolean }) {
  if (item.state === 'failed') return <TriangleAlert size={13} aria-label="Not sent" />
  const waits = item.problem ? 'Not sent yet' : item.state === 'waiting' ? 'Waiting for a connection' : 'Sending'
  if (item.state !== 'sent') return <>{item.state === 'sending' && item.uploaded ? <span>{item.uploaded}%</span> : null}<Clock3 size={12} aria-label={waits} /></>
  return read ? <CheckCheck size={14} className="read" aria-label="Read" /> : <Check size={14} aria-label="Sent" />
}

function Quoted({ quote, over, me, called, onJump }: { quote: Quote; over: boolean; me: string; called: Called; onJump: (event: string) => void }) {
  return (
    <button type="button" className="quoted" onClick={() => (over ? say('That message has disappeared.') : onJump(quote.event))}>
      <b>{quote.own ? 'You' : (quote.sender ? called(quote.sender, quote.name) : (quote.name ?? 'Earlier message'))}</b>
      <span dir={over ? undefined : direction(quote.content?.text)}>{over ? 'Message disappeared' : quote.content ? `${gist(quote.content, me)}${quote.content.edited ? ' (edited)' : ''}` : 'Not loaded'}</span>
    </button>
  )
}

function Body({ item, nameOf, early }: { item: Item; nameOf: (user: string) => string; early: boolean }) {
  switch (item.kind) {
    case 'deleted':
      return <span className="body"><Ban size={14} aria-hidden /> {item.unproven ? 'The server says that this message was deleted' : 'Message deleted'}</span>
    case 'undecryptable':
      return <span className="body"><Clock3 size={14} aria-hidden /> {item.other_identity ? 'Written with another security identity than the one you know this person by. It opens once you say that it’s them.' : early ? 'Written around the time you were added, so this device may not have got its key. Ask for it again if you need it.' : 'This device doesn’t have the key for this message.'}</span>
    case 'unprotected':
      return <span className="body"><LockKeyholeOpen size={14} aria-hidden /> Something arrived here without encryption. Nacre doesn’t show it, because anyone on the way could have written it.</span>
    case 'emptied':
      return <span className="body"><Clock3 size={14} aria-hidden /> The server no longer has what was written here.</span>
    case 'message':
      break
    default:
      return <span className="body">This version of Nacre can’t show this.</span>
  }
  const text = item.text ? <span className="body" dir={direction(item.text)}>{linked(item.text, item.mentions, nameOf, item.reply?.sender)}</span> : null
  if (item.type === 'text' || !item.file) return text
  return (
    <>
      <FileView kind={item.type!} file={item.file} at={item.at} sent={Boolean(item.event)} />
      {text}
    </>
  )
}

/** So many links and names are marked in one message, at most. */
const MOST_PARTS = 400
/** Links are made here from plain text. Messages never carry markup. */
function linked(text: string, mentions: string[] | undefined, nameOf: (user: string) => string, answered?: string): ReactNode[] {
  // The longest first, or “@Jonas” would be “@Jo” and three letters.
  const users = (mentions ?? []).slice(0, 100)
  const then = users.length ? calledThen(text, users, (user) => [nameOf(user), shortName(user)], answered) : null
  const names = users.flatMap((user) => [`@${nameOf(user)}`, `@${shortName(user)}`, `@${then!.get(user) ?? ''}`]).filter((name) => name.length > 1).sort((a, b) => b.length - a.length)
  const escape = (value: string) => value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
  // “@Jonas” isn't Jo, also when Jonas isn't in the chat. In the east, words stand right behind a name, and in India endings do.
  const named = names.length ? new RegExp(`(${names.map((name) => escape(name).replace(/^@/, '[@＠]')).join('|')})(?!(?![\\p{Script=Han}\\p{Script=Hiragana}\\p{Script=Katakana}\\p{Script=Hangul}${INDIC}])[\\p{L}\\p{M}\\p{N}])`, 'giu') : null
  // Between Arabic or Hebrew words, the groups of a phone number would stand from right to left, and whoever dials it reads another one.
  const turns = Boolean(direction(text))
  const plain = (part: string, key: string): ReactNode[] =>
    turns ? part.split(/(\+?\p{Nd}[\p{Nd} ()./\u00a0\u202f-]{5,}\p{Nd})/u).map((one, index) => (index % 2 ? <bdi key={`${key} n${index}`} dir="ltr">{one}</bdi> : pieces(one))).flat() : pieces(part)
  const marked = (part: string, key: number): ReactNode[] =>
    named && parts.length <= MOST_PARTS && part.split(named).length <= MOST_PARTS ? part.split(named).map((one, index) => (index % 2 ? <span key={`${key} ${index}`} className="mention">{one}</span> : plain(one, `${key} ${index}`))).flat() : plain(part, String(key))
  const whole = unpiled(steady(text))
  const parts: ReactNode[] = []
  let done = 0
  for (const { at, link, href } of links(whole)) {
    // Thousands of them in one message would hold up the whole app, each time the chat opens.
    if (parts.length > MOST_PARTS) break
    parts.push(...marked(whole.slice(done, at), done))
    done = at + link.length
    const real = elsewhere(href)
    parts.push(real
      ? <UnclearLink key={at} link={link} {...real} />
      : <a key={at} href={href} target="_blank" rel="noopener noreferrer nofollow">{pieces(link)}</a>)
  }
  parts.push(...marked(whole.slice(done), done))
  return parts
}

/** The host could be written with letters that look like others, or stand behind something that looks like it. */
function UnclearLink({ link, host, href }: { link: string; host: string; href: string }) {
  const [asking, setAsking] = useState(false)
  return (
    <>
      <button type="button" className="unclear-link" data-href={href} onClick={() => setAsking(true)}><bdi>{plainName(link)}</bdi></button>
      {/* What is pressed in there means nothing for the message below it. */}
      {asking && <span onClick={stay} onContextMenu={stay} onDoubleClick={stay} onPointerDown={stay} onPointerMove={stay} onPointerUp={stay} onTouchStart={stay} onTouchMove={stay} onTouchEnd={stay}>
        <Confirm title="Open this link?" action="Open" onDone={async (yes) => {
          setAsking(false)
          if (yes) await attempt(openLink(href))
        }}>
          <p>It goes to <b className="mono selectable">{host}</b>. That may not be the place that it looks like.</p>
        </Confirm>
      </span>}
    </>
  )
}

function FileView({ kind, file, at, sent }: { kind: string; file: FileInfo; at: number; sent: boolean }) {
  const away = useNotHere(file.source)
  return (
    <>
      <FileBox kind={kind} file={file} sent={sent} away={away} />
      {away && <Away at={at} source={file.source} />}
    </>
  )
}

/** The server forgets files. One that didn't come by itself would be gone then. */
function Away({ at, source }: { at: number; source: FileInfo['source'] }) {
  const deleted = useDeletedThere(source)
  // By the server's clock: this device's can be wrong.
  const [{ days, now }, setKeeps] = useState<{ days: number | null; now: number }>({ days: null, now: 0 })
  useEffect(() => { run<{ days: number | null; now: number }>('account.server_keeps').then(setKeeps, () => {}) }, [])
  if (days && at < now - days * 86_400_000) return <small className="away">Not on this device. The server deleted it {counted(days, 'day')} after it was sent.</small>
  if (deleted) return <small className="away">Not on this device, and the server has deleted it.</small>
  return <small className="away">Not on this device yet.{days ? ` The server deletes it ${counted(days, 'day')} after it was sent, so open it before that.` : ' It comes when you open it.'}</small>
}

function FileBox({ kind, file, sent, away }: { kind: string; file: FileInfo; sent: boolean; away: boolean }) {
  if (kind === 'image' || kind === 'video') return <Picture kind={kind} file={file} away={away} />
  if (kind === 'voice' || kind === 'audio') return <Sound file={file} voice={kind === 'voice'} sent={sent} />
  return <SavedAs file={file} sent={sent} />
}

function SavedAs({ file, sent, shown }: { file: FileInfo; sent: boolean; shown?: boolean }) {
  const within = useContext(Within)
  // The end stays on the screen, because it says what kind of file it is.
  const dir = direction(file.name), signs = letters(file.name)
  // From the right only the ending stands for itself: a word that is cut in two gets other letters there.
  const end = dir ? Math.max(0, file.name.lastIndexOf('.')) : signs.slice(0, Math.max(0, signs.length - 12)).join('').length
  return (
    <button type="button" className="file" disabled={!sent} onClick={() => save(file, shown, within)}>
      <span className="file-icon"><FileText size={20} aria-hidden /></span>
      <span><b title={file.name} dir={dir}><span>{file.name.slice(0, end)}</span><span>{file.name.slice(end)}</span></b><small>{file.info?.size ? size(file.info.size) : 'File'}</small></span>
    </button>
  )
}

/** Large files take a while on a slow line, and nobody would know that something happens. */
export async function save(file: FileInfo, shown = false, within: { room: string; item: Item } | null = null) {
  const key = JSON.stringify(file.source)
  const words = `Loading “${fileName(file.name)}”. That can take a moment.`
  if (saves.has(key)) return say(words)
  const mine = { name: fileName(file.name) }
  saves.set(key, mine)
  // Not any more when the app locked meanwhile. Whoever unlocks it hears of that.
  const isOn = () => saves.get(key) === mine
  let stopped = false
  const slow = setTimeout(() => say(words), 1500)
  const url = await attempt(mediaUrl(file.source, file.info?.mimetype, file.info?.size).catch((error) => {
    if (!isOn()) return
    // The engine stops it a moment before the lock screen comes up.
    if (code(error) === 'locked') return void (stopped = true)
    throw error
  }))
  clearTimeout(slow)
  if (url && isOn()) await attempt((async () => {
    const bytes = await (await fetch(url)).blob()
    mine.name = ''
    // Its sender can have deleted it while it came.
    const { event, expires_at: end } = within?.item ?? {}
    if ((end && end <= Date.now()) || (within && event && await isGoneFor(within.room, event))) return say('That message isn’t here any more.')
    const name = shown ? shownName(file.name, new Uint8Array(await bytes.slice(0, 1024).arrayBuffer())) : file.name
    let writes: ReturnType<typeof setTimeout> | undefined
    // Whoever closes the app in the middle has half a film.
    const begins = () => { beingWritten.add(mine); writes = setTimeout(() => say(`Saving “${fileName(file.name)}”. That can take a moment.`), 1500) }
    if (await saveFile(name, bytes, false, begins).finally(() => { clearTimeout(writes); beingWritten.delete(mine) })) say(APPLE_TOUCH ? 'Saved in Files.' : 'Saved.')
  })())
  setTimeout(() => isOn() && saves.delete(key), stopped ? 5000 : 0)
}

/** What plays aloud would be in the recording. */
const RECORDING = 'You’re recording. Finish that first.'

function Picture({ kind, file, away }: { kind: string; file: FileInfo; away: boolean }) {
  const [open, setOpen] = useState(false)
  useStays(open)
  const small = thumbnail(file)
  const smallAway = useNotHere(small ?? file.source)
  // Without a small picture the whole one is fetched. A large one only when someone asks for it.
  // It's drawn before anyone asks for it, so it may not take much room. Opened, it can be larger, and stays so.
  // A film without one has nothing to show here.
  const heavy = kind === 'video' || away || !((file.info?.size ?? Infinity) <= COMES_BY_ITSELF)
  /** It has been looked at, so it's here. */
  const [seen, setSeen] = useState(false)
  /** Too large to be drawn without being asked. */
  const [large, setLarge] = useState(false)
  const whole = kind === 'image' && seen && (small ? smallAway : heavy || large)
  const waits = !whole && (small ? smallAway : heavy)
  const shown = whole ? file.source : small ?? (kind === 'image' ? file.source : null)
  const isSmall = Boolean(small) && !whole
  const place = useRef<HTMLButtonElement>(null)
  const near = useNear(place)
  const { url, failed, why } = useSame(waits || !near ? null : shown, isSmall ? 'image/jpeg' : file.info?.mimetype, true, isSmall ? file.info?.thumbnail_info?.size : file.info?.size, true, whole ? undefined : DRAWN_SMALL)
  useEffect(() => { if (why === 'large') setLarge(true) }, [why])
  const [w, h] = [file.info?.w || 4, file.info?.h || 3]
  /** Damaged, or of a kind that this system doesn't know. */
  const [broken, setBroken] = useState<string | null>(null)
  const width = Math.min(320, Math.max(150, (w / h) * 340))
  const instead = url && url !== broken ? '' : (url || failed) && why !== 'large' ? 'Not shown' : waits || failed ? `${FILE_WORDS[kind]}${file.info?.size ? `, ${size(file.info.size)}` : ''}` : ''
  return (
    <>
      <button ref={place} type="button" className="picture-button" style={{ width, aspectRatio: `${w} / ${h}` }} onClick={() => (kind === 'video' && VoiceRecorder.running ? say(RECORDING) : setOpen(true))} aria-label={`Open ${FILE_WORDS[kind].toLowerCase()} ${file.name}${kind === 'video' && file.info?.duration ? `, ${length(file.info.duration)}` : ''}${instead && `, ${instead}`}`}>
        {url && !instead ? <img src={url} alt="" draggable={false} onError={() => setBroken(url)} /> : instead ? <span className="picture-gone" data-why={why ?? (url ? 'damaged' : undefined)}>{instead}</span> : !away && <span className="picture-wait" />}
        {kind === 'video' && <span className="play"><Play size={24} fill="currentColor" aria-hidden /></span>}
        {kind === 'video' && file.info?.duration && <span className="duration">{length(file.info.duration)}</span>}
      </button>
      {open && <Viewer kind={kind} file={file} onClose={(shows) => { setOpen(false); if (shows) setSeen(true) }} />}
    </>
  )
}

/** In some cases there's nothing to save either. It goes on trying while there's no connection. */
const NOT_SHOWN: Record<string, string> = {
  offline: 'This opens as soon as there’s a connection.',
  server: 'The server has a problem right now. This opens as soon as it answers.',
  slow_down: 'The server has a problem right now. This opens as soon as it answers.',
  not_found: 'The server has deleted this file, and it isn’t on this device.',
}

const stay = (event: SyntheticEvent) => event.stopPropagation()

/** `onClose` hears whether the file came. */
function Viewer({ kind, file, onClose: over }: { kind: string; file: FileInfo; onClose: (shows: boolean) => void }) {
  const { url, failed, why } = useSame(file.source, file.info?.mimetype, kind === 'image', file.info?.size)
  /** Somebody calls while a film is still on its way. */
  const interrupted = useRef(quietSince())
  /** Not every system knows every kind of film. */
  const [unknown, setUnknown] = useState(false)
  const onClose = () => over(Boolean(url) && !unknown)
  useEffect(() => () => letGo(file.source), [])
  const box = useRef<HTMLDialogElement>(null)
  useEffect(() => modal(box.current!), [])
  // The browser picks “Save”, and the space that stops a film would open the window for that.
  useEffect(() => (box.current?.querySelector<HTMLElement>('video, .viewer-stage') ?? box.current)?.focus({ preventScroll: true }), [url, unknown])
  /** Whoever clicks a photo twice opened it with the first click. The second one doesn't close it again. */
  const opened = useRef(performance.now())
  const tooSoon = () => performance.now() - opened.current < 400
  const stage = useRef<HTMLDivElement>(null)
  /** How wide it is while someone looks at it closely. */
  const [wide, setWide] = useState<number | null>(null)
  /** With a mouse, holding it moves the part that is seen. Letting go after that isn't a click. */
  const held = useRef<{ x: number; y: number; left: number; top: number; moved: boolean } | null>(null)
  const moves = ({ clientX, clientY, buttons, pointerType }: ReactPointerEvent) => {
    const from = held.current
    if (!from || pointerType !== 'mouse' || !buttons) return
    if (Math.hypot(clientX - from.x, clientY - from.y) > 5) from.moved = true
    if (from.moved) stage.current?.scrollTo(from.left + from.x - clientX, from.top + from.y - clientY)
  }
  const within = useContext(Within)
  /** Closer to where they pressed, or back. A long screenshot gets as wide as the window. */
  function closer(event: MouseEvent<HTMLImageElement>) {
    event.stopPropagation()
    if (held.current?.moved) return
    // The second of two quick taps isn’t a wish of its own.
    if (event.detail > 1) return
    if (!tooSoon() && !look(event.currentTarget, event)) onClose()
  }
  /** False when it can't get any larger. With the keyboard, where it begins gets larger. */
  function look(image: HTMLImageElement, at?: { clientX: number; clientY: number }) {
    if (wide) return setWide(null), true
    const { left, top, width, height } = image.getBoundingClientRect()
    const { clientWidth, clientHeight } = stage.current!
    const times = Math.min(image.naturalWidth / width, Math.max(clientWidth / width, clientHeight / height, 2.5))
    if (times < 1.2) return false
    const [x, y] = at ? [at.clientX - left, at.clientY - top] : [width / 2, 0]
    flushSync(() => setWide(width * times))
    stage.current!.scrollTo(x * times - clientWidth / 2, y * times - clientHeight / 2)
    return true
  }
  // Two fingers take it closer, and the place between them stays there.
  useEffect(() => {
    const around = stage.current
    if (!around) return
    const between = ({ touches: [a, b] }: TouchEvent) => ({ far: Math.hypot(a.clientX - b.clientX, a.clientY - b.clientY), x: (a.clientX + b.clientX) / 2, y: (a.clientY + b.clientY) / 2 })
    let from: { far: number; width: number; x: number; y: number } | null = null
    const begins = (event: TouchEvent) => {
      from = null
      const image = around.querySelector('img')
      if (event.touches.length !== 2 || !image) return
      const [{ far, x, y }, { left, top, width, height }] = [between(event), image.getBoundingClientRect()]
      if (far && width && height) from = { far, width, x: (x - left) / width, y: (y - top) / height }
    }
    const moves = (event: TouchEvent) => {
      const image = around.querySelector('img')
      if (!from || event.touches.length !== 2 || !image) return
      event.preventDefault()
      const { far, x, y } = between(event)
      const fits = Math.min(around.clientWidth, image.naturalWidth, (around.clientHeight * image.naturalWidth) / image.naturalHeight)
      const width = Math.min(from.width * (far / from.far), Math.max(image.naturalWidth, fits * 2.5))
      flushSync(() => setWide(width > fits ? width : null))
      const now = image.getBoundingClientRect()
      around.scrollBy(now.left + from.x * now.width - x, now.top + from.y * now.height - y)
    }
    around.addEventListener('touchstart', begins, { passive: true })
    around.addEventListener('touchmove', moves, { passive: false })
    return () => {
      around.removeEventListener('touchstart', begins)
      around.removeEventListener('touchmove', moves)
    }
  }, [url, unknown])
  return (
    <dialog ref={box} tabIndex={-1} className="viewer" onCancel={onClose} onClick={(event) => (event.target as HTMLElement).tagName !== 'VIDEO' && !tooSoon() && onClose()} aria-label={file.name}
      // It lies in the message for React, and what is done here isn't meant for that: no menu and no reply behind it.
      onTouchStart={stay} onTouchMove={stay} onTouchEnd={stay} onMouseDown={stay} onDoubleClick={stay} onContextMenu={(event) => { stay(event); event.preventDefault() }}>
      <header onClick={(event) => event.stopPropagation()}>
        <span>{file.name}</span>
        <button type="button" onClick={() => save(file, true, within)}>Save</button>
        <button type="button" onClick={onClose}>Close</button>
      </header>
      {url && !unknown ? kind === 'image' ? <div ref={stage} className="viewer-stage" data-large={Boolean(wide)} tabIndex={0} onKeyDown={(event) => {
        const turns = event.key === 'Enter' || event.key === ' ' || event.key === (wide ? '-' : '+')
        const image = stage.current?.querySelector('img')
        if (!turns || !image) return
        event.preventDefault()
        if (!event.repeat) look(image)
      }}><img src={url} alt={file.name} draggable={false} onPointerMove={moves} onPointerDown={({ clientX: x, clientY: y, currentTarget, pointerId, pointerType }) => {
        const { scrollLeft: left, scrollTop: top } = stage.current!
        held.current = { x, y, left, top, moved: false }
        if (pointerType === 'mouse') currentTarget.setPointerCapture(pointerId)
      }} onClick={closer} onError={() => setUnknown(true)} style={wide ? { width: wide } : undefined} /></div> : <video src={url} controls controlsList={window.NacreScreen ? 'nofullscreen' : undefined} autoPlay={!interrupted.current()} playsInline onLoadedData={({ currentTarget }) => currentTarget.videoWidth || setUnknown(true)} onPlay={silence} onError={() => setUnknown(true)} /> : failed || unknown ? <p role="status">{NOT_SHOWN[why ?? ''] ?? 'Nacre can’t show this file. You can still save it.'}</p> : <span className="spinner" />}
    </dialog>
  )
}

function Sound({ file, voice, sent }: { file: FileInfo; voice: boolean; sent: boolean }) {
  const audio = useRef<HTMLAudioElement | null>(null)
  const [playing, setPlaying] = useState(false)
  
  // Without its key: this can be written down once more while the app locks.
  const place = 'file' in file.source ? file.source.file.url : file.source.url
  const [at, setAt] = useState(() => heardUntil.get(place) ?? 0)
  /** Files from elsewhere don't say how long they are. */
  const [found, setFound] = useState(0)
  const total = file.info?.duration || found
  const bars = file.waveform?.length ? file.waveform.slice(0, 120).map((level) => level / 1024) : Array.from({ length: 40 }, (_, index) => 0.25 + 0.2 * Math.sin(index))
  const loudest = Math.max(0.15, ...bars)
  const release = useRef(() => {})
  /** It has played to its end, and begins anew the next time. */
  const finished = useRef(false)
  const here = useRef(false)
  const loading = useRef(false)
  const [waits, setWaits] = useState(false)
  useStays(playing || waits)
  useEffect(() => {
    here.current = true
    return () => {
      here.current = false
      const player = audio.current
      player?.pause()
      if (player && !finished.current && player.currentTime > 1) heardUntil.set(place, player.currentTime * 1000)
      else if (player) heardUntil.delete(place)
      release.current()
    }
  }, [])
  async function toggle() {
    // Whoever taps again because it takes a while would hear it twice.
    if (loading.current) return
    if (!playing && VoiceRecorder.running) return say(RECORDING)
    if (!audio.current) {
      loading.current = true
      setWaits(true)
      const [interrupted, last] = [quietSince(), askedLast()]
      const url = await attempt(playUrl(file.source, file.info?.mimetype ?? 'audio/webm', file.info?.size))
      loading.current = false
      setWaits(false)
      if (!url || !here.current || interrupted() || !last()) return
      release.current = keep(file.source)
      const player = (audio.current = new Audio(url))
      // They looked into another chat, and go on where they were.
      const from = (heardUntil.get(place) ?? 0) / 1000
      if (from) player.currentTime = from
      player.ontimeupdate = () => setAt(player.currentTime * 1000)
      player.onplay = () => {
        finished.current = false
        plays(player)
        setPlaying(true)
      }
      player.onpause = () => setPlaying(false)
      player.onloadedmetadata = () => setFound(Number.isFinite(player.duration) ? player.duration * 1000 : 0)
      player.onended = () => {
        finished.current = true
        setAt(0)
      }
    }
    if (playing) return audio.current.pause()
    // Another one can still be on its way. This is the last wish.
    if (!loading.current) askedLast()
    const player = audio.current
    await player.play().catch((error: DOMException) => {
      // Stopped before it began is no problem.
      if (error.name === 'AbortError') return
      // The browser goes on as if it played, and the app wouldn't lock itself meanwhile.
      player.pause()
      setPlaying(false)
      say('This device can’t play this sound.', 'error')
    })
  }
  /** Whoever taps into the middle of one that doesn't play yet wants to hear it from there. */
  async function seek(part: number) {
    if (!audio.current) await toggle()
    if (!audio.current) return
    const long = total / 1000 || audio.current.duration
    if (!Number.isFinite(long) || !long) return
    const { ended } = audio.current
    audio.current.currentTime = part * long
    if (ended) await toggle()
  }
  const sound = (
    <span className="sound">
      <button type="button" className="sound-play" onClick={toggle} onKeyDown={(event) => {
        const by = event.key === 'ArrowLeft' ? -5 : event.key === 'ArrowRight' ? 5 : 0
        const long = total / 1000 || audio.current?.duration
        if (!by || !long || !Number.isFinite(long)) return
        event.preventDefault()
        void seek(Math.min(0.99, Math.max(0, ((finished.current ? 0 : audio.current?.currentTime ?? at / 1000) + by) / long)))
      }} aria-keyshortcuts="ArrowLeft ArrowRight" aria-busy={waits} aria-label={playing ? 'Pause' : `Play ${voice ? 'voice message' : file.name}`}>
        {waits ? <span className="spinner" aria-hidden /> : playing ? <Pause size={18} fill="currentColor" aria-hidden /> : <Play size={18} fill="currentColor" aria-hidden />}
      </button>
      <span className="wave" aria-hidden onClick={(event) => {
        const { left, width } = event.currentTarget.getBoundingClientRect()
        void seek((event.clientX - left) / width)
      }}>
        {bars.map((level, index) => <i key={index} data-past={total > 0 && index / bars.length < at / total} style={{ height: `${Math.max(12, (level / loudest) * 100)}%` }} />)}
      </span>
      <small aria-live="off">{playing || at || total ? length(playing || at ? at : total) : ''}</small>
    </span>
  )
  // A voice message has no name. A song does, and someone may want to keep it.
  return voice ? sound : <>{sound}<SavedAs file={file} sent={sent} shown /></>
}

function CallNote({ item, words, missed }: { item: Item; words: string; missed: boolean }) {
  const Icon = missed ? PhoneMissed : item.video ? Video : Phone
  return (
    <div className="note call-note" data-missed={missed}>
      <Icon size={14} aria-hidden /> {words} <time>{clock(item.at)}</time>
    </div>
  )
}
