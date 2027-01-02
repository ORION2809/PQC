import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { cleaned, cleanVideo, isOnlySound, isPlaylist, kindOf, moves, plainName, safeType, saysMore, shownName, sizeOf, scaleFor, unreadable } from '../src/pictures.ts'

/** Three points wide and two high. All but the last two have PLACE written into them, and png, gif and webp move. */
const PICTURES = {
  jpeg: '/9j/4AAQSkZJRgABAQAAAQABAAD/4QAoRXhpZgAATU0AKgAAAAgAAQEOAAIAAAAGAAAAGgAAAABQTEFDRQD/2wBDACgcHiMeGSgjISMtKygwPGRBPDc3PHtYXUlkkYCZlo+AjIqgtObDoKrarYqMyP/L2u71////m8H////6/+b9//j/2wBDASstLTw1PHZBQXb4pYyl+Pj4+Pj4+Pj4+Pj4+Pj4+Pj4+Pj4+Pj4+Pj4+Pj4+Pj4+Pj4+Pj4+Pj4+Pj4+Pj4+Pj/wAARCAACAAMDASIAAhEBAxEB/8QAFQABAQAAAAAAAAAAAAAAAAAAAAT/xAAUEAEAAAAAAAAAAAAAAAAAAAAA/8QAFQEBAQAAAAAAAAAAAAAAAAAAAwX/xAAUEQEAAAAAAAAAAAAAAAAAAAAA/9oADAMBAAIRAxEAPwCYASg//9k=',
  png: 'iVBORw0KGgoAAAANSUhEUgAAAAMAAAACCAIAAAASFvFNAAAADXRFWHRDb21tZW50AFBMQUNFU6aZ3wAAAAhhY1RMAAAAAgAAAADzjZNwAAAAGmZjVEwAAAAAAAAAAwAAAAIAAAAAAAAAAAABAAoAAD+2XFgAAAAVSURBVHicYzwhJ8fAwMDAwMDEAAMAEy4BCGrAZWEAAAAaZmNUTAAAAAEAAAADAAAAAgAAAAAAAAAAAAEACgAApMW2jAAAABlmZEFUAAAAAnicY2SQO8HAwMDAwMDEAAMAD6AA6tzqFoQAAAAASUVORK5CYII=',
  gif: 'R0lGODlhAwACAIEAAMgeHgAAAAAAAAAAACH/C05FVFNDQVBFMi4wAwEAAAAh/gVQTEFDRQAh+QQACgAAACwAAAAAAwACAAAIBgABCBwYEAAh+QQBCgABACwAAAAAAwACAIEAHsgAAAAAAAAAAAAIBgABCBwYEAA7',
  webp: 'UklGRrQAAABXRUJQVlA4WAoAAAAKAAAAAgAAAQAAQU5JTQYAAAAAAAAAAABBTk1GKgAAAAAAAAAAAAIAAAEAAGQAAAJWUDhMEQAAAC8CQAAAB1CPItej/4GI6H8AAEFOTUYoAAAAAAAAAAAAAgAAAQAAZAAAAFZQOEwQAAAALwJAAAAHUI8ocv8DEdH/AEVYSUYmAAAARXhpZgAATU0AKgAAAAgAAQEOAAIAAAAGAAAAGgAAAABQTEFDRQA=',
  bmp: 'Qk1OAAAAAAAAADYAAAAoAAAAAwAAAAIAAAABABgAAAAAABgAAADEDgAAxA4AAAAAAAAAAAAAHh7IHh7IHh7IAAAAHh7IHh7IHh7IAAAA',
  heif: 'AAAAIGZ0eXBhdmlmAAAAAGF2aWZtaWYxbWlhZk1BMUIAAADrbWV0YQAAAAAAAAAhaGRscgAAAAAAAAAAcGljdAAAAAAAAAAAAAAAAAAAAAAOcGl0bQAAAAAAAQAAAB5pbG9jAAAAAEQAAAEAAQAAAAEAAAETAAAAIwAAAChpaW5mAAAAAAABAAAAGmluZmUCAAAAAAEAAGF2MDFDb2xvcgAAAABqaXBycAAAAEtpcGNvAAAAFGlzcGUAAAAAAAAAAwAAAAIAAAAQcGl4aQAAAAADCAgIAAAADGF2MUOBAAwAAAAAE2NvbHJuY2x4AAEADQAGgAAAABdpcG1hAAAAAAAAAAEAAQQBAoMEAAAAK21kYXQSAAoIGAQrRAQ0GhAyFR7Hh4VZ3///4sAAAJA1jjxnR0yXTA==',
}
const bytes = (name) => new Uint8Array(Buffer.from(PICTURES[name], 'base64'))
const says = (data, word = 'PLACE') => Buffer.from(data).includes(word)

