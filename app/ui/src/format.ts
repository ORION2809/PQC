import { passesForMore, UNSEEN, unpiled } from './names'
import type { Content, FileInfo, Keys, Person } from './types'

/**
 * The app speaks English, so a day or a month stands in English too, and not in the middle of an English
 * sentence in the language of the device. The order and the clock with 12 or 24 hours stay as people there have them.
 */
export function english(language?: string): [string | undefined, Intl.DateTimeFormatOptions] {
  const { locale, hourCycle } = new Intl.DateTimeFormat(language, { hour: 'numeric' }).resolvedOptions()
  if (/^en\b/.test(locale)) return [language, {}]
  const { region } = new Intl.Locale(locale).maximize()
  return [region ? `en-${region}` : 'en', { hourCycle }]
}

const made = () => {
  const [where, clock] = english()
  const like = (options: Intl.DateTimeFormatOptions) => new Intl.DateTimeFormat(where, { ...options, ...clock })
  return {
    time: like({ hour: 'numeric', minute: '2-digit' }),
    weekday: like({ weekday: 'long' }),
    shortDay: like({ weekday: 'short' }),
    date: like({ day: 'numeric', month: 'long', year: 'numeric' }),
    shortDate: like({ day: 'numeric', month: 'short' }),
    longAgo: like({ month: 'short', year: 'numeric' }),
    full: like({ dateStyle: 'full', timeStyle: 'short' }),
  }
}
type Format = keyof ReturnType<typeof made>
let formats = made()
let zone = formats.time.resolvedOptions().timeZone
/** Each of these keeps the time zone in which it was made. Says whether the person has gone to another one. */
export function travelled() {
  const now = new Intl.DateTimeFormat().resolvedOptions().timeZone
  if (now === zone) return false
  zone = now
  formats = made()
  return true
}

/** A server can write any number as the time of a message, and dates end somewhere. */
const real = (at: number) => Math.abs(at) <= 8.64e15
const write = (format: Format, at: number) => (real(at) ? formats[format].format(at) : '–')

const daysAgo = (at: number) => {
  const start = (value: Date) => new Date(value.getFullYear(), value.getMonth(), value.getDate()).getTime()
  return Math.round((start(new Date()) - start(new Date(at))) / 86_400_000)
}

export const clock = (at: number) => write('time', at)
export const exactly = (at: number) => write('full', at)
export const machine = (at: number) => (real(at) ? new Date(at).toISOString() : undefined)

export function day(at: number): string {
  const ago = daysAgo(at)
  if (ago === 0) return 'Today'
  if (ago === 1) return 'Yesterday'
  return ago > 1 && ago < 7 ? write('weekday', at) : write('date', at)
}

/** For the chat list: as short as it can be. */
export function when(at: number): string {
  const ago = daysAgo(at)
  if (ago <= 0) return clock(at)
  if (ago === 1) return 'Yesterday'
  if (ago < 7) return write('shortDay', at)
  // The same day comes back every year.
  return write(ago < 300 ? 'shortDate' : 'longAgo', at)
}

/** “1 day” and “30 days”. */
export const counted = (much: number, what: string, one = true) => (much === 1 ? `${one ? '1 ' : ''}${what}` : `${much} ${what}s`)

export function length(ms: number): string {
  const seconds = Number.isFinite(ms) && ms > 0 ? Math.round(ms / 1000) : 0
  const rest = String(seconds % 60).padStart(2, '0')
  const minutes = Math.floor(seconds / 60)
  return minutes < 60 ? `${minutes}:${rest}` : `${Math.floor(minutes / 60)}:${String(minutes % 60).padStart(2, '0')}:${rest}`
}

export function size(bytes: number): string {
  if (bytes < 1000) return `${bytes} B`
  if (bytes < 1_000_000) return `${Math.round(bytes / 1000)} KB`
  return `${(bytes / 1_000_000).toFixed(bytes < 10_000_000 ? 1 : 0)} MB`
}

