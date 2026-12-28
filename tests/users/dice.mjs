// Chance that can be repeated: the same seed gives the same choices.
export class Dice {
  constructor(seed) {
    let hash = 1779033703 ^ String(seed).length
    for (const letter of String(seed)) hash = Math.imul(hash ^ letter.codePointAt(0), 3432918353), hash = (hash << 13) | (hash >>> 19)
    this.state = hash >>> 0
  }
  next() {
    let t = (this.state = (this.state + 0x6d2b79f5) >>> 0)
    t = Math.imul(t ^ (t >>> 15), t | 1)
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61)
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
  chance(share) { return this.next() < share }
  between(low, high) { return low + Math.floor(this.next() * (high - low + 1)) }
  pick(list) { return list[Math.floor(this.next() * list.length)] }
  /** One of `[thing, weight]`. */
  weigh(list) {
    let at = this.next() * list.reduce((sum, [, weight]) => sum + weight, 0)
    for (const [thing, weight] of list) if ((at -= weight) < 0) return thing
    return list.at(-1)?.[0]
  }
}
export const wait = (ms) => new Promise((done) => setTimeout(done, ms))
/** Try until it gives something. Null when the time is over. */
export async function until(test, ms = 20_000, pause = 200) {
  for (const end = Date.now() + ms; ; await wait(pause)) {
    const got = await test().catch(() => null)
    if (got) return got
    if (Date.now() > end) return null
  }
}
