import assert from 'node:assert/strict'
import { readdirSync, readFileSync } from 'node:fs'
import { test } from 'node:test'
import { around, asWritten, askedFor, byName, calledThen, direction, elsewhere, fileName, fold, folded, hasWord, isCalled, links, mentionedIn, pieces, plainName, steady, tidy, twins, unmarked, unpiled } from '../src/names.ts'

test('A file’s name is only a name', () => {
  for (const [given, wanted] of [
    ['Invoice.pdf', 'Invoice.pdf'],
    ['Été à la mer (2).jpg', 'Été à la mer (2).jpg'],
    ['రసీదు.pdf', 'రసీదు.pdf'],
    ['\\\\other.example\\share\\Invoice.pdf', 'Invoice.pdf'],
    ['../../.config/autostart/Invoice.desktop', 'Invoice.desktop.download'],
    ['Invoice.pdf.lnk', 'Invoice.pdf.lnk.download'],
    ['Desktop.ini', '_Desktop.ini'],
    ['%APPDATA%x.txt', '_APPDATA_x.txt'],
    ['100% sure.pdf', '100% sure.pdf'],
    ['/etc/passwd', 'passwd'],
    ['C:\\Windows\\note.txt', 'note.txt'],
    ['C:note.txt', 'note.txt'],
    ['note.txt:hidden', 'note.txt_hidden'],
    ['.bashrc', 'bashrc'],
    ['..', 'File'],
    ['', 'File'],
    ['folder/', 'folder'],
    ['invoice\u202efdp.exe', 'invoicefdp.exe'],
    ['a\u0000b\n.txt', 'ab.txt'],
    ['report.pdf' + ' '.repeat(200) + '.exe', 'report.pdf .exe'],
    ['CON', '_CON'],
    ['nul.txt', '_nul.txt'],
    ['com1 .txt', '_com1 .txt'],
    ['console.txt', 'console.txt'],
    ['file.txt. . ', 'file.txt'],
    // Joiners that the script needs, and one that only hides something.
    ['ශ්\u200dරී ලංකා.pdf', 'ශ්\u200dරී ලංකා.pdf'],
    ['می\u200cخواهم.pdf', 'می\u200cخواهم.pdf'],
    ['👨\u200d👩\u200d👧.png', '👨\u200d👩\u200d👧.png'],
    ['in\u200dvoice\u200d.p\u200cdf', 'invoice.pdf'],
  ]) assert.equal(fileName(given), wanted, JSON.stringify(given))
})

test('A long file name gets shorter and keeps its end', () => {
  for (const letter of ['a', 'త', '😀']) {
    const short = fileName(letter.repeat(60_000) + '.exe')
    assert.ok(new TextEncoder().encode(short).length <= 180, short)
    assert.ok(short.endsWith('.exe') && short.includes('…'))
  }
})

test('Names lose what turns text around or can’t be seen', () => {
  assert.equal(plainName('\u202ennA\u2069'), 'nnA')
  assert.equal(plainName(' Ann \n Lee\u200b '), 'Ann Lee')
  assert.equal(plainName('\u2060\u3164'), 'No name')
  assert.equal(plainName('రామ 👩‍🚀'), 'రామ 👩‍🚀')
  assert.equal(plainName('A\u2800nn' + '\u0301'.repeat(240)), 'Ann' + '\u0301'.repeat(6))
  // “Secret” and “discount” in Burmese, with five signs on one letter.
  for (const name of ['လျှို့ဝှက်', 'လျှော့ဈေး']) assert.equal(plainName(name), name)
})

test('Names that look the same are the same', () => {
  for (const other of ['ann', ' A n n', 'Аnn', 'Ánn', 'Ann\u200d', 'Ａｎｎ', 'ANN']) assert.equal(fold(other), fold('Ann'), other)
  for (const other of ['Ann\u20e8', 'Ann\u1dca', 'Ann\ufe20', 'Ann\u093c', 'ᴀnn', 'Ꭺnn', 'An\u2800n']) assert.equal(fold(other), fold('Ann'), other)
  for (const [other, name] of [['Bօb', 'Bob'], ['Sսsan', 'Susan'], ['ɡreɡ', 'Greg'], ['Pauӏ', 'Paul'], ['ʟɪʟʏ', 'Lily']]) assert.equal(fold(other), fold(name), other)
  assert.equal(fold('PayPal'), fold('PayPaI'))
  assert.notEqual(fold('Ann'), fold('Anna'))
  assert.notEqual(fold('రామ'), fold('రమ'))
  assert.notEqual(fold('किरण'), fold('करण'))
})

