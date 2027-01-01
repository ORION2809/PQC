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

/** What someone does in a chat arrives there in the order in which they did it. */
const SAID = new Set(['timeline.send', 'timeline.send_file', 'timeline.edit'])
/** What switches something on and off. The engine tries these again when an answer gets lost, and an old
 *  “on” that comes after the “off” would undo it. */
const SET = new Set(['rooms.pin', 'rooms.mute', 'rooms.archive', 'rooms.mark_unread', 'rooms.change', 'rooms.set_role', 'people.block', 'account.set_profile', 'account.set_receipts', 'trust.rename_device'])

/** Commands with the same queue go one after the other, and all others at once. */
export function queueOf(command: string, args: { room?: string; user?: string; device?: string; event?: string | null; transaction?: string | null; key?: string }): string | null {
  // A picture can take a minute, and how long messages stay doesn't wait for that.
  if (command === 'rooms.change') return [command, args.room ?? '', ...Object.keys(args).filter((one) => one !== 'room' && one !== 'mime').sort()].join(' ')
  if (SET.has(command)) return [command, args.room ?? '', args.user ?? args.device ?? ''].join(' ')
  if (!args.room) return null
  if (SAID.has(command)) return args.room
  // Taking a reaction back waits for the server. Nothing else waits for that, no other reaction either.
  if (command === 'timeline.react') return `react ${args.room} ${args.event ?? args.transaction ?? ''} ${args.key ?? ''}`
  // “Writes …” that comes after the message would stand there for half a minute.
  if (command === 'timeline.typing') return `typing ${args.room}`
  // Drafts have a queue of their own: they're saved while a message is still on its way.
  return command === 'timeline.save_draft' ? `draft ${args.room}` : null
}
