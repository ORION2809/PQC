/** Reads what pictures and videos say about themselves, without drawing them. */

type Size = { width: number; height: number }
const view = (bytes: Uint8Array) => new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
const letters = (bytes: Uint8Array, at: number, count = 4) => String.fromCharCode(...bytes.subarray(at, at + count))

export type Kind = 'jpeg' | 'png' | 'gif' | 'webp' | 'bmp' | 'heif' | 'tiff' | 'svg' | 'mp4' | 'webm' | null

/** By its first bytes, because a name or a type can say anything. */
export function kindOf(bytes: Uint8Array): Kind {
  const start = letters(bytes, 0, 12)
  if (start.startsWith('\xff\xd8\xff')) return 'jpeg'
  if (start.startsWith('\x89PNG\r\n\x1a\n')) return 'png'
  if (/^GIF8[79]a/.test(start)) return 'gif'
  if (/^RIFF....WEBP/s.test(start)) return 'webp'
  if (/^BM....\0\0\0\0/s.test(start)) return 'bmp'
  if (/^(II\*\0|MM\0\*|II\+\0|MM\0\+)/.test(start)) return 'tiff'
  if (start.startsWith('\x1aE\xdf\xa3')) return 'webm'
  // A size comes first. A text can begin with “The free …”.
  if (/^(....ftyp|[\0\x01]...(moov|mdat|wide|free|skip))/s.test(start)) return /^(avi[fs]|he[iv]\w|mif1|msf1)/.test(letters(bytes, 8)) ? 'heif' : 'mp4'
  return /^(\xef\xbb\xbf)?\s*((<\?xml|<!DOCTYPE svg)[^>]*>\s*|<!--[^]*?-->\s*)*<svg\b/i.test(letters(bytes, 0, 1024)) ? 'svg' : null
}

/** Pictures and films that no device here shows, and that can say where they were made all the same: a raw one from a Fuji,
 *  JPEG XL, JPEG 2000, AVI. The system doesn't always know their endings. */
export function unreadable(bytes: Uint8Array): 'image' | 'video' | null {
  const start = letters(bytes, 0, 16)
  if (/^RIFF....AVI /s.test(start)) return 'video'
  return /^(FUJIFILMCCD-RAW|\xff\x0a|\xff\x4f\xff\x51|\0\0\0\x0c(JXL|jP) {1,2}\r\n)/.test(start) ? 'image' : null
}

/** How large a picture gets when it's drawn. Null when that isn't clear before drawing it. */
export function sizeOf(bytes: Uint8Array): Size | null {
  try {
    const sizes = measured(bytes).filter(({ width, height }) => width > 0 && height > 0)
    return sizes.length ? { width: Math.max(...sizes.map((one) => one.width)), height: Math.max(...sizes.map((one) => one.height)) } : null
  } catch {
    // It ends too early.
    return null
  }
}

function measured(bytes: Uint8Array): Size[] {
  const data = view(bytes)
  switch (kindOf(bytes)) {
    case 'png':
      return letters(bytes, 12) === 'IHDR' ? [{ width: data.getUint32(16), height: data.getUint32(20) }] : []
    case 'gif': {
      // Each picture in it says where it lies. What reads them makes the whole larger if one doesn't fit.
      const parts = gifParts(bytes, false)
      if (!parts) return []
      const inside = parts.filter((part) => part[0] === 0x2c).map((part) => view(part))
      const across = (at: number, place: number) => inside.reduce((most, part) => Math.max(most, part.getUint16(place, true) + part.getUint16(place + 4, true)), data.getUint16(at, true))
      return [{ width: across(6, 1), height: across(8, 3) }]
    }
    case 'bmp':
      return [data.getUint32(14, true) === 12 ? { width: data.getUint16(18, true), height: data.getUint16(20, true) } : { width: Math.abs(data.getInt32(18, true)), height: Math.abs(data.getInt32(22, true)) }]
    case 'jpeg':
      for (let at = 2; ; ) {
        if (bytes[at] !== 0xff) return []
        while (bytes[at] === 0xff) at++
        const mark = bytes[at++]
        if (mark >= 0xc0 && mark <= 0xcf && ![0xc4, 0xc8, 0xcc].includes(mark)) return [{ width: data.getUint16(at + 5), height: data.getUint16(at + 3) }]
        if (mark === 0xd9 || mark === 0xda) return []
        if (!(mark === 0x01 || (mark >= 0xd0 && mark <= 0xd7))) at += Math.max(2, data.getUint16(at))
      }
    case 'webp': {
      const sizes: Size[] = []
      for (let at = 12; at + 8 <= bytes.length && sizes.length < 3; at += 8 + data.getUint32(at + 4, true) + (data.getUint32(at + 4, true) & 1)) {
        const [name, body] = [letters(bytes, at), at + 8]
        if (name === 'VP8X') sizes.push({ width: 1 + (data.getUint32(body + 4, true) & 0xffffff), height: 1 + (data.getUint32(body + 6, true) >>> 8) })
        if (name === 'VP8 ') sizes.push({ width: data.getUint16(body + 6, true) & 0x3fff, height: data.getUint16(body + 8, true) & 0x3fff })
        if (name === 'VP8L') sizes.push({ width: 1 + (data.getUint32(body + 1, true) & 0x3fff), height: 1 + ((data.getUint32(body + 1, true) >>> 14) & 0x3fff) })
      }
      return sizes
    }
    case 'heif': {
      // Every picture in the file has a box with its size, the parts and the whole.
      const sizes: Size[] = []
      // One that moves has its pictures elsewhere, in any size.
      if (boxes(bytes, 0, bytes.length).some((box) => box.name === 'moov')) return []
      const meta = boxes(bytes, 0, bytes.length).find((box) => box.name === 'meta')
      for (let at = meta?.start ?? bytes.length; at + 16 <= (meta?.end ?? 0); at++) {
        if (bytes[at] === 0x69 && letters(bytes, at) === 'ispe') sizes.push({ width: data.getUint32(at + 8), height: data.getUint32(at + 12) })
      }
      return sizes
    }
    default:
      return []
  }
}