test('Everyone whose name isn’t theirs alone is found', () => {
  const people = [['@ann:x', 'Ann'], ['@bob:x', 'аnn'], ['@carol:x', 'Carol'], ['@dan:x', '@ann:x'], ['@carol:x', 'Carol']].map(([user, name]) => ({ user, name }))
  assert.deepEqual([...twins(people)], ['@ann:x', '@bob:x', '@dan:x'])
})

test('What comes from the engine is cleaned wherever a name stands', () => {
  const given = { rooms: [{ name: 'A\u202enn', inviter: { name: '\u200b' }, preview: { person_name: null, content: { text: 'x\u202ey', file: { name: '../x.pdf', source: { url: 'mxc://x/y' } } } } }], name: '' }
  assert.deepEqual(tidy(given), { rooms: [{ name: 'Ann', inviter: { name: 'No name' }, preview: { person_name: null, content: { text: 'x\u202ey', file: { name: 'x.pdf', source: { url: 'mxc://x/y' } } } } }], name: '' })
})

test('A link that goes elsewhere than it looks says where', () => {
  for (const plain of ['https://example.org', 'http://example.org:8080/a?b#c', 'https://EXAMPLE.org/', 'https://example.org:443/x', 'https://xn--pple-43d.com/', 'https://[::1]/']) assert.equal(elsewhere(plain), null, plain)
  assert.equal(elsewhere('https://аpple.com/login').host, 'xn--pple-43d.com')
  assert.equal(elsewhere('https://bank.example@other.example/').host, 'other.example')
  assert.equal(elsewhere('https://bank.example\\@other.example/'), null)
  assert.deepEqual(elsewhere('https://other.example/\u202egpj.moc'), { host: 'other.example', href: 'https://other.example/gpj.moc' })
  assert.equal(elsewhere('https://2130706433/').host, '127.0.0.1')
})

test('Nothing in a message turns its links around', () => {
  assert.equal(steady('\u202ehttps://other.example/x\u202c, \u2067see\u2069'), 'https://other.example/x, see')
  // Texts without a link, and the marks that Arabic and Hebrew use, stay as they are.
  for (const same of ['\u2067שלום\u2069 Tom', 'שלום\u200f! https://example.org/', 'مرحبا\u061c https://example.org/']) assert.equal(steady(same), same)
})

test('Markup in a message stays text', () => {
  assert.equal(unmarked('<a href="https://x.example">Tom & Ann</a>'), '&lt;a href="https://x.example"&gt;Tom &amp; Ann&lt;/a&gt;')
})

test('joiners that nobody sees hold nothing up', () => {
  const start = performance.now()
  for (let times = 0; times < 20; times++) assert.equal(unpiled(`a${'\u200d'.repeat(15_000)}b`), 'a\u200db')
  for (let times = 0; times < 20; times++) unpiled(`a${'\u200c\u200d\u0301'.repeat(5_000)}b`)
  assert.ok(performance.now() - start < 1000)
  for (const same of ['👨‍👩‍👧', 'می‌خواهم', 'క్‌ష']) assert.equal(unpiled(same), same)
})

test('an endless name takes no time', () => {
  const long = 60_000
  const start = performance.now()
  for (let times = 0; times < 20; times++) {
    fileName(`a${'.'.repeat(long)}b.pdf`)
    fold(plainName(`क${'ः'.repeat(long)}`))
    fold(plainName('a\u0300b'.repeat(long / 3)))
  }
  assert.ok(performance.now() - start < 1000)
  assert.ok(fileName(`${'long '.repeat(5000)}end.pdf`).endsWith('end.pdf'))
})