test('Each kind of picture is known by its bytes, with its size', () => {
  for (const kind of Object.keys(PICTURES)) {
    assert.equal(kindOf(bytes(kind)), kind)
    assert.deepEqual(sizeOf(bytes(kind)), { width: 3, height: 2 }, kind)
  }
  assert.equal(kindOf(Buffer.from('<?xml version="1.0"?><!-- x --><svg xmlns="x"/>')), 'svg')
  for (const other of ['', 'BMW and others', '<html><svg/></html>', '%PDF-1.7']) assert.equal(kindOf(Buffer.from(other)), null, other)
})

test('A moving picture whose end is missing, or with nothing between its parts, still has a size', () => {
  const gif = bytes('gif')
  assert.deepEqual(sizeOf(gif.slice(0, -1)), { width: 3, height: 2 })
  assert.deepEqual(sizeOf(Uint8Array.of(...gif.slice(0, -1), 0, 0, 0x3b)), { width: 3, height: 2 })
  assert.equal(sizeOf(Uint8Array.of(...gif.slice(0, -1), 0x77, 0x3b)), null)
  // Sent on, it has to be whole.
  assert.equal(cleaned(gif.slice(0, -1)), null)
})

test('A picture that claims to be huge says so before it’s drawn', () => {
  const png = bytes('png')
  new DataView(png.buffer).setUint32(16, 23_000)
  new DataView(png.buffer).setUint32(20, 23_000)
  assert.deepEqual(sizeOf(png), { width: 23_000, height: 23_000 })
})

test('A GIF whose pictures are larger than it says counts as large', () => {
  const gif = bytes('gif')
  const first = gif.indexOf(0x2c, 60)
  new DataView(gif.buffer).setUint16(first + 5, 23_000, true)
  new DataView(gif.buffer).setUint16(first + 7, 20_000, true)
  assert.deepEqual(sizeOf(gif), { width: 23_000, height: 20_000 })
})

test('A broken picture has no size, and nothing hangs', () => {
  for (const kind of Object.keys(PICTURES)) {
    const whole = bytes(kind)
    for (let end = 0; end < whole.length; end++) {
      const cut = whole.slice(0, end)
      sizeOf(cut)
      moves(cut)
      cleaned(cut)
      const other = whole.slice()
      other[end] ^= 0xff
      sizeOf(other)
      cleaned(other)
    }
  }
  assert.equal(sizeOf(new Uint8Array([0xff, 0xd8, 0xff, 0xe0, 0, 0])), null)
})

test('A picture that moves loses what was written into it, and still moves', () => {
  for (const kind of ['png', 'gif', 'webp']) {
    const [before, after] = [bytes(kind), cleaned(bytes(kind))]
    assert.ok(moves(before) && says(before), kind)
    assert.ok(moves(after) && !says(after), kind)
    assert.deepEqual(sizeOf(after), { width: 3, height: 2 })
  }
  for (const kind of ['jpeg', 'bmp', 'heif']) assert.equal(moves(bytes(kind)), false)
})

const box = (name, ...parts) => {
  const body = Buffer.concat(parts.map((part) => Buffer.from(part)))
  const head = Buffer.alloc(8)
  head.writeUInt32BE(body.length + 8)
  head.write(name, 4, 'latin1')
  return Buffer.concat([head, body])
}
const track = (holds, ...more) => box('trak', box('tkhd', '\x01\0\0\x07', 'WHENPLACEFILMED!', 'turned'), box('mdia', box('mdhd', '\0\0\0\0', 'WHENWHEN', 'speed'), box('hdlr', '\0\0\0\0\0\0\0\0' + holds, '\0'.repeat(16 - holds.length), 'PLACE'), box('minf', ...more)), box('udta', 'PLACE'))
const film = (...tracks) => new Uint8Array(Buffer.concat([box('ftyp', 'isom'), box('moov', box('mvhd', '\0\0\0\0', 'WHENWHEN', 'speed'), ...tracks, box('udta', box('\xa9xyz', 'PLACE')), box('meta', 'PLACE')), box('uuid', 'PLACE'), box('mdat', 'pictures')]))

test('A video loses where and with what it was made, and nothing in it moves', () => {
  const video = film(track('vide'), track('soun'))
  const length = video.length
  const at = Buffer.from(video).indexOf('pictures')
  assert.ok(cleanVideo(video))
  assert.ok(!says(video) && !says(video, 'WHEN') && says(video, 'turned') && says(video, 'speed'))
  assert.equal(video.length, length)
  assert.equal(Buffer.from(video).indexOf('pictures'), at)
})

