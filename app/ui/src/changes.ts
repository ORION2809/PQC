import type { Item } from './types'

export type Change =
  | { op: 'append' | 'reset'; items: Item[] }
  | { op: 'insert' | 'set'; at: number; item: Item }
  | { op: 'remove'; at: number }
  | { op: 'truncate'; length: number }

const real = (item: Item) => Boolean(item && typeof item === 'object')
const within = (at: number, end: number) => Number.isInteger(at) && at >= 0 && at <= end

/** The list after these changes. One that doesn't fit the list is left out. */
export function changed(before: Item[], changes: Change[]): Item[] {
  let items = before.slice()
  for (const change of changes) {
    const last = items.length - 1
    if ('items' in change) items = [...(change.op === 'reset' ? [] : items), ...change.items.filter(real)]
    else if ('length' in change) items.length = within(change.length, items.length) ? change.length : items.length
    else if (!('item' in change)) within(change.at, last) && items.splice(change.at, 1)
    else if (!real(change.item)) continue
    else if (change.op === 'set') within(change.at, last) && items.splice(change.at, 1, change.item)
    else within(change.at, last + 1) && items.splice(change.at, 0, change.item)
  }
  return items
}