/** The same picture without what a camera or a program wrote about it. Null when that can't be done here. Only for kinds that move, since the others are drawn again. */
export function cleaned(bytes: Uint8Array): Uint8Array<ArrayBuffer> | null {
  try {
    const kind = kindOf(bytes)
    const parts = kind === 'gif' ? gifParts(bytes) : kind === 'png' ? pngParts(bytes) : kind === 'webp' ? webpParts(bytes) : null
    if (!parts) return null
    const all = new Uint8Array(parts.reduce((sum, part) => sum + part.length, 0))
    parts.reduce((at, part) => (all.set(part, at), at + part.length), 0)
    if (kind === 'webp') {
      view(all).setUint32(4, all.length - 8, true)
      if (letters(all, 12) === 'VP8X') all[20] &= ~0x0c
    }
    return all
  } catch {
    return null
  }
}

/** Whether a photo holds more than what is needed to draw it, like the place, or a film behind it. Such a one is drawn anew. */
export function saysMore(bytes: Uint8Array): boolean {
  if (kindOf(bytes) !== 'jpeg') return false
  for (let at = 2; at + 4 <= bytes.length; ) {
    const mark = bytes[at + 1]
    if (bytes[at] !== 0xff) return true
    // From here on it's the picture itself, up to its end.
    if (mark === 0xda) return bytes[bytes.length - 2] !== 0xff || bytes[bytes.length - 1] !== 0xd9 || new TextDecoder('latin1').decode(bytes.subarray(at)).includes('\xff\xd9\xff\xd8') || lettersIn(bytes.subarray(at), 'ftyp')
    const says = letters(bytes, at + 4, 11)
    const plain = mark === 0xe0 ? /^JF(IF|XX)\0/.test(says) : mark === 0xe2 ? says === 'ICC_PROFILE' : mark === 0xee ? says.startsWith('Adobe') : mark !== 0xfe && !(mark >= 0xe0 && mark <= 0xef)
    if (!plain) return true
    at += 2 + view(bytes).getUint16(at + 2)
  }
  return true
}
const lettersIn = (bytes: Uint8Array, words: string) => new TextDecoder('latin1').decode(bytes).includes(words)

const ENDINGS: Partial<Record<Exclude<Kind, null>, string>> = {
  jpeg: 'jpg|jpeg|jpe|jfif', png: 'png|apng', gif: 'gif', webp: 'webp', bmp: 'bmp|dib', heif: 'heic|heif|hif|avif|avifs', tiff: 'tif|tiff', mp4: 'mp4|m4v|mov|m4a|m4b|qt|3gp|3g2|3gpp', webm: 'webm|mkv|weba|mka',
}
/** The name for something that was shown as a picture, a film or a sound. With another ending the system would open it as something else, for example as a program. */
export function shownName(name: string, bytes: Uint8Array): string {
  const kind = kindOf(bytes)
  const endings = kind && ENDINGS[kind]
  // It isn't any of them, so it may be a program behind a small picture of something else.
  if (!endings) return /\.(mp3|mp2|ogg|oga|ogv|opus|wav|flac|aac|amr|caf|aiff?|wma|wmv|avi|mpe?g|mpga|m?ts|m2ts|flv|midi?|wv|ape|dts|aifc|jxl|ico)$/i.test(name) || !/\.[^.\s]+$/.test(name) ? name : `${name}.bin`
  return new RegExp(`\\.(${endings})$`, 'i').test(name) ? name : `${name}.${endings.split('|')[0]}`
}