test('A video that may say it elsewhere isn’t called clean', () => {
  for (const other of [film(track('vide'), track('meta', 'gpmd')), film(track('vide'), track('text')), film(track('vide'), box('gps ', 'PLACE')), new Uint8Array(Buffer.concat([film(track('vide')), box('gps0', 'PLACE')])), film(track('vide'), track('meta', 'mebx com.apple.quicktime.location')), film().slice(0, 40), new Uint8Array(Buffer.from('....ftypisom'))]) assert.equal(cleanVideo(other), false)
  assert.ok(cleanVideo(film(track('vide'), track('meta', 'mebx still-image-time'))))
})

test('A photo that says more is known, and one that this app drew isn’t taken for one', () => {
  assert.ok(saysMore(bytes('jpeg')))
  const at = Buffer.from(bytes('jpeg')).indexOf('Exif') - 4
  const plain = Buffer.concat([bytes('jpeg').slice(0, at), bytes('jpeg').slice(at + 2 + 40)])
  assert.ok(!saysMore(new Uint8Array(plain)))
  // A phone can put a short film behind the photo.
  assert.ok(saysMore(new Uint8Array(Buffer.concat([plain, box('ftyp', 'isom'), Buffer.from('\xff\xd9', 'latin1')]))))
  assert.ok(saysMore(new Uint8Array(Buffer.concat([plain, Buffer.from('more')]))))
  assert.ok(!saysMore(bytes('png')))
})

test('What was shown as a picture isn’t saved as a program', () => {
  assert.equal(shownName('beach.jpg.hta', bytes('jpeg')), 'beach.jpg.hta.jpg')
  assert.equal(shownName('beach.JPEG', bytes('jpeg')), 'beach.JPEG')
  assert.equal(shownName('beach', bytes('png')), 'beach.png')
  // A program behind a harmless small picture.
  assert.equal(shownName('Holiday.scr', new Uint8Array([0x4d, 0x5a, 0x90])), 'Holiday.scr.bin')
  assert.equal(shownName('a.svg', new TextEncoder().encode('<svg onload="x()"/>')), 'a.svg.bin')
  assert.equal(shownName('Mr. Holiday', new Uint8Array([1, 2])), 'Mr. Holiday')
  assert.equal(shownName('song.mp3', new Uint8Array([0x49, 0x44, 0x33, 4])), 'song.mp3')
})

test('The same for WebM', () => {
  const part = (id, body) => Buffer.concat([Buffer.from(id, 'hex'), Buffer.from([0x40 | (body.length >> 8), body.length & 255]), Buffer.from(body)])
  const video = new Uint8Array(Buffer.concat([part('1a45dfa3', 'webm'), Buffer.from('1853806701ffffffffffffff', 'hex'), part('1254c367', 'x PLACE x'), part('1f43b675', 'pictures')]))
  assert.ok(cleanVideo(video) && !says(video) && says(video, 'pictures'))
  const named = new Uint8Array(Buffer.concat([part('1a45dfa3', 'webm'), Buffer.from('1853806701ffffffffffffff', 'hex'),
    part('1549a966', Buffer.concat([part('bf', 'sum!'), part('2ad7b1', 'speed'), part('7ba9', 'x PLACE x'), part('4461', 'PLACE'), part('7384', '/home/PLACE'), part('4d80', 'PLACE'), part('5741', 'PLACE')])),
    part('1654ae6b', part('ae', Buffer.concat([part('d7', '1'), part('536e', 'PLACE'), part('86', 'V_VP8')]))),
    part('1043a770', 'PLACE'), part('1f43b675', 'pictures')]))
  const long = named.length
  assert.ok(cleanVideo(named) && !says(named) && !says(named, '/home') && says(named, 'speed') && says(named, 'V_VP8') && says(named, 'pictures'))
  assert.equal(named.length, long)
  const recorded = new Uint8Array(readFileSync(new URL('../../../tests/ui/media/clip.webm', import.meta.url)))
  const before = recorded.slice()
  assert.ok(cleanVideo(recorded))
  assert.equal(recorded.length, before.length)
})

