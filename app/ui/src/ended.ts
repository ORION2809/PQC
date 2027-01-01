import type { Item } from './types'

const goesIn = (item: Item) => !item.empty
export const goesInOrOut = (item: Item) => item.kind === 'state' && Boolean(item.type?.endsWith('call.member'))

/**
 * How each call in the chat ended: 'missed', 'unanswered', or how many minutes it took. A call that
 * goes on isn't in the answer. Who goes into a call or leaves it writes that into the chat, though
 * nobody sees it there.
 *
 * Two people can call each other at the same moment. Both devices write that into the chat, and then
 * meet in one of the two calls. Of the two notes, the first is 'met' and doesn't show.
 */
export function howCallsEnded(items: Item[], me: string, goingOn: boolean, direct = false): Map<string, string> {
  const ended = new Map<string, string>()
  let end = items.length
  const met = (at: number) => {
    const call = items[at]
    if (!direct || call.declined_by?.length) return -1
    for (let before = at - 1; before >= 0 && call.at - items[before].at < 10_000; before--) {
      const first = items[before]
      if (first.kind !== 'call') continue
      // The first one had given up by then, and this is another call: the other one calls back.
      const gaveUp = items.slice(before + 1, at).some((item) => goesInOrOut(item) && item.empty && item.sender === first.sender)
      return first.own !== call.own && !first.declined_by?.length && !gaveUp ? before : -1
    }
    return -1
  }
  for (let at = items.length - 1; at >= 0; at--) {
    const call = items[at]
    if (call.kind !== 'call') continue
    const last = end === items.length
    const other = met(at)
    const moves = items.slice((other < 0 ? at : other) + 1, end).filter(goesInOrOut)
    // Also whoever called first went in a moment before the note of it.
    for (let before = other - 1; before >= 0 && items[before].kind !== 'call' && items[other].at - items[before].at < 10_000; before--) {
      if (goesInOrOut(items[before]) && goesIn(items[before])) moves.unshift(items[before])
    }
    // Whoever calls goes in a moment before the note of it. That belongs to the next call, and isn't an answer to this one.
    const next = items[end]
    while (direct && next && moves.length && goesIn(moves.at(-1)!) && moves.at(-1)!.sender === next.sender && next.at - moves.at(-1)!.at < 10_000) moves.pop()
    end = other < 0 ? at : other
    if (other >= 0) {
      ended.set(items[other].id, 'met')
      at = other
    }
    if (last && goingOn) continue
    if (other >= 0) {
      // They talked from when the second one was in it.
      const [mine, theirs] = [moves.find((move) => goesIn(move) && move.sender === me), moves.find((move) => goesIn(move) && move.sender !== me)]
      if (mine && theirs) ended.set(call.id, String(Math.max(0, Math.round((moves.at(-1)!.at - Math.max(mine.at, theirs.at)) / 60_000))))
      continue
    }
    // Their app can have been closed in the call before. The server takes them out of that one later, and nobody has answered this one.
    const answered = moves.find((move) => goesIn(move) && (call.own ? move.sender !== me : move.sender === me))
    if (answered) ended.set(call.id, String(Math.max(0, Math.round((moves.at(-1)!.at - answered.at) / 60_000))))
    else if (!call.declined_by?.length) ended.set(call.id, call.own ? 'unanswered' : 'missed')
  }
  return ended
}