/** Redrawing one of these would leave its first picture only. */
export function moves(bytes: Uint8Array): boolean {
  const kind = kindOf(bytes)
  if (kind === 'webp') return letters(bytes, 12) === 'VP8X' && Boolean(bytes[20] & 0x02)
  return kind === 'gif' || (kind === 'png' && (pngParts(bytes) ?? []).some((part) => letters(part, 4) === 'acTL'))
}

/** `whole`: as it is meant to be. Some programs leave out its end, and what shows it doesn't mind. */
function gifParts(bytes: Uint8Array, whole = true) {
  const colors = (flags: number) => (flags & 0x80 ? 3 << ((flags & 7) + 1) : 0)
  const blocks = (at: number) => {
    while (bytes[at]) at += bytes[at] + 1
    return at + 1
  }
  let at = 13 + colors(bytes[10])
  const parts = [bytes.subarray(0, at)]
  while (at < bytes.length) {
    const start = at
    if (bytes[at] === 0x3b) return [...parts, bytes.subarray(at, at + 1)]
    if (bytes[at] === 0x2c) at = blocks(at + 11 + colors(bytes[at + 9]))
    else if (bytes[at] === 0x21) at = blocks(at + 2)
    else if (bytes[at] === 0) { at++; continue }
    else return null
    // How long each picture stays, and how often it all repeats. The rest is comments and what programs add.
    if (bytes[start] === 0x2c || bytes[start + 1] === 0xf9 || /^(NETSCAPE2\.0|ANIMEXTS1\.0)$/.test(letters(bytes, start + 3, 11))) parts.push(bytes.subarray(start, at))
  }
  return whole || parts.length < 2 ? null : parts
}

const PNG_PARTS = ['IHDR', 'PLTE', 'tRNS', 'IDAT', 'IEND', 'acTL', 'fcTL', 'fdAT', 'gAMA', 'cHRM', 'sRGB', 'iCCP', 'cICP', 'sBIT', 'bKGD', 'pHYs']
function pngParts(bytes: Uint8Array) {
  const parts = [bytes.subarray(0, 8)]
  for (let at = 8; at + 12 <= bytes.length; ) {
    const end = at + 12 + view(bytes).getUint32(at)
    if (end > bytes.length) return null
    const name = letters(bytes, at + 4)
    if (PNG_PARTS.includes(name)) parts.push(bytes.subarray(at, end))
    if (name === 'IEND') return parts
    at = end
  }
  return null
}

function webpParts(bytes: Uint8Array) {
  const parts = [bytes.subarray(0, 12)]
  for (let at = 12; at + 8 <= bytes.length; ) {
    const size = view(bytes).getUint32(at + 4, true)
    const end = at + 8 + size + (size & 1)
    if (at + 8 + size > bytes.length) return null
    if (['VP8X', 'VP8 ', 'VP8L', 'ALPH', 'ANIM', 'ANMF', 'ICCP'].includes(letters(bytes, at))) parts.push(bytes.subarray(at, end))
    at = end
  }
  return parts
}

type Box = { name: string; at: number; start: number; end: number }
function boxes(bytes: Uint8Array, from: number, to: number): Box[] {
  const found: Box[] = []
  for (let at = from; at + 8 <= to; ) {
    const data = view(bytes)
    let [size, head] = [data.getUint32(at), 8]
    if (size === 1) [size, head] = [Number(data.getBigUint64(at + 8)), 16]
    const end = size === 0 ? to : at + size
    if (size !== 0 && size < head) throw new Error('not a box')
    if (end > to) throw new Error('a box ends outside')
    found.push({ name: letters(bytes, at + 4), at, start: at + head, end })
    at = end
  }
  return found
}

/**
 * Empties the parts of a video that say where, when and with what it was made. Nothing moves, so that it
 * still plays. False when something like that can stand elsewhere, or when it isn't clear.
 */
