/** Of those who don't count, no more than so many are told about: new names cost nothing. */
const MOST = 3

/**
 * Who was there for longer than that, added up over the call, and wasn't told about yet. `there` are the ones who
 * don't belong, by their address, and `members` those who are in the call. One of these with one more device has
 * the keys on it, so that is said once about each of them, however many strangers there were before.
 */
export function whoStays(patience: number) {
  const spent = new Map<string, number>()
  const told = new Set<string>()
  let strangers = 0
  return (there: Set<string>, members: Set<string>, passed: number) => {
    // It's forgotten as slowly as it adds up.
    for (const [one, time] of spent) if (!there.has(one)) spent.set(one, Math.max(0, time - passed))
    for (const one of there) spent.set(one, (spent.get(one) ?? 0) + passed)
    for (const [user, time] of spent) {
      const isIn = members.has(user)
      // Somebody can come into the call after they were told about as a stranger.
      const name = `${isIn} ${user}`
      if (time <= patience || told.has(name)) continue
      told.add(name)
      if (isIn || strangers++ < MOST) return { user, isIn }
    }
  }
}
