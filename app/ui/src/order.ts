/** What the engine says of when it looked: which engine it was, and the number of the look. */
export type Order = [engine: number, look: number]

/** Some looks take seconds, on a slow line, and one that was begun earlier can come later. It knows
 *  less than what is on the screen. After a restart the engine counts from the beginning. */
export function inOrder() {
  let newest: Order | undefined
  return {
    isNews(order?: Order) {
      if (!order) return true
      if (newest && order[0] === newest[0] && order[1] < newest[1]) return false
      newest = order
      return true
    },
    forget() { newest = undefined },
  }
}
