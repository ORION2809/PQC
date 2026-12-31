import type { AppState } from './types'

/** Then nothing of a chat stays in memory here. */
export const CLOSED = ['locked', 'signed_out', 'needs_password']

/** Also while an account waits for its password: whoever gives that would have everything that's here. */
export const canLock = (state: AppState) =>
  state.has_passcode && Boolean(state.user_id ?? state.account) && state.phase !== 'locked'
