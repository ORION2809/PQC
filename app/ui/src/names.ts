/** Names that others chose: made harmless to show, and compared the way eyes compare them. */

/** They change the direction of what stands around them, or can't be seen at all. Not the joiners that emoji and some scripts need. */
export const UNSEEN = /[\u00ad\u061c\u115f\u1160\u180e\u200b\u200e\u200f\u202a-\u202e\u2060-\u206f\u2800\u3164\ufeff\uffa0]/gu
/** More signs on one letter than any script needs, and Burmese needs five. They'd cover what stands above and below. */
const PILED = /((?:[\u200c\u200d]*\p{M}){6})(?:[\u200c\u200d]*\p{M})+/gu

/** The same for longer texts. Some scripts put a few more on one letter there. Several joiners in a row mean no more
 *  than one, and thousands of them would be looked through again from each of them on. */
export const unpiled = (text: string) => text.replace(/([\u200c\u200d])[\u200c\u200d]+/gu, '$1').replace(/((?:[\u200c\u200d]?\p{M}){8})(?:[\u200c\u200d]?\p{M})+/gu, '$1')

/** Nobody reads that far, and going through an endless name again and again would hold up the whole app. */
const LONG = 1000
const cut = (name: string, end = 0) => (name.length > LONG + end ? name.slice(0, LONG) + name.slice(name.length - end) : name)

export const plainName = (name: string) => cut(name).replace(UNSEEN, '').replace(PILED, '$1').replace(/[\s\p{Cc}]+/gu, ' ').trim() || 'No name'

/** Letters of other scripts, and capitals in the size of small letters, that look like these. */
const LOOKS = {
  a: 'аαɑᴀᎪꓮ⍺', b: 'ЬвβʙᏴᏏꓐ', c: 'сϲᴄᏟꓚⲥ', d: 'ԁᴅᎠᏧꓓ', e: 'еёεᴇᎬꓰҽ℮', f: 'ꜰꓝքẝ', g: 'ɡɢցᏀꓖ', h: 'һнʜᎻꓧհᏂ',
  i: 'іιıl1|ӏɪɩǀꓲꓡʟᏞᎥⵏן∣', j: 'јᴊᎫꓙϳ', k: 'кκᴋᏦꓗ', m: 'мᴍᎷꓟ', n: 'пηɴꓠոռ', o: 'оο0σςᴏօჿⲟꓳ०০೦౦', p: 'рρᴘᏢꓑⲣ', q: 'ԛզգ',
  r: 'гʀᎡᏒꓣᴦⲅ', s: 'ѕꜱᏚꓢ', t: 'тτᴛᎢꓔ', u: 'υᴜսʋꓴ', v: 'ѵνᴠᏙꓦ∨', w: 'ԝωᴡᎳꓪա', x: 'хχꓫ×', y: 'уүγʏꓬყɣ', z: 'ᴢᏃꓜ',
}
const LIKE = new Map(Object.entries(LOOKS).flatMap(([letter, all]) => [...all.toLowerCase()].map((one) => [one, letter] as const)))
/** Signs on letters that have none of their own, as in "Ánn". In scripts like Telugu they are what tells names apart.
 *  Before iOS 16.4 a pattern can't look at what stands before it: the whole page wouldn't start there. */
const SIGNS = /([\p{Script=Latin}\p{Script=Greek}\p{Script=Cyrillic}])\p{M}+|\p{Script=Inherited}/gu

/** Dashes, dots, marks and quotes come in many kinds that look the same, and nobody misses one that isn't there. */
const MARKED = '!-/:-@[-`{}~¡§«¶·»¿\u02b9-\u02df\u055a-\u055f\u05be\u05f3\u05f4\u060c\u061b\u061f\u066a-\u066d\u06d4\u0964\u0965\u2010-\u2027\u2030-\u205e\u2212\u3001-\u3003\u3008-\u3011\u3014-\u301f\u30fb\ua4f8-\ua4ff\ufffc\u{1d159}'
const MARKS = new RegExp(`[${MARKED}]`, 'gu')
const WORDS = new RegExp(`[\\s${MARKED}]+`, 'u')
/** Letters that look like one when they stand side by side. */
const pairs = (name: string) => name.replaceAll('rn', 'm').replaceAll('vv', 'w').replaceAll('ci', 'd')

const allRemembered: Map<string, unknown>[] = []
/** They're the names of this person's contacts, and nothing of those stays while the app is locked. */
export const forgetNames = () => allRemembered.forEach((known) => known.clear())

