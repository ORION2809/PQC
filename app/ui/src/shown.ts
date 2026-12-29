import type { RoomSummary } from './types'

const GONE = ['deleted', 'disappeared', 'blocked', 'unprotected']

/** Has what a notification said been read, also on another device, or been taken back? Then it goes. */
export const hasPassed = (shownAt: number, room?: Pick<RoomSummary, 'invited' | 'unread' | 'at' | 'preview'>) =>
  !room || (!room.invited && (room.unread === 0 || (room.at ?? 0) < shownAt || GONE.includes(room.preview?.content.kind ?? '')))