test('The name that a phone gave to a picture doesn’t say when it was made', () => {
  for (const name of ['IMG_20261229_165400.jpg', 'PXL_20261229_165400123.jpg', 'Screenshot_20261229-165400_Bank.png', 'Screenshot 2026-12-29 at 16.54.00.png', 'IMG_4711.HEIC', '1798556014458.jpg', 'Meeting 29 2026-12-29.jpg']) {
    assert.match(plainName(name, 'Photo'), /^Photo\.(jpg|png|heic)$/)
  }
  assert.equal(plainName('VID_20261229_165400.mp4', 'Video'), 'Video.mp4')
  assert.equal(plainName('20261229', 'Photo'), 'Photo')
  for (const name of ['DSCF1234.jpg', 'DSCN0012.JPG', 'IMGP0042.JPG', 'IMG-2026-WA0001.jpg', 'Screen Shot 3.png', 'Screenrecorder-7.png', 'burst3.jpg']) assert.match(plainName(name, 'Photo'), /^Photo\.(jpg|png)$/, name)
  for (const name of ['Cat.jpg', 'Plan for the garden 2.png', 'Mont Blanc 4807.jpg', 'Imagine.png', 'Vidya wedding.jpg', 'Video tour.mp4', 'Vidéo de Léa.mp4', 'Screenplay draft.png', 'Burst pipe in kitchen.jpg', 'Screen for the door.jpg']) assert.equal(plainName(name, 'Photo'), name)
})

test('a long screenshot stays readable, and a photo gets as small as before', () => {
  const small = (width, height, ...rest) => { const scale = scaleFor(width, height, ...rest); return [Math.round(width * scale), Math.round(height * scale)] }
  assert.deepEqual(small(4000, 3000, 2560, 1080), [2560, 1920])
  assert.deepEqual(small(1440, 3200, 2560, 1080), [1152, 2560])
  assert.deepEqual(small(800, 600, 2560, 1080), [800, 600])
  assert.deepEqual(small(1080, 12000, 2560, 1080), [1080, 12000])
  // What no system can draw any more gets smaller.
  const [width, height] = small(1080, 60000, 2560, 1080)
  assert.ok(height <= 16_000 && width * height <= 16e6)
  assert.deepEqual(small(4000, 3000, 640, 320, 1e6), [640, 480])
  const [w, h] = small(1080, 12000, 640, 320, 1e6)
  assert.ok(w > 250 && w * h <= 1.01e6, `${w} x ${h}`)
})

test('no sound is a list of other files', () => {
  for (const type of ['audio/mpegurl', 'audio/x-mpegurl', 'audio/x-scpls', 'application/vnd.apple.mpegurl', 'video/x-ms-asf', 'text/html', 'image/svg+xml', 'audio/mp4\n']) assert.equal(safeType(type), 'application/octet-stream', type)
  for (const type of ['audio/webm', 'audio/mp4', 'audio/ogg', 'audio/mpeg', 'video/mp4', 'image/png']) assert.equal(safeType(type), type)
  const list = '#EXTM3U\n#EXTINF:1,\nhttps://example.org/a.aac'
  const wide = (text) => new Uint8Array([...text].flatMap((one) => [one.charCodeAt(0), 0]))
  for (const start of ['', '\ufeff', '\n  ', 'ID3']) assert.ok(isPlaylist(new TextEncoder().encode(start + list)), start)
  assert.ok(isPlaylist(wide(list)))
  // Behind words about a song, as long as they say they are.
  const tag = (inside) => new Uint8Array([0x49, 0x44, 0x33, 4, 0, 0, 0, 0, 2000 >> 7, 2000 & 127, ...new Uint8Array(2000), ...inside])
  assert.ok(isPlaylist(tag(new TextEncoder().encode(list))) && isPlaylist(tag(tag(new TextEncoder().encode(list)))))
  assert.ok(!isPlaylist(tag([0xff, 0xfb, 0x90, 0, 0, 0])))
  const often = (times) => Array.from({ length: times }).reduce((inside) => tag(inside), new TextEncoder().encode(list))
  assert.ok(isPlaylist(often(30)))
  // A film that is only the address of another one.
  const box = (name, inside) => { const all = new Uint8Array(8 + inside.length); new DataView(all.buffer).setUint32(0, all.length); all.set(new TextEncoder().encode(name), 4); all.set(inside, 8); return all }
  const reference = [...box('ftyp', new TextEncoder().encode('qt  ')), ...box('moov', box('rmra', box('rmda', box('rdrf', new Uint8Array(20)))))]
  assert.ok(isPlaylist(new Uint8Array(reference)) && isPlaylist(new Uint8Array([...reference, 1, 2, 3])))
  const far = new Uint8Array(3 << 19)
  assert.ok(isPlaylist(new Uint8Array([...box('uuid', new Uint8Array(20)), ...box('moov', [...box('free', far), ...box('rmra', box('rmda', box('rdrf', new Uint8Array(20))))])])))
  assert.ok(!isPlaylist(new Uint8Array([...box('ftyp', new TextEncoder().encode('isom')), ...box('moov', box('free', far))])))
  assert.ok(isPlaylist(new TextEncoder().encode('[playlist]\nFile1=https://example.org')))
  assert.ok(isPlaylist(new TextEncoder().encode('<asx version="3">')))
  const clip = readFileSync(new URL('../../../tests/ui/media/clip.webm', import.meta.url))
  assert.ok(!isPlaylist(new Uint8Array(clip)))
  for (const first of [[0x49, 0x44, 0x33, 4], [0xff, 0xfb, 0x90], [0, 0, 0, 0x20, 0x66, 0x74, 0x79, 0x70], [0x4f, 0x67, 0x67, 0x53], [0x52, 0x49, 0x46, 0x46], [0xff, 0xf1], [...'#!AMR'].map((one) => one.charCodeAt(0))]) assert.ok(!isPlaylist(new Uint8Array(first)), String(first))
})