test('The addresses in a text', () => {
  for (const [text, ...wanted] of [
    ['see https://example.org/a?x=1&y=2#z.', 'https://example.org/a?x=1&y=2#z'],
    ['(https://example.org/a)', 'https://example.org/a'],
    ['https://en.example.org/wiki/Nacre_(shell), and (https://en.example.org/wiki/Nacre_(shell))', 'https://en.example.org/wiki/Nacre_(shell)', 'https://en.example.org/wiki/Nacre_(shell)'],
    ['Https://Example.org', 'https://Example.org'],
    ['www.example.org/map!', 'https://www.example.org/map'],
    ['请看https://example.org/地图，谢谢。', 'https://example.org/地图'],
    ['「https://example.org/a」です', 'https://example.org/a'],
    ['“https://example.org/a” «https://example.org/b» <https://example.org/c>', 'https://example.org/a', 'https://example.org/b', 'https://example.org/c'],
    ['*https://example.org/a*, https://example.org/b…', 'https://example.org/a', 'https://example.org/b'],
    ['`https://example.org/a`, https://example.org/b।  https://example.org/c، https://example.org/d؟ https://example.org/e—', 'https://example.org/a', 'https://example.org/b', 'https://example.org/c', 'https://example.org/d', 'https://example.org/e'],
    ['https://example.org:8443/a:b', 'https://example.org:8443/a:b'],
    ['mail ann@www.example.org, awww.nice, www. and https://, http://?', ],
    ['javascript:alert(1) data:text/html,x file:///etc/passwd'],
  ]) {
    assert.deepEqual([...links(text)].map(({ href }) => href), wanted, text)
    for (const { at, link } of links(text)) assert.equal(text.slice(at, at + link.length), link)
  }
  const start = performance.now()
  for (const many of ['😂', '](', ')', '(', '.', '()', 'www.', 'https://', '@']) [...links(`https://example.org/${many.repeat(50_000)}`)]
  assert.ok(performance.now() - start < 1500)
})

test('a search by name takes letters without their marks', () => {
  for (const [name, typed] of [['José Álvarez', 'jose al'], ['İstanbul', 'istanbul'], ['Işıl', 'isil'], ['Ångström', 'angstrom'], ['Ελένη', 'ελενη'], ['Андрей', 'андреи']])
    assert.ok(folded(name).includes(folded(typed)), name)
  // Another vowel is another word.
  assert.ok(!folded('किताब').includes(folded('कताब')))
})

test('A long text stands in parts that are the same text', () => {
  assert.deepEqual(pieces('Hello there'), ['Hello there'])
  for (const text of [')'.repeat(46_000), 'ب'.repeat(23_000), 'www.'.repeat(11_000), 'word '.repeat(9000), 'a\u0301'.repeat(15_000), '👩‍🚀'.repeat(4000), '\u0301'.repeat(20_000), '\ud83d'.repeat(5000)]) {
    const parts = pieces(text)
    assert.equal(parts.join(''), text)
    assert.ok(parts.every((part) => part.length <= 800), text.slice(0, 8))
  }
  // No accent and no half of a joined sign goes to the next line alone.
  assert.ok(pieces('a\u0301'.repeat(15_000)).every((part) => part.startsWith('a')))
  assert.ok(pieces('👩‍🚀'.repeat(4000)).every((part) => part.startsWith('👩')))
})

