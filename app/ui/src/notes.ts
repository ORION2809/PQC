import { disappearWords, state } from './format'
import type { Item, RoomSummary } from './types'

/**
 * A change to the chat's settings, in words that say what it is now. The server can write any words here as the new
 * name, and say that somebody else did. So they only stand here if the chat, whose name is signed, is called that.
 * `timer` is what people signed about the time after which messages go, for the last note about it.
 */
export function setting(item: Item, by: string, nameOf: (user: string) => string, title: string, timer?: number | null): string {
  const { name, seconds, admins = [], not_admins = [] } = item.detail ?? {}
  if (name && name === title) return `${by} named the chat “${name}”`
  if (seconds !== undefined && (timer === undefined || (seconds || 0) === (timer || 0))) return seconds ? `${by} set messages to disappear after ${disappearWords(seconds)}` : `${by} turned disappearing messages off`
  const list = (users: string[]) => users.map(nameOf).join(', ')
  if (admins.length && !not_admins.length) return `${by} made ${list(admins)} ${admins.length > 1 ? 'admins' : 'an admin'}`
  if (not_admins.length === 1 && not_admins[0] === item.sender && !admins.length) return `${by} gave up the admin role`
  if (not_admins.length && !admins.length) return `${by} took the admin role from ${list(not_admins)}`
  if (admins.length) return `${by} made ${list(admins)} ${admins.length > 1 ? 'admins' : 'an admin'} and ${not_admins.length === 1 && not_admins[0] === item.sender ? 'gave up the role' : `took the role from ${list(not_admins)}`}`
  return state(item.type, by)
}

export function callWords(item: Item, name: string, direct: boolean, ended?: string): string {
  const kind = item.video ? 'video call' : 'voice call'
  const started = item.own ? `You started a ${kind}` : `${name} started a ${kind}`
  // People come to a call in a group and leave it again, so nobody missed it.
  if (!direct) return started
  if (ended === 'missed') return `Missed ${kind} from ${name}`
  if (ended === 'unanswered') return `You called, no answer`
  // With minutes, somebody talked: “Decline” was pressed on a second device, a moment after the first one answered.
  if (item.declined_by?.length && !/^\d+$/.test(ended ?? '')) return `${started}, declined`
  if (!ended) return started
  return `${item.own ? 'You' : name} called, ${ended === '0' ? 'less than a minute' : ended === '1' ? '1 minute' : `${ended} minutes`}`
}

/** For the list of chats, which doesn't know more than the last thing that happened. */
export function missedCall({ preview, direct, in_call, mentions }: RoomSummary): string | null {
  if (preview?.content.kind !== 'call' || preview.own || !direct || in_call || !mentions || preview.content.declined_by?.length) return null
  return preview.content.video ? 'Missed video call' : 'Missed voice call'
}