test('a film whose first part is 60 bytes long is no page', () => {
  const film = (first, size) => new Uint8Array([0, 0, 0, size, ...new TextEncoder().encode(`ftyp${first}`), ...new Array(300).fill(0)])
  assert.ok(!isPlaylist(film('isom', 60)))
  assert.ok(!isPlaylist(film('isom', 32)))
  assert.ok(isPlaylist(new TextEncoder().encode('<smil><body/></smil>')))
  assert.ok(isPlaylist(new TextEncoder().encode('<  aftyp#EXTM3U')))
})

test('a recording in a film’s file counts as sound', () => {
  const mp4 = (...kinds) => new Uint8Array([0, 0, 0, 32, ...new TextEncoder().encode(`ftypisom${kinds.map((kind) => `hdlr\0\0\0\0\0\0\0\0${kind}`).join('xx')}`), 0, 0, 0, 0])
  assert.ok(isOnlySound(mp4('soun')))
  assert.ok(!isOnlySound(mp4('vide', 'soun')))
  assert.ok(!isOnlySound(mp4('vide')))
  const webm = (...kinds) => new Uint8Array([0x1a, 0x45, 0xdf, 0xa3, 0, 0, ...kinds.flatMap((kind) => [0xae, 0xd7, 0x81, 1, 0x83, 0x81, kind]), 0, 0, 0])
  assert.ok(isOnlySound(webm(2)))
  assert.ok(!isOnlySound(webm(1, 2)))
  assert.ok(!isOnlySound(new Uint8Array(20)))
})

test('A film loses the clock that its pictures count from, and the name of what packed them', () => {
  const four = (...all) => { const out = Buffer.alloc(4 * all.length); all.forEach((one, at) => out.writeUInt32BE(one, 4 * at)); return out }
  const hdlr = (kind) => box('hdlr', four(0, 0), kind, four(0, 0, 0))
  const entry = Buffer.alloc(78); entry.write('\x0cMAKER OF IT', 42, 'latin1')
  const pictures = box('trak', box('mdia', hdlr('vide'), box('minf', box('stbl', box('stsd', four(0, 1), box('avc1', entry))))))
  const made = (size, count, place) => new Uint8Array(Buffer.concat([
    box('ftyp', 'isom'), box('mdat', 'CLOCpictures'),
    box('moov', pictures, box('trak', box('mdia', hdlr('tmcd'), box('minf', box('stbl', box('stsz', four(0, size, count)), box('stco', four(0, 1, place))))))),
  ]))
  const film = made(4, 1, 20), says = (words) => Buffer.from(film).includes(words)
  assert.ok(says('CLOC') && says('MAKER'))
  assert.ok(cleanVideo(film))
  assert.ok(!says('CLOC') && !says('MAKER') && says('pictures') && says('avc1'))
  for (const unclear of [made(4, 2, 20), made(8, 1, 20), made(4, 1, 1e6)]) assert.equal(cleanVideo(unclear), false)
})

test('Pictures and films that nothing here shows are known as such', () => {
  const kind = (text) => unreadable(new Uint8Array(Buffer.from(text, 'latin1')))
  for (const one of ['FUJIFILMCCD-RAW 0201', '\xff\x0a\x00\x00', '\0\0\0\x0cJXL \r\n\x87\n', '\0\0\0\x0cjP  \r\n\x87\n']) assert.equal(kind(one), 'image')
  assert.equal(kind('RIFF\x10\0\0\0AVI LIST'), 'video')
  for (const other of ['RIFF\x10\0\0\0WAVEfmt ', 'Hello there', '%PDF-1.7']) assert.equal(kind(other), null)
})