export function cleanVideo(bytes: Uint8Array): boolean {
  try {
    const kind = kindOf(bytes)
    return kind === 'mp4' ? cleanMp4(bytes) : kind === 'webm' && cleanWebm(bytes)
  } catch {
    return false
  }
}

// What stands in a film anyway. Some cameras write the place into parts of their own, and nobody knows them all.
const FILM_PARTS = 'ftyp styp sidx ssix pdin moov moof mdat mfra wide free skip udta meta uuid'.split(' ')
const MOOV_PARTS = 'mvhd trak iods mvex ctab free skip udta meta uuid'.split(' ')
const TRACK_PARTS = 'tkhd tref trgr edts mdia tapt clip matt load imap txas free skip udta meta uuid'.split(' ')
const MEDIA_PARTS = 'mdhd hdlr minf elng free skip udta meta uuid'.split(' ')
const PIECE_PARTS = ['mfhd', 'traf']
const TRAF_PARTS = 'tfhd tfdt trun sbgp sgpd subs saiz saio senc'.split(' ')

const inTable = (bytes: Uint8Array, media: Box[], name: string) => {
  const within = (all: Box[], one: string) => { const box = all.find(({ name }) => name === one); return box ? boxes(bytes, box.start, box.end) : [] }
  return within(within(media, 'minf'), 'stbl').find((box) => box.name === name)
}

/** Many cameras count the pictures from the time of the day. False when it isn't clear where that stands. */
function withoutClock(bytes: Uint8Array, media: Box[]): boolean {
  const data = view(bytes), sizes = inTable(bytes, media, 'stsz'), long = inTable(bytes, media, 'co64'), places = long ?? inTable(bytes, media, 'stco')
  if (!sizes || !places) return false
  const size = data.getUint32(sizes.start + 4), count = data.getUint32(sizes.start + 8), chunks = data.getUint32(places.start + 4)
  // One number in each place.
  if (size !== 4 && !(size === 0 && count === 1 && data.getUint32(sizes.start + 12) === 4) || count !== chunks) return false
  for (let one = 0; one < chunks; one++) {
    const at = long ? Number(data.getBigUint64(places.start + 8 + 8 * one)) : data.getUint32(places.start + 8 + 4 * one)
    if (at + 4 > bytes.length) return false
    bytes.fill(0, at, at + 4)
  }
  return true
}

/** The name of what packed the pictures, which can be that of the camera. */
function withoutMaker(bytes: Uint8Array, media: Box[]) {
  const kinds = inTable(bytes, media, 'stsd')
  if (kinds) for (const { at, end } of boxes(bytes, kinds.start + 8, kinds.end)) if (at + 82 <= end) bytes.fill(0, at + 50, at + 82)
}

function cleanMp4(bytes: Uint8Array): boolean {
  const known = (all: Box[], parts: string[]) => all.every(({ name }) => parts.includes(name))
  const empty = ({ at, start, end }: Box) => {
    bytes.set([...'free'].map((letter) => letter.charCodeAt(0)), at + 4)
    bytes.fill(0, start, end)
  }
  // The time is in the same place in each of these boxes, twice, and longer in the newer kind.
  const undate = (all: Box[]) => all.filter(({ name }) => ['mvhd', 'tkhd', 'mdhd'].includes(name)).forEach(({ start, end }) => bytes.fill(0, start + 4, Math.min(end, start + (bytes[start] === 1 ? 20 : 12))))
  const about = (all: Box[]) => all.filter(({ name }) => ['udta', 'meta', 'uuid', 'free', 'skip'].includes(name)).forEach(empty)
  const top = boxes(bytes, 0, bytes.length)
  const film = top.find(({ name }) => name === 'moov')
  if (!film || top.filter(({ name }) => name === 'moov').length > 1) return false
  const inside = boxes(bytes, film.start, film.end)
  // An old way to pack this part, which hides what is in it.
  if (inside.some(({ name }) => name === 'cmov')) return false
  if (!known(top, FILM_PARTS) || !known(inside, MOOV_PARTS)) return false
  for (const { start, end } of top.filter(({ name }) => name === 'moof')) {
    const piece = boxes(bytes, start, end)
    if (!known(piece, PIECE_PARTS) || !piece.every(({ name, start, end }) => name !== 'traf' || known(boxes(bytes, start, end), TRAF_PARTS))) return false
  }
  for (const track of inside.filter(({ name }) => name === 'trak')) {
    const parts = boxes(bytes, track.start, track.end)
    about(parts)
    // Some cameras write the place into a track of its own, next to picture and sound.
    const media = parts.find(({ name }) => name === 'mdia')
    const within = media ? boxes(bytes, media.start, media.end) : []
    const kind = within.find(({ name }) => name === 'hdlr')
    if (!media || !kind || !known(parts, TRACK_PARTS) || !known(within, MEDIA_PARTS)) return false
    const holds = letters(bytes, kind.start + 8)
    const says = new TextDecoder('latin1').decode(bytes.subarray(media.start, media.end))
    if (!['vide', 'soun', 'tmcd'].includes(holds) && !(holds === 'meta' && /mebx/.test(says) && !/location|gps/i.test(says))) return false
    if (holds === 'tmcd' && (top.some(({ name }) => name === 'moof') || !withoutClock(bytes, within))) return false
    if (holds === 'vide') withoutMaker(bytes, within)
    undate(parts)
    undate(within)
    about(within)
    // The name that a camera or a program gives to a track.
    bytes.fill(0, Math.min(kind.end, kind.start + 24), kind.end)
  }
  undate(inside)
  about(inside)
  about(top)
  return true
}

