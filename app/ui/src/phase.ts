import type { AppState } from './types'

/** Then nothing of a chat stays in memory here. */
export const CLOSED = ['locked', 'signed_out', 'needs_password']

/** Also while an account waits for its password: whoever gives that would have everything that's here. */
export const canLock = (state: AppState) =>
  state.has_passcode && Boolean(state.user_id ?? state.account) && state.phase !== 'locked'

/** After how many minutes without use the app can lock. */
export const LOCKS_AFTER: Record<number, string> = { 1: '1 minute', 5: '5 minutes', 15: '15 minutes', 60: '1 hour' }
/** What is written down on a computer can be changed there, and a very long time would keep the app open for good. */
export const locksAfter = (minutes: unknown) => (typeof minutes === 'number' && Object.hasOwn(LOCKS_AFTER, minutes) ? minutes : 5)