test('A text mentions whoever it names, also without the list', () => {
  const people = [
    { user: '@jo:a', names: ['Jo', 'jo'] },
    { user: '@jonas:a', names: ['Jonas', 'jonas'] },
    { user: '@sam1:a', names: ['Sam', 'sam1'] },
    { user: '@sam2:a', names: ['Sam', 'sam2'] },
    { user: '@ana:a', names: ['Ana María', 'ana'] },
    { user: '@none:a', names: ['', 'none'] },
  ]
  for (const [text, wanted, picked = []] of [
    ['@Jo hello', ['@jo:a']],
    ['@Jonas hello', ['@jonas:a']],
    ['hello @jonas, and @JO!', ['@jo:a', '@jonas:a']],
    ['@Jonathan hello', []],
    ['mail me at me@jo.example', []],
    ['(@Jo)', ['@jo:a']],
    ['@Ana María: yes', ['@ana:a']],
    ['@ana yes', ['@ana:a']],
    ['@Sam hello', []],
    ['@sam2 hello', ['@sam2:a']],
    ['@Sam hello', ['@sam1:a'], [{ user: '@sam1:a', names: ['Sam'] }]],
    ['@Sam and @Sam', ['@sam1:a', '@sam2:a'], [{ user: '@sam1:a', names: ['Sam'] }, { user: '@sam2:a', names: ['Sam'] }]],
    ['hello', [], [{ user: '@jo:a', names: ['Jo'] }]],
    ['@Jonas', ['@jonas:a'], [{ user: '@jo:a', names: ['Jo'] }]],
    ['@', []],
    ['@@Jo', ['@jo:a']],
  ]) assert.deepEqual(mentionedIn(text, picked, people).toSorted(), wanted, text)
})