/** The list of chats asks the same of each name whenever one message comes. */
function remembered<T>(look: (name: string) => T) {
  const known = new Map<string, T>()
  allRemembered.push(known)
  return (name: string): T => {
    const seen = known.get(name)
    if (seen !== undefined) return seen
    const now = look(name)
    if (known.size >= 5000) known.clear()
    if (name.length <= 200) known.set(name, now)
    return now
  }
}

/** The same for names that look the same. */
export const fold = remembered((name: string) =>
  pairs([...name.normalize('NFKD').toLowerCase().replace(SIGNS, '$1').replace(/[\p{C}\p{Z}\s\u2800\p{Default_Ignorable_Code_Point}]/gu, '').replace(MARKS, '')].map((one) => LIKE.get(one) ?? one).join('')))

/** What the app and whoever runs the server are called. */
const OFFICIAL = new Set(['You', 'Support', 'Admin', 'Administrator', 'Moderator', 'System', 'Server', 'Security', 'Help'].map(fold))
const NACRE = fold('Nacre')
/** The app's own words about somebody, what stands between several names, and the signs of a check mark. */
const SAID = new Set(['Joined', 'Left', 'Removed', 'Invited', 'Added', 'Blocked', 'Deleted', 'Verified', 'Admin', 'Encrypted'].map(fold))
const BETWEEN = /[,;•|،؛、，；✓✔✅☑🗸]/u
/** A name that looks like nothing, like an address, like the app or its operator, or like a whole sentence: the lines
 *  about who came and went would say something else. */
