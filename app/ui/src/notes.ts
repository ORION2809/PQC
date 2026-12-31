import { disappearWords, state } from './format'
import type { Item, RoomSummary } from './types'

/** A change to the chat's settings, in words that say what it is now. */
export function setting(item: Item, by: string, nameOf: (user: string) => string): string {
  const { name, seconds, admins = [], not_admins = [] } = item.detail ?? {}
  if (name) return `${by} named the chat “${name}”`
  if (seconds !== undefined) return seconds ? `${by} set messages to disappear after ${disappearWords(seconds)}` : `${by} turned disappearing messages off`
  const list = (users: string[]) => users.map(nameOf).join(', ')
  if (admins.length && !not_admins.length) return `${by} made ${list(admins)} ${admins.length > 1 ? 'admins' : 'an admin'}`
  if (not_admins.length && !admins.length) return `${by} took the admin role from ${list(not_admins)}`
  return state(item.type, by)
}

export const goesInOrOut = (item: Item) => item.kind === 'state' && Boolean(item.type?.endsWith('call.member'))

/**
 * How each call in the chat ended: 'missed', 'unanswered', or how many minutes it took. A call that
 * goes on isn't in the answer. Who goes into a call or leaves it writes that into the chat, though
 * nobody sees it there.
 */
export function howCallsEnded(items: Item[], me: string, goingOn: boolean): Map<string, string> {
  const ended = new Map<string, string>()
  let end = items.length
  for (let at = items.length - 1; at >= 0; at--) {
    const call = items[at]
    if (call.kind !== 'call') continue
    const last = end === items.length
    const moves = items.slice(at + 1, end).filter(goesInOrOut)
    end = at
    if (last && goingOn) continue
    const answered = moves.find((move) => (call.own ? move.sender !== me : move.sender === me))
    if (answered) ended.set(call.id, String(Math.max(0, Math.round((moves.at(-1)!.at - answered.at) / 60_000))))
    else if (!call.declined_by?.length) ended.set(call.id, call.own ? 'unanswered' : 'missed')
  }
  return ended
}

export function callWords(item: Item, name: string, direct: boolean, ended?: string): string {
  const kind = item.video ? 'video call' : 'voice call'
  const started = item.own ? `You started a ${kind}` : `${name} started a ${kind}`
  // People come to a call in a group and leave it again, so nobody missed it.
  if (!direct) return started
  if (ended === 'missed') return `Missed ${kind} from ${name}`
  if (ended === 'unanswered') return `You called, no answer`
  if (item.declined_by?.length) return `${started}, declined`
  if (!ended) return started
  return `${item.own ? 'You' : name} called, ${ended === '0' ? 'less than a minute' : ended === '1' ? '1 minute' : `${ended} minutes`}`
}

/** For the list of chats, which doesn't know more than the last thing that happened. */
export function missedCall({ preview, direct, in_call, mentions }: RoomSummary): string | null {
  if (preview?.content.kind !== 'call' || preview.own || !direct || in_call || !mentions || preview.content.declined_by?.length) return null
  return preview.content.video ? 'Missed video call' : 'Missed voice call'
}