export const shortName = (user: string) => user.replace(/^@/, '').split(':')[0]
/** Whether an address has this in it. Its server is the same for nearly everybody, so that part only counts for whoever types a “:”. They mean the whole name then, and “ann:” isn't Joann. */
export const isAt = (wanted: string, user: string) =>
  wanted.includes(':') ? user.slice(1).startsWith(wanted.toLowerCase().replace(/^@/, '')) : `@${shortName(user)}`.includes(wanted.toLowerCase())
/** The first letter with its accents, or a whole emoji. A flag or a family is several signs in a row. */
const signs = new Intl.Segmenter('en', { granularity: 'grapheme' })
/** What a person sees as one letter each. */
export const letters = (text: string) => Array.from(signs.segment(text), ({ segment }) => segment)
const first = (text: string) => signs.segment(text)[Symbol.iterator]().next().value?.segment
export const initials = (name: string) =>
  name
    .replace(/^[@#!]/, '')
    .split(/[\s._-]+/)
    .filter(Boolean)
    .slice(0, 2)
    // In Georgian only a few fonts have capitals, and nobody writes a name with them.
    .map((part) => first(part)).map((one) => (/\p{Script=Georgian}/u.test(one ?? '') ? one : one?.toUpperCase()))
    // Two Arabic letters would grow together, and make another word.
    .reduce((all = '', one = '') => all + (/\p{Script=Arabic}/u.test(all) ? '\u200c' : '') + one, '') || '?'

export const FILE_WORDS: Record<string, string> = {
  image: 'Photo',
  video: 'Video',
  voice: 'Voice message',
  audio: 'Audio',
  file: 'File',
}

/** Someone else took the user out of a chat. */
export const OVER = 'You’re no longer in this chat.'

export const disappearChoices: [number, string][] = [
  [0, 'Off'],
  [30, '30 seconds'],
  [300, '5 minutes'],
  [3600, '1 hour'],
  [86_400, '1 day'],
  [604_800, '1 week'],
  [2_419_200, '4 weeks'],
]
export const disappearWords = (seconds: number | null) =>
  disappearChoices.find(([value]) => value === (seconds ?? 0))?.[1] ?? `${seconds} seconds`

const ONE_EMOJI = /(?:\p{Regional_Indicator}{2}|[0-9#*]\uFE0F?\u20E3|(?![©®™])\p{Extended_Pictographic}(?:\p{Emoji_Modifier}|\uFE0F|[\u{E0020}-\u{E007F}]|\u200D\p{Extended_Pictographic})*)\s*/u.source
const UP_TO_THREE = new RegExp(`^(?:${ONE_EMOJI}){1,3}$`, 'u')
/** Up to three emoji and nothing else. They're shown large. Flags and keys with a digit are more than one sign. */
export const isOnlyEmoji = (text: string) => text.length < 200 && UP_TO_THREE.test(text)

/** One line about a message, wherever it doesn't stand itself. Of a long text, more than fits anywhere. What someone only passed on isn't in their words. */
export function gist(content: Content | undefined, me: string | undefined, sender?: string, name?: string | null): string {
  const line = lineOf(content, me, sender, name)
  // In a notification a second line would look like the next message, from whomever it names.
  return unpiled(content?.forwarded ? `Forwarded: ${line}` : line).replace(UNSEEN, '').replace(/[\s\p{Cc}]+/gu, ' ')
}

function lineOf(content: Content | undefined, me: string | undefined, sender?: string, name?: string | null): string {
  const text = content?.text && [...content.text.slice(0, 1000)].slice(0, 400).join('')
  if (!content) return 'Message'
  const who = content.person === me ? 'You' : (content.person_name ?? shortName(content.person ?? sender ?? ''))
  switch (content.kind) {
    case 'message':
      if (content.type !== 'text') {
        const kind = FILE_WORDS[content.type ?? 'file'] ?? 'File'
        return text ? `${kind}: ${text}` : content.type === 'file' ? (content.file?.name ?? kind) : kind
      }
      return text ?? ''
    case 'deleted':
      return content.unproven ? 'Deleted, says the server' : 'Message deleted'
    case 'disappeared':
      return 'Message disappeared'
    case 'another':
      return 'Not the message that was answered'
    case 'blocked':
      return 'Message from someone you blocked'
    case 'undecryptable':
      return 'Message that this device can’t read'
    case 'emptied':
      return 'No longer on the server'
    case 'unprotected':
      return 'Something unencrypted was held back'
    case 'call':
      return content.video ? 'Video call' : 'Voice call'
    case 'membership':
      return membership(content.change, who, sender === me ? 'You' : (name ?? shortName(sender ?? '')))
    case 'state':
      return state(content.type, sender === me ? 'You' : (name ?? shortName(sender ?? '')))
    default:
      return 'Something this version can’t show'
  }
}

export function membership(change: string | undefined, who: string, by: string): string {
  const words: Record<string, string> = {
    Joined: `${who} joined`,
    InvitationAccepted: `${who} joined`,
    Left: `${who} left`,
    Kicked: `${by} removed ${who === 'You' ? 'you' : who}`,
    Banned: `${by} removed ${who === 'You' ? 'you' : who} for good`,
    KickedAndBanned: `${by} removed ${who === 'You' ? 'you' : who} for good`,
    Invited: `${by} invited ${who === 'You' ? 'you' : who}`,
    InvitationRejected: `${who} declined the invitation`,
    InvitationRevoked: `${by} took back the invitation to ${who === 'You' ? 'you' : who}`,
  }
  return words[change ?? ''] ?? `${who} was updated`
}

/** Where a hundred people are invited or come in, one line says so. Each run stands at its first place, and
 *  the others of it aren't drawn. What is about the person who reads it keeps a line of its own. */
export function inOneLine<One extends { kind: string; change?: string; sender: string; person?: string }>(items: One[], me: string) {
  const [first, others] = [new Map<number, One[]>(), new Set<number>()]
  const kind = ({ kind, change, sender, person }: One) =>
    kind !== 'membership' || person === me ? '' : change === 'Invited' ? `Invited ${sender}` : change === 'InvitationAccepted' ? 'Joined' : change === 'Joined' || change === 'Left' ? change : ''
  for (let at = 0; at < items.length;) {
    const [its, from] = [kind(items[at]), at]
    do at++
    while (its && at < items.length && kind(items[at]) === its)
    if (at - from < 4) continue
    first.set(from, items.slice(from, at))
    for (let other = from + 1; other < at; other++) others.add(other)
  }
  return { first, others }
}
export function membershipOfMany(change: string | undefined, who: string[], by: string): string {
  // Somebody can come, go and come again.
  const names = list([...new Set(who)])
  return change === 'Invited' ? `${by} invited ${names}` : change === 'Left' ? `${names} left` : `${names} joined`
}

/** What somebody is called now, by their own word. */
export const renamed = (user: string, before: string | null, now: string) =>
  passesForMore(now) ? `${user} changed their name` : `${before && !passesForMore(before) ? before : shortName(user)} is now called ${now} (${user})`

/** With the address, since anyone can take any name. One that is a whole sentence isn't quoted. */
export function profileChange({ person = '', person_name }: Content): string {
  return person_name && !passesForMore(person_name) ? `${shortName(person)} is now called ${person_name} (${person})` : `${person} changed their name`
}

const STATE_WORDS: Record<string, string> = {
  'm.room.name': 'changed the name of the chat',
  'm.room.avatar': 'changed the picture of the chat',
  'm.room.topic': 'changed the description',
  'm.room.create': 'started the chat',
  'm.room.power_levels': 'changed who is an admin',
  'io.github.orion2809.disappearing': 'changed how long messages are kept',
}
/** Events that only say how the chat was set up aren't shown. */
export const shownState = (type: string | undefined) => Boolean(type && Object.hasOwn(STATE_WORDS, type))
export const state = (type: string | undefined, by: string) => `${by} ${shownState(type) ? STATE_WORDS[type!] : 'changed a setting'}`

export const thumbnail = (file: FileInfo) =>
  file.info?.thumbnail_file
    ? { file: file.info.thumbnail_file as { url: string } }
    // What was sent from here and isn't on the server yet. From anybody else it would be a picture in the clear.
    : file.info?.thumbnail_url?.startsWith('mxc://send-queue.localhost/')
      ? { url: file.info.thumbnail_url }
      : null

/** A message, also one that can't be shown. The others are notes. */
export const isBubble = (item: { kind: string }) => ['message', 'deleted', 'undecryptable', 'unprotected', 'emptied', 'unsupported'].includes(item.kind)
export const countsAsUnread = (item: { kind: string; own: boolean }) => !item.own && isBubble(item) && item.kind !== 'deleted' && item.kind !== 'emptied'

/** Puts the days between the messages. The engine has its own, but it knows nothing of what the app doesn't
 *  show, so days without anything stood there, and it doesn't notice when the device goes to another time zone. */
export function withDays<One extends { id: string; kind: string; at: number }>(items: One[], day: (id: string, at: number) => One): One[] {
  const seen = new Map<string, number>()
  let last = ''
  return items.flatMap((item) => {
    const date = new Date(item.at), its = `${date.getFullYear()}-${date.getMonth() + 1}-${date.getDate()}`
    if (its === last) return [item]
    last = its
    // The same day twice, when a message has a time that doesn't fit its place.
    const again = seen.get(its) ?? 0
    seen.set(its, again + 1)
    return [day(`day ${its}${again ? ` ${again}` : ''}`, item.at), item]
  })
}

/** `out`: this person isn't in there any more, and the others are counted. */
export const people = (count: number, out = false) => (count !== 1 ? `${count || 'No'} people` : out ? '1 person' : 'Only you')

/** In a large group it names three, or the line would push the messages off the screen. */
const list = (names: string[]) => names.length > 4 ? `${names.slice(0, 3).join(', ')} and ${names.length - 3} others` : names.length > 1 ? `${names.slice(0, -1).join(', ')} and ${names.at(-1)}` : names[0]

/** What is missing in the security keys of these people, for a chat with them. */
export function keysMissing(keys: Keys, names: string[], direct: boolean): string {
  const [who, one] = [list(names), names.length === 1]
  if (keys === 'older') return `${who} ${one ? 'uses' : 'use'} an older version. It’s encrypted, but what ${who} ${one ? 'writes' : 'write'} may not reach you until they update.`
  if (keys === 'needs_update') return `${who} ${one ? 'has' : 'have'} to update Nacre ${direct ? 'before you can write' : 'to read what is written here'}.`
  return `${names.length > 4 ? `The security keys of ${who}` : `${list(names.map((name) => `${name}’s`))} security keys`} are incomplete. ${direct ? 'Nothing is sent until that’s fixed.' : `Nothing goes to ${who} until that’s fixed.`} If it lasts, ask ${who} some other way.`
}

/** The lines for a chat, and whether nobody in it would get anything. */
export function keysOf(everyone: Person[], direct: boolean, nameOf: (user: string) => string): { nobody: boolean; lines: string[] } {
  const others = everyone.filter((person) => !person.me)
  const lines = (['incomplete', 'needs_update', 'older'] as const).flatMap((keys) => {
    const names = others.filter((person) => person.keys === keys).map((person) => nameOf(person.user_id))
    return names.length ? [keysMissing(keys, names, direct)] : []
  })
  return { nobody: others.length > 0 && others.every(({ keys }) => keys === 'needs_update' || keys === 'incomplete'), lines }
}