function cleanWebm(bytes: Uint8Array): boolean {
  const number = (at: number, keep: boolean) => {
    const length = Math.clz32(bytes[at]) - 23
    if (length > 8) throw new Error('not a number')
    let value = keep ? bytes[at] : bytes[at] & (0xff >> length)
    let open = (bytes[at] & (0xff >> length)) === 0xff >> length
    for (let next = 1; next < length; next++) {
      value = value * 256 + bytes[at + next]
      open &&= bytes[at + next] === 0xff
    }
    return { value, next: at + length, open }
  }
  const [SEGMENT, CLUSTER, TAGS, ATTACHMENTS, CHAPTERS] = [0x18538067, 0x1f43b675, 0x1254c367, 0x1941a469, 0x1043a770]
  const [INFO, TRACKS, TRACK] = [0x1549a966, 0x1654ae6b, 0xae]
  // A title, a name, a date, names of files, and a sum over what is changed here.
  const SAYS = [0x7ba9, 0x536e, 0x4461, 0x7384, 0x3c83ab, 0x3e83bb, 0xbf]
  const PROGRAMS = [0x4d80, 0x5741]
  /** An empty space as long as before. */
  const empty = (at: number, end: number) => {
    const room = end - at
    if (room < 2) return false
    bytes.fill(0, at, end)
    bytes[at] = 0xec
    if (room < 9) bytes[at + 1] = 0x80 | (room - 2)
    else new DataView(bytes.buffer, bytes.byteOffset).setBigUint64(at + 1, (1n << 56n) | BigInt(room - 9))
    return true
  }
  const inside = (from: number, to: number): boolean => {
    for (let at = from; at < to; ) {
      const id = number(at, true)
      const size = number(id.next, false)
      const end = size.next + size.value
      if (size.open || end > to) return false
      if (SAYS.includes(id.value) && !empty(at, end)) return false
      if (PROGRAMS.includes(id.value)) bytes.fill(0x20, size.next, end)
      if (id.value === TRACK && !inside(size.next, end)) return false
      at = end
    }
    return true
  }
  for (let at = 0; at < bytes.length; ) {
    const id = number(at, true)
    const size = number(id.next, false)
    if (id.value === SEGMENT) {
      at = size.next
      continue
    }
    if (size.open) {
      // Recorded while it was sent, so nobody knew the length. Then nothing may follow that we would miss.
      const rest = new TextDecoder('latin1').decode(bytes.subarray(at))
      return id.value === CLUSTER && !rest.includes('\x12\x54\xc3\x67') && !rest.includes('\x19\x41\xa4\x69')
    }
    const end = size.next + size.value
    if (end > bytes.length) return false
    if ([TAGS, ATTACHMENTS, CHAPTERS].includes(id.value) && !empty(at, end)) return false
    if ([INFO, TRACKS].includes(id.value) && !inside(size.next, end)) return false
    at = end
  }
  return true
}

/**
 * What a camera or a phone calls a picture says when it was made, and a screenshot also of which
 * app. A name that a person gave stays.
 */
export function plainName(name: string, kind: 'Photo' | 'Video'): string {
  // “Vidya wedding” and “Screenplay” are words of a person.
  const given = !/^((img|vid(eo)?[-_ ]?(?=\d)|vid|pxl|mvimg|dsc[nf]?|dcim|screen[-_ ]?(shots?|rec(ord(er|ing)?)?|cast|cap(ture)?))(?!\p{L})|imgp\d|burst[-_ ]?\d|signal-|whatsapp|photo[-_ ]\d)|(19|20)\d\d\D?\d\d\D?\d\d|\d{9}/iu.test(name)
  return given ? name : kind + (/\.\w{1,5}$/.exec(name)?.[0].toLowerCase() ?? '')
}

