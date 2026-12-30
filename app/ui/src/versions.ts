/** Whether one version stands above the other. Anything that isn’t three numbers doesn’t. */
export function isNewer(one: string, than: string) {
  const [a, b] = [one, than].map((text) => /^(\d{1,6})\.(\d{1,6})\.(\d{1,6})$/.exec(text)?.slice(1).map(Number))
  if (!a || !b) return false
  const at = a.findIndex((part, index) => part !== b[index])
  return at >= 0 && a[at] > b[at]
}
