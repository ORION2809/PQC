/** Names that others chose: made harmless to show, and compared the way eyes compare them. */

/** They change the direction of what stands around them, or can't be seen at all. Not the joiners that emoji and some scripts need. */
const UNSEEN = /[\u00ad\u061c\u115f\u1160\u180e\u200b\u200e\u200f\u202a-\u202e\u2060-\u206f\u3164\ufeff\uffa0]/gu

export const plainName = (name: string) => name.replace(UNSEEN, '').replace(/[\s\p{Cc}]+/gu, ' ').trim() || 'No name'

/** Letters of other scripts that look like these. */
const LOOKS = { a: 'аαɑ', b: 'Ьвβ', c: 'сϲ', d: 'ԁ', e: 'еёε', h: 'һн', i: 'іιıl1|', j: 'ј', k: 'кκ', m: 'м', n: 'пη', o: 'оοо0σ', p: 'рρ', q: 'ԛ', s: 'ѕ', t: 'тτ', u: 'υ', v: 'ѵν', w: 'ԝω', x: 'хχ', y: 'уүγ' }
const LIKE = new Map(Object.entries(LOOKS).flatMap(([letter, all]) => [...all].map((one) => [one, letter] as const)))

/** The same for names that look the same. */
export const fold = (name: string) =>
  [...name.normalize('NFKD').toLowerCase().replace(/[\u0300-\u036f\p{C}\p{Z}\s\u115f\u1160\u3164]/gu, '')].map((one) => LIKE.get(one) ?? one).join('')

type Named = { user: string; name: string }
/** People whose name someone else has too, or whose name looks like an address. Theirs is shown with their address. */
export function twins(people: Named[]): Set<string> {
  const by = new Map<string, Set<string>>()
  for (const { user, name } of people) by.set(fold(name), (by.get(fold(name)) ?? new Set()).add(user))
  return new Set(people.filter(({ name }) => by.get(fold(name))!.size > 1 || /^@|@.*:/.test(name)).map(({ user }) => user))
}

/** Where a link really goes, when its text could make someone think of another place. */
export function elsewhere(link: string): { host: string; href: string } | null {
  const plain = link.replace(UNSEEN, '')
  try {
    const { host, href, username, password } = new URL(plain)
    const shown = /^https?:\/\/([^/?#\\]*)/i.exec(plain)?.[1].toLowerCase()
    return plain !== link || username || password || shown?.replace(/:(80|443)$/, '') !== host ? { host, href } : null
  } catch {
    return null
  }
}

/** A text with a link in it. Signs that turn letters around could make the link look like another one. The
 *  ones that only mark a word, as in Arabic and Hebrew texts, stay. */
export const steady = (text: string) => (/https?:\/\//.test(text) ? text.replace(/[\u202a-\u202e\u2066-\u2069]/g, '') : text)

/** Text that stays text where markup is understood. */
export const unmarked = (text: string) => text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')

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
