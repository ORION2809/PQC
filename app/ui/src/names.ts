/** Names that others chose: made harmless to show and to save under. */

/** They change the direction of what stands around them, or can't be seen at all. Not the joiners that emoji and some scripts need. */
const UNSEEN = /[\u00ad\u061c\u115f\u1160\u180e\u200b\u200e\u200f\u202a-\u202e\u2060-\u206f\u3164\ufeff\uffa0]/gu

export const plainName = (name: string) => name.replace(UNSEEN, '').replace(/[\s\p{Cc}]+/gu, ' ').trim() || 'No name'

// Windows gives these to devices.
const RESERVED = /^(con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³])\s*(\.|$)/i
const bytes = (text: string) => new TextEncoder().encode(text).length

/** The name that a sender gave a file, without anything that would pick a folder, another computer or a device. */
export function fileName(name: string): string {
  let plain = name.replace(UNSEEN, '').replace(/[\u200c\u200d\p{Cc}\p{Cs}]/gu, '').replace(/\s+/gu, ' ')
  plain = plain.split(/[/\\]/).filter((part) => /[^\s.]/.test(part)).at(-1) ?? ''
  plain = plain.replace(/^\s*[a-z]:/i, '').replace(/[<>:"|?*]/g, '_').replace(/^[\s.]+|[\s.]+$/g, '')
  if (RESERVED.test(plain)) plain = `_${plain}`
  if (bytes(plain) > 180) {
    // The end stays, because it says what kind of file it is.
    const [start, end] = [[...plain].slice(0, 180), [...plain].slice(-20).join('')]
    while (bytes(start.join('')) > 180 - 3 - bytes(end)) start.pop()
    plain = `${start.join('').trimEnd()}…${end}`
  }
  return plain || 'File'
}

/** What the engine passes on holds names in many places, always under a key that ends in "name". */
export function tidy<T>(value: T): T {
  if (Array.isArray(value)) value.forEach(tidy)
  else if (value && typeof value === 'object') {
    const all = value as Record<string, unknown>
    for (const [key, one] of Object.entries(all)) {
      if (typeof one !== 'string') tidy(one)
      else if (key === 'name' && 'source' in all) all[key] = fileName(one)
      else if (/(^|_)name$/.test(key)) all[key] = one && plainName(one)
    }
  }
  return value
}
