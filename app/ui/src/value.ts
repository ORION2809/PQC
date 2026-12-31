/** Something that parts of the page show, and that they hear about when it changes. */
export class Store<T> {
  private value: T
  private listeners = new Set<() => void>()
  constructor(value: T) {
    this.value = value
  }
  get = () => this.value
  set = (next: T | ((value: T) => T)) => {
    const value = typeof next === 'function' ? (next as (value: T) => T)(this.value) : next
    if (Object.is(value, this.value)) return
    this.value = value
    this.listeners.forEach((listener) => {
      try {
        listener()
      } catch (error) {
        // React counts how often something changes while it still has other work to do, and after fifty
        // times takes it for a loop without an end. On a busy device a row of news is enough for that.
        // The others still have to hear of this change, and this one hears of it once more in a moment.
        console.warn('Shown a moment later', error)
        setTimeout(() => this.listeners.has(listener) && listener())
      }
    })
  }
  subscribe = (listener: () => void) => {
    this.listeners.add(listener)
    return () => void this.listeners.delete(listener)
  }
}
