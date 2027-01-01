/** Which frames of a call were heard and seen already. */

/** Of each stream. That is over 20 seconds of sound. */
const KEPT = 1024
/** Clocks of 32 bits that start again at zero. */
const later = (a: number, b: number) => ((a - b) | 0) > 0

/** What one sender has sent with one key. A frame counts once, and not when it is far older than the newest. */
class Heard {
  private numbers = new Set<number>()
  private oldest: number | null = null
  /** True the first time. */
  first(time: number, count: number): boolean {
    const number = time * 65_536 + count
    if (this.numbers.has(number) || (this.oldest !== null && !later(time, this.oldest))) return false
    this.numbers.add(number)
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
  first({ stream, time, count }: Stamp): boolean {
    let heard = this.streams.get(stream)
    if (!heard) this.streams.set(stream, (heard = new Heard()))
    return heard.first(time, count)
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
