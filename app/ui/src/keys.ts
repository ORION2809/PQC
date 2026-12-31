/** The keys that people in a call sent, the newest last. `made` is when this device made its own. */
export type Key = { call: string; identity: string; index: number; key: string; made?: number }

/** An identity is a person and one of their devices. */
export const userOf = (identity: string) => identity.split('|')[0]

/** One person's keys are never kept at the cost of someone else's, or an old key of theirs would be forgotten here
 *  and not taken away when they have a new one. */
const MOST = 32

/** With a new key. It takes the place of the one that the same device had under this number. */
export function withKey(known: Key[], key: Key): Key[] {
  const others = known.filter((one) => one.identity !== key.identity || one.index !== key.index)
  const theirs = others.filter((one) => userOf(one.identity) === userOf(key.identity))
  const gone = new Set(theirs.slice(0, Math.max(0, theirs.length + 1 - MOST)))
  return [...others.filter((one) => !gone.has(one)), key]
}

/** What a new connection is given after the ticket's own key. The last own key that is set is the one that this device
 *  sends with, so an older one mustn't be among them: somebody who was taken out since would have it. */
export function beside(known: Key[], own: Key) {
  const all = known.filter((one) => one.call === own.call)
  const newer = all.filter((one) => one.identity === own.identity && (one.made ?? 0) > (own.made ?? 0))
  return [...all.filter((one) => one.identity !== own.identity), ...newer.sort((a, b) => (a.made ?? 0) - (b.made ?? 0))]
}

/** All that the same device sent before this one, also when it has sent newer ones since. */
export function older(known: Key[], than: Key) {
  return known.slice(0, Math.max(0, known.indexOf(than))).filter((one) => one.identity === than.identity && one.call === than.call)
}