/**
 * `longest`: how long the longer side may be. A screenshot of a whole page is so long that nobody could
 * read it then. So the shorter side keeps up to `shortest`, within what every system can draw.
 */
export function scaleFor(width: number, height: number, longest: number, shortest = 0, points = 16e6) {
  const [short, long] = [Math.min(width, height), Math.max(width, height)]
  return Math.min(1, Math.max(longest / long, Math.min(shortest / short, Math.sqrt(points / (width * height)), 16_000 / long)))
}

const SOUNDS = 'mp4|x-m4a|m4a|aac|aacp|x-aac|mpeg|mp3|ogg|opus|webm|wav|x-wav|wave|vnd\\.wave|flac|x-flac|3gpp|3gpp2|amr|x-caf|aiff|x-aiff'
const SAFE = new RegExp(`^(image/(jpeg|png|gif|webp|avif|bmp)|video/(mp4|webm|quicktime|ogg)|audio/(${SOUNDS}))$`)
/** A sender picks the type. Only types that can't run as a page are used, and none for a list of other files to play. */
export const safeType = (mime = 'image/jpeg') => (SAFE.test(mime) ? mime : 'application/octet-stream')

/** Without `boxes`, because a player goes on where that stops. */
function namesAnother(bytes: Uint8Array): boolean {
  const data = view(bytes)
  for (let at = 0; at + 16 <= bytes.length; ) {
    const size = data.getUint32(at) === 1 ? Number(data.getBigUint64(at + 8)) : data.getUint32(at) || bytes.length
    if (letters(bytes, at + 4) === 'moov' && ['rmra', 'rdrf'].every((name) => lettersIn(bytes.subarray(at, at + size), name))) return true
    if (size < 8) return false
    at += size
  }
  return false
}

/** A playlist, whatever its sender calls it. A player that looks inside would fetch what it names, and the sender
 *  would learn where somebody is and when they listened. */
export function isPlaylist(bytes: Uint8Array): boolean {
  // Words about a song can stand before it, and a player goes on behind them.
  let from = 0
  for (let tags = 0; letters(bytes, from, 3) === 'ID3' && from + 10 <= bytes.length; tags++) {
    if (tags > 8 || /#EXTM3U/i.test(letters(bytes, from, 512))) return true
    from += 10 + ((bytes[from + 6] & 127) << 21 | (bytes[from + 7] & 127) << 14 | (bytes[from + 8] & 127) << 7 | bytes[from + 9] & 127) + (bytes[from + 5] & 0x10 ? 10 : 0)
  }
  // A film can be nothing but the address of another one.
  if (namesAnother(bytes)) return true
  const start = bytes.slice(from, from + 512)
  // It begins with the length of its first part, and 60 is also the sign with which a page begins.
  const isFilm = !start[0] && !start[1] && letters(start, 4, 4) === 'ftyp'
  return ['utf-8', 'utf-16le', 'utf-16be'].some((letters) => {
    const text = new TextDecoder(letters).decode(start)
    return /#EXTM3U/i.test(text) || !isFilm && /^[\s\0]*(#(?!!AMR)|\[playlist\]|<|https?:)/i.test(text)
  })
}

/** Whether a film's file says that there's sound in it and no picture. One whose picture can't be shown here says that there is one. */
export function isOnlySound(bytes: Uint8Array) {
  const has = (...sign: number[]) => {
    for (let at = bytes.indexOf(sign[0]); at >= 0; at = bytes.indexOf(sign[0], at + 1)) if (sign.every((one, index) => bytes[at + index] === one)) return true
    return false
  }
  const kind = kindOf(bytes)
  const handler = (what: string) => has(...[...`hdlr\0\0\0\0\0\0\0\0${what}`].map((letter) => letter.charCodeAt(0)))
  if (kind === 'mp4') return handler('soun') && !handler('vide')
  // The kind of each track: 1 is a picture, 2 is sound. They stand at the beginning.
  const start = bytes.subarray(0, 65536)
  const track = (what: number) => start.some((one, at) => one === 0x83 && start[at + 1] === 0x81 && start[at + 2] === what)
  return kind === 'webm' && track(2) && !track(1)
}
