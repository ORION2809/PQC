/** Which frames of a call were heard and seen already. */

/** Of each stream. That is over 20 seconds of sound. */
const KEPT = 1024
/** Clocks of 32 bits that start again at zero. */
const later = (a: number, b: number) => ((a - b) | 0) > 0
/** Steps of them in a second, for pictures and for sound. */
const RATES = [90_000, 48_000]
const HOUR = 60 * 60 * 1000

/** What one sender has sent with one key. A frame counts once, and not when it is far older than the newest. */
class Heard {
  private numbers = new Set<number>()
  private oldest: number | null = null
  /** The last one that counted, and when that was. */
  private last: [time: number, at: number] | null = null
  /** After half a turn of its clock, 6.6 hours for a picture, what comes next looks older than all before. Its clock has
   *  gone on meanwhile, though, and that tells it from something old that is passed on once more. These are its steps in
   *  a second, once it was away for so long: from then on something old can look newer, and has to fit as well. */
  private rate: number | null = null
  private fits(rate: number, time: number, now: number): boolean {
    const [then, at] = this.last!
    return Math.abs((time - then - Math.round(((now - at) / 1000) * rate)) | 0) < 60 * rate
  }
  /** True the first time. */
  first(time: number, count: number, now: number): boolean {
    const number = time * 65_536 + count
    if (this.last && this.oldest !== null && !later(time, this.oldest) && now - this.last[1] >= HOUR) {
      const rate = RATES.find((one) => this.fits(one, time, now))
      if (!rate) return false
      this.rate = rate
      this.numbers.clear()
      this.oldest = (time - 1) >>> 0
      this.last = [time, now]
    }
    if (this.rate && !this.fits(this.rate, time, now)) return false
    if (this.numbers.has(number) || (this.oldest !== null && !later(time, this.oldest))) return false
    this.numbers.add(number)
    if (!this.last || later(time, this.last[0])) this.last = [time, now]
    if (this.numbers.size > KEPT) {
      const [gone] = this.numbers
      this.numbers.delete(gone)
      const then = Math.floor(gone / 65_536)
      if (this.oldest === null || later(then, this.oldest)) this.oldest = then
    }
    return true
  }
}

export type Stamp = { stream: string; time: number; count: number }

/** What the sender wrote behind an encrypted frame: 4 bytes each for stream, time and time less count, then 12 and the key's number. */
export function stampOf(data: ArrayBuffer): Stamp | null {
  if (data.byteLength < 14) return null
  const end = new DataView(data, data.byteLength - 14)
  if (end.getUint8(12) !== 12) return null
  const time = end.getUint32(4)
  return { stream: `${end.getUint32(0)} ${end.getUint8(13)}`, time, count: (time - end.getUint32(8)) & 0xffff }
}

/** Whether LiveKit finds in a frame what its number is made from. */
export function canBeNumbered(frame: unknown): boolean {
  return Number.isFinite((frame as { timestamp?: unknown }).timestamp)
}

/** One for each person in the call. */
export class Once {
  private streams = new Map<string, Heard>()
  /** Nothing opens with this key any more. Another one gets its number after sixteen, and hours later the old times would
   *  look like ones that are still to come: nothing of that person would be heard. */
  forget(key: number) {
    for (const stream of [...this.streams.keys()]) if (stream.endsWith(` ${key}`)) this.streams.delete(stream)
  }
  first({ stream, time, count }: Stamp, now = Date.now()): boolean {
    let heard = this.streams.get(stream)
    if (!heard) this.streams.set(stream, (heard = new Heard()))
    return heard.first(time, count, now)
  }
}

/** What another worker knew, as it comes over from there: the same, but only its contents. */
export function onceMore(before: Map<string, Once>): Map<string, Once> {
  const all = new Map<string, Once>()
  for (const [person, { streams }] of before as unknown as Map<string, { streams: Map<string, object> }>) {
    const heard = [...streams].map(([stream, one]) => [stream, Object.assign(new Heard(), one)] as const)
    all.set(person, Object.assign(new Once(), { streams: new Map(heard) }))
  }
  return all
}
