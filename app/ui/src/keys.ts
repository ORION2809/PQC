/** The keys that people in a call sent, the newest last. */
export type Key = { call: string; identity: string; index: number; key: string }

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