test('No pattern looks at what stands before it: the page would stay empty on iOS 16.0 to 16.3', () => {
  const here = new URL('../src/', import.meta.url)
  for (const file of readdirSync(here, { recursive: true }).filter((one) => /\.tsx?$/.test(one))) assert.doesNotMatch(readFileSync(new URL(file, here), 'utf8'), /\(\?<[=!]/, file)
})

test('Nobody can be called what the app calls the person who reads it', () => {
  for (const name of ['You', 'you', 'Yоu', 'ＹＯＵ', 'Y\u200bou']) assert.ok(twins([{ user: '@m:x', name }, { user: '@a:x', name: 'Ann' }]).has('@m:x'), name)
  assert.ok(!twins([{ user: '@m:x', name: 'Young' }]).size)
})

test('the first letter says from which side a text is written', () => {
  for (const text of ['مرحبا Ann', '- שלום', '(1) نعم', '😀 سلام']) assert.equal(direction(text), 'rtl', text)
  for (const text of ['Hello مرحبا', '123', '', undefined, null, 'నమస్తే', '你好']) assert.equal(direction(text), undefined, String(text))
})

test('Names in scripts with vowel signs can be asked for and mentioned', () => {
  for (const word of ['శ్రేయ', 'प्रिया', 'เอ็ม', 'Jose\u0301', 'Ana-Li']) assert.equal(askedFor(`Hi @${word}`), word)
  for (const word of ["O'Br", 'O’Br', 'می\u200cخ']) assert.equal(askedFor(`Hi @${word}`), word)
  assert.equal(askedFor('a@b'), undefined)
  // Thai has no spaces between words.
  assert.equal(askedFor('สวัสดี@สม'), 'สม')
  for (const before of ['👋', '❤️', '\u200f', '(', '…']) assert.equal(askedFor(`${before}@an`), 'an')
  for (const no of ['x.@b', 'x/@b', '9@b']) assert.equal(askedFor(no), undefined)
  assert.equal(askedFor('@'), '')
  const rama = [{ user: '@r:x', names: ['రామ'] }], jose = [{ user: '@j:x', names: ['Jose\u0301'] }]
  assert.deepEqual(mentionedIn('@రామ వచ్చాడు', [], rama), ['@r:x'])
  // Somebody picked the name, and wrote on with its ending, as one does in the languages of India.
  const [ravi, kiran] = [{ user: '@v:x', names: ['రవి'] }, { user: '@k:x', names: ['రవికిరణ్'] }]
  assert.deepEqual(mentionedIn('@రవికి చెప్పు', [ravi], [ravi]), ['@v:x'])
  assert.deepEqual(mentionedIn('@రవికి చెప్పు', [], [ravi]), [])
  assert.deepEqual(mentionedIn('@రవికిరణ్ వచ్చాడు', [ravi], [ravi, kiran]), ['@k:x'])
  assert.deepEqual(mentionedIn('@Raviకి చెప్పు', [], [{ user: '@v:x', names: ['Ravi'] }]), ['@v:x'])
  assert.deepEqual(mentionedIn('@राजेशको बताओ', [{ user: '@j:x', names: ['राजेश'] }], []), ['@j:x'])
  assert.deepEqual(mentionedIn('สวัสดี@สมชาย มาไหม', [], [{ user: '@s:x', names: ['สมชาย'] }]), ['@s:x'])
  assert.deepEqual(mentionedIn('@రాము వచ్చాడు', [], rama), [])
  assert.deepEqual(mentionedIn('@José, hi', [], jose), ['@j:x'])
})

test('People stand in the same order whatever order they come in', () => {
  const wanted = ['ada', 'Ben', 'Émile', 'Eva', 'zoe']
  assert.deepEqual([...wanted].reverse().sort(byName), wanted)
  assert.deepEqual(['Jo', 'jo', 'Jo'].sort(byName), ['jo', 'Jo', 'Jo'].sort(byName))
})

test('What stands right behind an address isn’t part of it', () => {
  const A = 'https://example.com/x'
  for (const [text, wanted] of [
    [`[${A}](${A})`, [A, A]], ['[https://example.com](https://example.com)', ['https://example.com', 'https://example.com']],
    [`${A}😂`, [A]], [`${A}👍🏽❤️!`, [A]], [`${A}🇮🇳`, [A]], ['https://example.com/😂', ['https://example.com/😂']],
    [`_${A}_`, [A]], [`${A}\u200e`, [A]], [`${A}\u200bNext`, [A]], [`~~${A}~~`, [A]], [`${A}_`, [`${A}_`]], [`${A},https://example.org`, [A, 'https://example.org']],
    ['请看www.example.com', ['www.example.com']],
    ['awww.example.com', []],
    ['https://example.comを見て', ['https://example.com']],
    ['https://example.com을 보세요', ['https://example.com']],
    ['https://example.com:8080을 보세요', ['https://example.com:8080']],
    ['https://example.com/地图', ['https://example.com/地图']],
    ['https://www.example한글.com/a', ['https://www.example한글.com/a']],
    ['https://例え.jp', ['https://例え.jp']],
    ['See https://github.com/foo’s readme', ['https://github.com/foo']],
    ["It's https://example.com/news's.", ['https://example.com/news']],
  ]) assert.deepEqual([...links(text)].map(({ link }) => link), wanted, text)
})

test('A list or a program keeps the spaces that its first line begins with', () => {
  assert.equal(asWritten('\n \n    if x:\n        y\n\n'), '    if x:\n        y')
  assert.equal(asWritten('  hello '), 'hello')
  for (const nothing of ['\u200b', '\u2060 \u2800', '\u3164', '\u200d\ufe0f']) assert.equal(asWritten(nothing), '')
  assert.equal(asWritten('👨\u200d👩\u200d👧'), '👨\u200d👩\u200d👧')
  assert.equal(asWritten('\n hello\n'), 'hello')
  assert.equal(asWritten(' \n '), '')
})

test('A name can be picked behind a bracket, and where nobody writes spaces', () => {
  for (const [text, wanted] of [['(@An', 'An'], ['你好@An', 'An'], ['mail@an', undefined], ['“@An', 'An']]) assert.equal(askedFor(text), wanted, text)
  const people = [{ user: '@anna:x', names: ['Anna'] }]
  assert.deepEqual(mentionedIn('你好@Anna', [], people), ['@anna:x'])
  assert.deepEqual(mentionedIn('mail@Anna', [], people), [])
  // An account on another site.
  assert.deepEqual(mentionedIn('https://video.example/@Anna and https://video.example/@anna/post', [], people), [])
  assert.deepEqual(mentionedIn('@Jo/@Anna can you look', [], [...people, { user: '@jo:x', names: ['Jo'] }]).toSorted(), ['@anna:x', '@jo:x'])
  const east = [{ user: '@kim:x', names: ['김민수'] }, { user: '@tanaka:x', names: ['田中'] }, ...people]
  for (const [text, wanted, picked = []] of [
    ['@김민수님 회의 있어요', ['@kim:x']], ['@田中さん、明日', ['@tanaka:x']], ['@Annaさん', ['@anna:x']], ['@김민수철 회의', []],
    ['@김민수만 와요', ['@kim:x'], [{ user: '@kim:x', names: ['김민수'] }]], ['@Annabel', [], [{ user: '@anna:x', names: ['Anna'] }]],
  ]) assert.deepEqual(mentionedIn(text, picked, east), wanted, text)
})

test('A message that was found shows the word that was looked for', () => {
  const text = 'We could meet at the harbour on Saturday and take the ferry, José said'
  assert.equal(around(text, 'we could'), text)
  assert.equal(around(text, 'ferry'), '…take the ferry, José said')
  // In Thai not in the middle of a letter.
  const thai = 'วันนี้เราจะไปกินข้าวที่ร้านอาหารญี่ปุ่นใกล้บ้านแล้วค่อยกลับมาดูหนังด้วยกันที่บ้านของเพื่อน'
  for (const word of ['ญี่ปุ่น', 'หนัง', 'ค่อย', 'เพื่อน', 'กลับ', 'บ้านของ']) assert.doesNotMatch(around(thai, word), /^…\p{M}/u, word)
  // Of several words the one that says most.
  assert.equal(around(text, 'we ferry'), '…take the ferry, José said')
  assert.equal(around(text, 'jose'), '…the ferry, José said')
  assert.equal(around(text, 'nothing'), text)
  assert.equal(around(text, '(ferry'), '…take the ferry, José said')
  // The letters stand in the middle of an earlier word too.
  assert.equal(around('Happy birthday my dear friend and all the best, install the app now', 'app'), '…install the app now')
  const chinese = `${'我们明天下午在图书馆门口见面然后一起坐车过去好吗'.repeat(3)}晚上去吃饭吧`
  assert.match(around(chinese, '吃饭'), /^….{2,12}吃饭吧$/)
})

test('The place of a word is found at once, also in a message of thousands', () => {
  const text = `${'a '.repeat(22_500)}we met at the Dentist, and ${'then '.repeat(2000)}`, began = performance.now()
  for (let n = 0; n < 50; n++) assert.ok(around(text, 'dentist').startsWith('…we met at the Dentist, and'), around(text, 'dentist').slice(0, 40))
  assert.ok(performance.now() - began < 2000, `${performance.now() - began}`)
  assert.ok(around(text, 'nothing of it').length > 100)
})

test('The app’s engine compares names in the same way', () => {
  const all = JSON.parse(readFileSync(new URL('./looks.json', import.meta.url), 'utf8'))
  for (const [one, other] of all.same) assert.equal(fold(one), fold(other), `${one} ${other}`)
  for (const [one, other] of all.others) assert.notEqual(fold(one), fold(other), `${one} ${other}`)
  for (const name of all.with_address) assert.equal(twins([{ user: '@x:x', name }]).size, 1, name)
  for (const name of all.fine) assert.equal(twins([{ user: '@x:x', name }]).size, 0, name)
})

test('whoever changed their name is still named in what was written before', () => {
  const now = { '@am77:x': ['Anna Schmidt', 'am77'], '@ben:x': ['Ben', 'ben'] }
  const then = (text, ...users) => Object.fromEntries(calledThen(text, users, (user) => now[user]))
  // Whoever is answered doesn't stand in the text, and “@nasa” isn't Ben.
  assert.equal(calledThen('Follow @nasa', ['@b:x'], () => ['Ben', 'b'], '@b:x').size, 0)
  assert.equal(calledThen('Yes @Ben', ['@b:x'], () => ['Ben', 'b'], '@b:x').get('@b:x'), 'Ben')
  assert.deepEqual(then('@Anna can you look?', '@am77:x'), { '@am77:x': 'Anna' })
  assert.deepEqual(then('@Ben and @Anna, look', '@am77:x', '@ben:x'), { '@am77:x': 'Anna', '@ben:x': 'Ben' })
  assert.deepEqual(then('@anna schmidt, look', '@am77:x'), { '@am77:x': 'Anna Schmidt' })
  // Of two with other names since, nobody knows who is who. Of one it's clear.
  const guessed = new Set(), later = (user) => ({ '@a77:x': ['Zoe Lang', 'a77'], '@q88:x': ['Nina', 'q88'] })[user]
  calledThen('@Zo and @Nini bring cake', ['@a77:x', '@q88:x'], later, undefined, guessed)
  assert.deepEqual([...guessed], ['@a77:x', '@q88:x'])
  guessed.clear()
  calledThen('@Nini brings cake', ['@q88:x'], later, undefined, guessed)
  assert.equal(guessed.size, 0)
  // Nobody can say which of the two it was.
  assert.deepEqual(then('@Anna or @Eve, look', '@am77:x'), {})
  assert.deepEqual(then('mail@example.org', '@am77:x'), {})
  assert.deepEqual(mentionedIn('@Anna can you please look?', [{ user: '@am77:x', names: ['Anna'] }], [{ user: '@am77:x', names: now['@am77:x'] }]), ['@am77:x'])
})

test('Signs don’t pile up on one letter, whatever stands between them', () => {
  const many = 'a' + '\u0301'.repeat(8) + ('\u200d' + '\u0301'.repeat(8)).repeat(50)
  assert.ok(unpiled(many).length < 12, unpiled(many).length)
  assert.ok(plainName(many).length < 12)
  assert.equal(unpiled('👩‍👩‍👧 é కా'), '👩‍👩‍👧 é కా')
})

test('people are found by any word of their name, and in the middle of one where a script has no blanks', () => {
  for (const [name, word] of [['✨Mia', 'mi'], ['김민수 kms', '민수'], ['Sean O’Brien', "o'b"], ['Anna Li', 'li'], ['Anna', ''], ['山田太郎', '太郎'], ['Jean-Luc', 'luc']]) assert.ok(hasWord(name, word), `${name} ${word}`)
  for (const [name, word] of [['Anna', 'nna'], ['Priya', 'riya'], ['Ana1b', 'b']]) assert.ok(!hasWord(name, word), `${name} ${word}`)
})

test('Letters with a stroke and another apostrophe are found, and a hit shows its place', () => {
  for (const [name, typed] of [['Søren', 'soren'], ['Łukasz', 'lukasz'], ['Straße', 'strasse'], ['Ægir', 'aegir'], ['O’Brien', "O'Brien"], ["O'Brien", 'O’Brien'], ['José', 'jose']]) assert.ok(isCalled(typed, name), `${typed} doesn’t find ${name}`)
  const long = 'We met on a Monday to talk about all kinds of things, and then came the follow up from Søren'
  assert.match(around(long, 'follow-up'), /^….*follow up/)
  assert.match(around(long, 'soren'), /^….*Søren/)
  assert.equal(around(long, 'nowhere-there'), long)
})

test('The wide “＠” of a keyboard for Japanese names people too', () => {
  const people = [{ user: '@tanaka:x', names: ['田中'] }]
  assert.equal(askedFor('＠田'), '田')
  assert.deepEqual(mentionedIn('＠田中 見て', [], people), ['@tanaka:x'])
  assert.deepEqual(mentionedIn('@田中 見て', [], people), ['@tanaka:x'])
})

test('Names and numbers are found from keyboards of other countries', () => {
  for (const [typed, name] of [['فاطمه', 'فاطمة علي'], ['على', 'علي حسن'], ['علی', 'علي حسن'], ['کریم', 'كريم'], ['012', 'شقة ٠١٢'], ['15', 'घर १५'], ['१५', 'Flat 15']]) assert.ok(isCalled(typed, name), `${typed} ${name}`)
  assert.equal(around(`${'كلمة '.repeat(60)}المكتبة مفتوحة`, 'المكتبه').includes('المكتبة'), true)
})

test('What stands right behind an address in Telugu, Hindi or Thai isn’t part of it', () => {
  const only = (text) => [...links(text)].map(({ link }) => link)
  assert.deepEqual(only('www.amazon.inలో చూడు'), ['www.amazon.in'])
  assert.deepEqual(only('https://nacre.chatకి రా'), ['https://nacre.chat'])
  assert.deepEqual(only('ดู https://example.comครับ'), ['https://example.com'])
  assert.deepEqual(only('https://example.भारत है'), ['https://example.भारत'])
  assert.deepEqual(only('https://example.com/पृष्ठ है'), ['https://example.com/पृष्ठ'])
})
