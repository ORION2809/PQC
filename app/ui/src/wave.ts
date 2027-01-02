/** How loud it was while somebody spoke, and when that was heard, in milliseconds since the beginning. */
export type Level = { at: number; level: number }

/**
 * The bars of a voice message, each for the same share of its time. A window that nobody sees is woken only once a
 * second, so how many levels there are says nothing about how long that part was.
 */
export function waveOf(levels: Level[], duration: number, most = 60): number[] {
  const bars: number[] = []
  const all = Math.min(most, levels.length)
  let next = 0
  for (let bar = 0; bar < all; bar++) {
    const ends = bar === all - 1 ? Infinity : (Math.max(1, duration) * (bar + 1)) / all
    let loudest = -1
    for (; next < levels.length && levels[next].at <= ends; next++) loudest = Math.max(loudest, levels[next].level)
    // Nothing was heard of this part: it goes on as it was.
    bars.push(loudest < 0 ? bars.at(-1) ?? 0 : loudest)
  }
  return bars
}