const passesAsAGroup = remembered((name: string): boolean => {
  const plain = plainName(name)
  const all = fold(name)
  if (!all || OFFICIAL.has(all) || /^@|@.*:/.test(plain) || [...plain].length > 40 || (plain.match(/["“”„]/g)?.length ?? 0) > 1 || plain.includes('。')) return true
  // “Ana Crespo” isn't one.
  if ([name, ...name.split(WORDS)].some((word) => fold(word).startsWith(NACRE))) return true
  // “Mrs. Smith” is no sentence, and neither is “J. R. Smith”.
  const words = plain.split(/\s+/)
  return words.slice(0, -1).some((word) => {
    const bare = word.replace(/[.!?:。！？：]+$/u, '')
    return [...bare].length > 2 && (/[:：]$/.test(word) || (words.length > 2 && bare !== word))
  })
})

/** People with “left” or a comma in their name, too. “Mum, Dad & me” is a usual one for a group, and in “约翰·史密斯” the
 *  dot is a part of it. */
export const passesForMore = (name: string): boolean => passesAsAGroup(name) || saysMore(name)
const saysMore = remembered((name: string): boolean => {
  const plain = plainName(name)
  return BETWEEN.test(plain) || plain.split(/\s+/).some((word) => word === '·' || SAID.has(fold(word)))
})

type Named = { user: string; name: string; group?: boolean }
/** People whose name someone else has too, or whose name passes for more than that. Theirs is shown with their address. */
export function twins(people: Named[]): Set<string> {
  const by = new Map<string, Set<string>>()
  for (const { user, name } of people) by.set(fold(name), (by.get(fold(name)) ?? new Set()).add(user))
  return new Set(people.filter(({ name, group }) => by.get(fold(name))!.size > 1 || (group ? passesAsAGroup : passesForMore)(name)).map(({ user }) => user))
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

/** The web addresses in a text, with where they start. What ends a sentence or stands around an address isn't
 *  part of it: Chinese and Japanese signs too, because nobody writes a space before those. */
// The end of a link as it's written in Markdown, or the next address behind a comma, isn't either. Neither is a
// sign that nobody sees, which comes along when a text is copied.
const ADDRESS = /(?:https?:\/\/|www\.(?=[\p{L}\p{N}]))(?:(?!\]\(|[,;|]https?:\/\/)[^\s\u200b\u200e\u200f\u2060\ufeff<>"“”„«»‹›、。〈〉《》「」『』【】，；：！？（）])+/giu
const EMOJI = /[\p{Extended_Pictographic}\p{Emoji_Modifier}\p{Regional_Indicator}\u200d\ufe0f]/u
/** Emoji that somebody put right behind an address. Where a place is named by one, it follows a slash. */
function withoutEmoji(found: string, all: number) {
  let end = all
  for (;;) {
    const length = /[\udc00-\udfff]/.test(found[end - 1] ?? '') ? 2 : 1
    if (end <= length || !EMOJI.test(found.slice(end - length, end))) return found[end - 1] === '/' ? all : end
    end -= length
  }
}
const PAIRS: Record<string, string> = { ')': '(', ']': '[', '}': '{' }
export function* links(text: string): Generator<{ at: number; link: string; href: string }> {
  for (const { index: at, 0: found } of text.matchAll(ADDRESS)) {
    // Marks that make a word slanted or cross it out elsewhere stand on both sides.
    const slanted = text[at - 1] === '_'
    const left: Record<string, number> = {}
    for (const sign of found) if ('()[]{}'.includes(sign)) left[sign] = (left[sign] ?? 0) + 1
    let end = found.length
    for (; end; end--) {
      end = withoutEmoji(found, end)
      const last = found[end - 1]
      // “github.com/foo’s readme”
      if (last === 's' && /['’]/.test(found[end - 2] ?? '')) continue
      // As in the address of a page about one of several things: …/Nacre_(shell)
      if (PAIRS[last] ? left[last] <= (left[PAIRS[last]] ?? 0) : !(slanted && last === '_') && !/[.,;:!?'’…*`~—–।॥،؛؟۔]/.test(last)) break
      if (PAIRS[last]) left[last]--
    }
    const host = UNTIL_ITS_END.exec(found.slice(0, end))?.[0]
    // What stands right behind a bare address in Chinese, Japanese and Korean isn't part of it, nor do the endings of India or words in Thai. In a path it can be.
    if (host && /^(https?:\/\/)?[^/?#]+$/i.test(host) && !/^[^/?#]*\.\p{L}{2,}/u.test(found.slice(host.length, end))) end = host.length
    const link = found.slice(0, end)
    // The end of another word, or of a mail address.
    const before = [...text.slice(Math.max(0, at - 2), at)].at(-1) ?? ''
    if (/^www/i.test(link) && /[\p{L}\p{N}@./_-]/u.test(before) && !EAST.test(before)) continue
    if (/^(https?:\/\/|www\.)[^/?#]/i.test(link)) yield { at, link, href: /^www/i.test(link) ? `https://${link}` : link.replace(/^https?/i, (scheme) => scheme.toLowerCase()) }
  }
}

/** A long text in parts, to be put behind each other. A line of forty thousand letters without a space
 *  between them would stop the whole window for seconds: a system looks through all of it for each place where
 *  the line could end. Looks and copies the same. No part begins with a sign that belongs to the letter before. */
export const pieces = (text: string): string[] =>
  text.length <= 1000 ? [text] : text.match(/[^]{0,399}\s|[^]{0,399}[^\u200d](?![\p{M}\p{Emoji_Modifier}\u200c\u200d])|[^]{1,400}/gu) ?? [text]

/** A text with a link in it. Signs that turn letters around could make the link look like another one. The
 *  ones that only mark a word, as in Arabic and Hebrew texts, stay. */
export const steady = (text: string) => (/https?:\/\/|www\./i.test(text) ? text.replace(/[\u202a-\u202e\u2066-\u2069]/g, '') : text)

/** Text that stays text where markup is understood. */
export const unmarked = (text: string) => text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')

// Windows gives these to devices.
const RESERVED = /^(con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³])\s*(\.|$)/i
const bytes = (text: string) => new TextEncoder().encode(text).length

/** Windows and others follow what stands in these when their folder is only looked at, also to another computer, and hide what kind they are. */
const LEADS = /\.(lnk|url|scf|pif|library-ms|searchconnector-ms|search-ms|theme|themepack|deskthemepack|website|appref-ms|settingcontent-ms|webloc|inetloc|fileloc|desktop)$/i

/** After these a joiner says how the next letter is written. */
const JOINED = /[\p{Mn}\p{Mc}\p{Script=Arabic}\p{Extended_Pictographic}\p{Emoji_Modifier}\ufe0f]$/u

/** The name that a sender gave a file, without anything that would pick a folder, another computer or a device. */
export function fileName(name: string): string {
  let plain = cut(name, 100).replace(UNSEEN, '').replace(/[\p{Cc}\p{Cs}]/gu, '').replace(/\s+/gu, ' ')
  // Some scripts are misspelt without a joiner, and a family of emoji is three heads. Elsewhere nobody sees it.
  plain = plain.replace(/[\u200c\u200d]+/g, (joiner, at: number) => JOINED.test(plain.slice(Math.max(0, at - 4), at)) && /^[\p{L}\p{Extended_Pictographic}]/u.test(plain.slice(at + joiner.length)) ? joiner[0]! : '')
  plain = plain.split(/[/\\]/).filter((part) => /[^\s.]/.test(part)).at(-1) ?? ''
  plain = plain.replace(/^\s*[a-z]:/i, '').replace(/[<>:"|?*]/g, '_').replace(/%([^%]+)%/g, '_$1_').replace(/^[\s.]+|[\s.]+$/g, '')
  if (RESERVED.test(plain) || /^(desktop\.ini|autorun\.inf|thumbs\.db)$/i.test(plain)) plain = `_${plain}`
  if (LEADS.test(plain)) plain += '.download'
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

const LETTER = /\p{L}/u
const FROM_RIGHT = /[\p{Script=Arabic}\p{Script=Hebrew}\p{Script=Syriac}\p{Script=Thaana}\p{Script=Nko}\p{Script=Adlam}]/u
/** Whether a text is written from right to left, as in Arabic and Hebrew. Its first letter says it. */
export const direction = (text: string | null | undefined) => (FROM_RIGHT.test(LETTER.exec(text ?? '')?.[0] ?? '') ? ('rtl' as const) : undefined)

/** Letters with a stroke are letters of their own, and a phone writes another apostrophe than a computer. */
const ALIKE: Record<string, string> = { ı: 'i', ø: 'o', ł: 'l', đ: 'd', ß: 'ss', æ: 'ae', œ: 'oe', ð: 'd', þ: 'th', '\u2018': "'", '\u2019': "'", '\u02bc': "'", ة: 'ه', ى: 'ي', ی: 'ي', ک: 'ك' }
/** The digits of other scripts stand in a row, from nought to nine. */
const digit = (one: string) => {
  const at = one.codePointAt(0)!
  let nth = 0
  while (nth < 9 && /\p{Nd}/u.test(String.fromCodePoint(at - nth - 1))) nth++
  return String(nth)
}
/** For a search by name: “Jose” finds José, and “istanbul” finds İstanbul. Signs that make another word, as in Hindi, stay. */
export const folded = (text: string) =>
  text.normalize('NFKD').replace(/[\u0300-\u036f\u0640\u064b-\u065f\u0670]/g, '').toLowerCase().replace(/[\u0300-\u036f]/g, '').replace(/[ıøłđßæœðþ\u2018\u2019\u02bcةىیک]/g, (letter) => ALIKE[letter]).replace(/[^\P{Nd}0-9]/gu, digit).normalize('NFC')

/** Whether a name has all the words that somebody typed, in any order. */
export const isCalled = (wanted: string, ...names: (string | null | undefined)[]) => {
  const all = folded(names.filter(Boolean).join(' '))
  return wanted.trim().split(/\s+/).every((word) => all.includes(folded(word)))
}

/** The part of a text where a word stands that was looked for, for a place where only the beginning fits. */
export function around(text: string, query: string): string {
  const bare = (typed: string) => typed.replace(/^[\p{P}\p{S}]+/u, '').replace(/[\p{P}\p{S}]+$/u, '') || typed
  // Somebody can write thousands of words in one message, and two hundred of these. Each word by itself takes long.
  if (text.length > 2000) {
    const pieces = text.match(/[^]{1,1000}(?:\s|$)|[^]{1,1000}/g) ?? [], all = pieces.map(folded)
    const typed = query.trim().split(/\s+/).map((one) => bare(folded(one))).sort((a, b) => b.length - a.length)
    const has = (one: string) => all.findIndex((piece) => piece.includes(one))
    const words = typed.flatMap((one) => [one, ...(one.match(/[\p{L}\p{M}\p{N}]+/gu) ?? [])])
    const at = words.map(has).find((one) => one >= 0) ?? 0
    const found = around(pieces[at] ?? '', query)
    return at && !found.startsWith('…') ? `…${found.trimStart()}` : found
  }
  const parts = text.split(/(\s+)/)
  // Of several, the longest says most: “the dentist”. One of them can stand in the name of a file.
  const typed = query.trim().split(/\s+/).map((one) => bare(folded(one))).sort((a, b) => b.length - a.length)
  let word = typed.find((one) => one && parts.some((part) => hasWord(part, one))) ?? typed[0] ?? ''
  // The search goes by how a word begins. The same letters can stand in the middle of another one before it.
  const find = () => {
    if (!word) return -1
    const at = parts.findIndex((part) => hasWord(part, word))
    return at < 0 ? parts.findIndex((part) => folded(part).includes(word)) : at
  }
  let at = find()
  // “follow-up” finds “follow up” too.
  if (at < 0) {
    word = (word.match(/[\p{L}\p{M}\p{N}]+/gu) ?? []).sort((a, b) => b.length - a.length)[0] ?? ''
    at = find()
  }
  const part = parts[at] ?? ''
  // Chinese, Japanese and Thai have no blanks. There the part begins a few letters before the word.
  if (part.length > 40) {
    const start = parts.slice(0, at).join('').length
    let [from, to] = [0, part.length]
    while (from < to) {
      const middle = (from + to) >> 1
      if (folded(part.slice(0, middle)).includes(word)) to = middle
      else from = middle + 1
    }
    const letters = [...text.slice(0, start + to)].slice(0, -(word.length + 8))
    // Not in the middle of a letter: in Thai, the signs above and below it are characters of their own.
    if (letters.length > 16) return `…${text.slice(letters.join('').length).replace(/^[\p{M}\u200c\u200d\ufe0f\p{Emoji_Modifier}]+/u, '').trimStart()}`
  }
  // Two words before it, if it isn't near the beginning anyway.
  const from = parts.slice(0, Math.max(0, at - 4)).join('').length
  return from > 24 ? `…${text.slice(from).trimStart()}` : text
}

/** What someone wrote, without what surrounds it. In several lines, as in a list or a program, the first one
 *  keeps the spaces it begins with. */
/** Signs without a picture of their own are nothing to read either. */
export const saysNothing = (text: string) => !text.replace(UNSEEN, '').replace(/[\u200c\u200d\ufe00-\ufe0f\p{Cc}]/gu, '').trim()
export const asWritten = (text: string) => saysNothing(text) ? '' : (/\n/.test(text.trim()) ? text.replace(/^(?:[^\S\n]*\n)+/, '').trimEnd() : text.trim())

export type Called = { user: string; names: string[] }
/** The scripts of India, for a pattern: there, what a name is in the sentence stands right behind it. */
export const INDIC = ['Devanagari', 'Bengali', 'Gurmukhi', 'Gujarati', 'Oriya', 'Tamil', 'Telugu', 'Kannada', 'Malayalam', 'Sinhala'].map((one) => `\\p{Script=${one}}`).join('')
const INDIAN = new RegExp(`^[${INDIC}]`, 'u')
const UNTIL_ITS_END = new RegExp(`^.*?\\.[a-z]{2,}(?::\\d+)?(?=[\\p{Script=Han}\\p{Script=Hiragana}\\p{Script=Katakana}\\p{Script=Hangul}\\p{Script=Thai}\\p{Script=Lao}\\p{Script=Khmer}\\p{Script=Myanmar}${INDIC}])`, 'iu')
const EAST = /^[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}]/u
const ENDINGS = /^(님|씨|군|양|선배|쌤|은|는|이|가|을|를|과|와|도|의|께|에게|한테|さん|さま|様|くん|君|ちゃん|先生|氏)/u
/** A keyboard for Chinese or Japanese writes a wide one. */
const plainAt = (text: string) => text.replaceAll('＠', '@')
/** Between these letters nobody writes spaces, so nobody puts one before an “@” either. */
const CLOSE = '\\p{Script=Han}\\p{Script=Hiragana}\\p{Script=Katakana}\\p{Script=Thai}\\p{Script=Lao}\\p{Script=Khmer}\\p{Script=Myanmar}'
const ENDS_CLOSE = new RegExp(`[${CLOSE}]$`, 'u'), ASKED = new RegExp(`(?:^|[^\\p{L}\\p{M}\\p{N}/._-]|[\\ufe0f${CLOSE}])[@＠]([\\p{L}\\p{M}\\p{N}_.'\\u2019\\u02bc\\u200c\\u200d-]*)$`, 'u')
/** The word after an “@” right before the cursor. In many scripts a vowel is a sign of its own (\p{M}). */
export const askedFor = (before: string) => ASKED.exec(before)?.[1]

/** Whether one of its words begins that way, or a part of it in the scripts that have no blanks between them. */
export function hasWord(name: string, word: string) {
  const [all, wanted] = [name, word].map((one) => folded(one).replace(/[\u2019\u02bc]/g, "'"))
  for (let at = all.indexOf(wanted); at >= 0; at = wanted ? all.indexOf(wanted, at + 1) : -1) {
    if (!/[\p{L}\p{M}\p{N}]$/u.test(all.slice(0, at)) || EAST.test(wanted)) return true
  }
  return false
}

/** By name, as people read them, and the same on every device. */
export const byName = (one: string, other: string) => folded(one).localeCompare(folded(other), 'en') || (one < other ? -1 : Number(one > other))

/** What each of them is called in a text that was written before. Whoever changed their name since then stands there
 *  with the older one: that's the word behind an “@” that is left over, if there are as many as there are people.
 *  `answered`: whoever is answered is named without standing in the text. */
export function calledThen(text: string, users: string[], namesOf: (user: string) => string[], answered?: string): Map<string, string> {
  const lower = plainAt(text).toLowerCase()
  const then = new Map<string, string>()
  for (const user of users) {
    const name = namesOf(user).find((one) => one && lower.includes(`@${one.toLowerCase()}`))
    if (name) then.set(user, name)
  }
  const others = users.filter((user) => !then.has(user) && user !== answered)
  if (!others.length) return then
  const known = [...then.values()].map((name) => name.toLowerCase())
  const left = [...plainAt(text).matchAll(/(^|[^\p{L}\p{M}\p{N}/])@([\p{L}\p{M}\p{N}_.-]*[\p{L}\p{M}\p{N}_])/gu)]
    .filter(({ index, 1: before }) => !known.some((name) => lower.startsWith(name, index + before.length + 1)))
    .map(([, , word]) => word)
  const words = [...new Set(left)]
  others.forEach((user, at) => { if (words.length === others.length) then.set(user, words[at]) })
  return then
}

/**
 * Whom a text mentions: whoever was picked from the list, and whoever is written out as they're
 * called. A name that two people have says nothing, unless one of them was picked.
 */
export function mentionedIn(text: string, picked: Called[], people: Called[]): string[] {
  const whose = new Map<string, Set<string>>()
  const learn = (all: Called[], known: ReadonlySet<string>) => {
    for (const { user, names } of all) {
      for (const name of new Set(names.map((one) => one.normalize('NFC').toLowerCase()))) {
        if (name && !known.has(name)) whose.set(name, (whose.get(name) ?? new Set()).add(user))
      }
    }
  }
  learn(picked, new Set())
  const chosen = new Set(whose.keys())
  learn(people, chosen)
  for (const [name, users] of whose) if (users.size > 1 && !chosen.has(name)) whose.delete(name)
  // “@Jonas” isn't Jo.
  const names = [...whose.keys()].sort((a, b) => b.length - a.length)
  // In Korean and Japanese the polite ending, and what a name is in the sentence, stand right behind it.
  // In India too, and there nothing but the list says where the name ends.
  const ends = (name: string, rest: string) =>
    !/^[\p{L}\p{M}\p{N}]/u.test(rest) || (INDIAN.test(rest) && (!INDIAN.test(name.at(-1)!) || chosen.has(name))) || (EAST.test(rest) && (!EAST.test(name.at(-1)!) || chosen.has(name) || ENDINGS.test(rest)))
  const found = new Set<string>()
  const lower = plainAt(text).normalize('NFC').toLowerCase()
  for (let at = lower.indexOf('@'); at >= 0; at = lower.indexOf('@', at + 1)) {
    // In Chinese, Japanese and Thai there's no space before it.
    const before = lower.slice(Math.max(0, at - 2), at)
    // Many addresses name an account that way: youtube.com/@sam
    if (before.endsWith('/') && /\S*[.:]\S*$/.test(lower.slice(Math.max(0, at - 200), at))) continue
    if (/[\p{L}\p{M}\p{N}]$/u.test(before) && !ENDS_CLOSE.test(before)) continue
    const name = names.find((one) => lower.startsWith(one, at + 1) && ends(one, lower.slice(at + 1 + one.length, at + 7 + one.length)))
    whose.get(name ?? '')?.forEach((user) => found.add(user))
    // Somebody can be called “Ann, can you”. Whoever was picked hears of it all the same.
    const also = name && !chosen.has(name) && names.find((one) => chosen.has(one) && name.startsWith(one) && /^[^\p{L}\p{M}\p{N}\s]/u.test(name.slice(one.length)))
    if (also) whose.get(also)!.forEach((user) => found.add(user))
  }
  return [...found]
}
