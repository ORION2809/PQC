import { people, shortName } from './format'
import { direction, plainName, twins } from './names'
import type { RoomSummary } from './types'

/** The chats that are called like another one, by whom or what they're with. And those whose name the engine knows from somebody in a group. */
export const sameNames = (list: RoomSummary[]) => {
  const same = twins(list.filter((room) => !room.invited).map((room) => ({ user: room.contact ?? room.id, name: room.name, group: !room.contact })))
  for (const room of list) if (room.twin) same.add(room.contact ?? room.id)
  return same
}

/** What tells a chat apart from another one with that name. */
export const whose = (room: RoomSummary | undefined) => (room ? room.contact ?? (room.with?.length ? `Group with ${room.with.map(plainName).join(', ')}${room.people - 1 > room.with.length ? ` and ${room.people - 1 - room.with.length} more` : ''}` : `Group, ${people(room.people)}`) : '')

/** Whose words these are, where they stand alone. In a chat for two that's clear. Otherwise anyone could begin with somebody else's name. */
export function wrote(room: RoomSummary | undefined, by: { sender?: string; name?: string | null; twin?: boolean }, own = false, words?: string | null): string {
  if (own) return 'You: '
  if (room?.direct) return ''
  const who = `${by.name ?? shortName(by.sender ?? '')}${by.twin ? ` (${by.sender})` : ''}: `
  // A number right behind a name from the right would change places with it.
  return direction(who) && !direction(words) ? `${who}\u200e` : who
}
