// Who uses the app. Each has habits of their own; `likes` changes how often they do something (1 is usual).
export const PEOPLE = {
  asha: { name: 'Asha Rao', does: 'types fast, sends in bursts, presses things twice', devices: ['desktop'], pace: [40, 500], words: 'quick', likes: { burst: 6, say: 3, reply: 2, entertwice: 4 } },
  ravi: { name: 'రవి కుమార్', does: 'writes in Telugu and Hindi on a phone', devices: ['phone'], pace: [300, 2500], words: 'telugu', likes: { voice: 2, attach: 2, react: 2 } },
  omar: { name: 'عمر الحسن', does: 'writes in Arabic and emoji, from right to left, on a slow connection and an old phone', devices: ['phone'], processor: 5, pace: [300, 2500], words: 'arabic', line: ['slow', 0.4], likes: { emoji: 5, react: 3 } },
  lena: { name: 'Lena Vogt', does: 'runs the groups: invites, removes, renames, sets timers and roles', devices: ['desktop'], pace: [300, 2000], words: 'plain', likes: { newgroup: 6, addperson: 8, remove: 5, rename: 5, role: 5, timer: 4, grouppicture: 4, leave: 2 } },
  kofi: { name: 'Kofi Mensah', does: 'is on the train: the connection breaks, hangs and changes all the time', devices: ['phone'], pace: [300, 2000], words: 'plain', line: ['any', 0.6], likes: { say: 2, draft: 2 } },
  mei: { name: 'Mei Tanaka', does: 'has three devices and uses them at the same time', devices: ['phone', 'desktop', 'tablet'], pace: [400, 3000], words: 'plain', likes: { pin: 3, archive: 3, mute: 3, unread: 3, edit: 2 } },
  jonas: { name: 'Jonas Berg', does: 'changes and deletes nearly everything he wrote', devices: ['desktop'], pace: [150, 1500], words: 'plain', likes: { edit: 8, delete: 7, react: 5, editswitch: 5, forward: 2 } },
  priya: { name: 'Priya Nair', does: 'sends photos, videos, voice messages and very big files', devices: ['desktop'], pace: [500, 4000], words: 'plain', likes: { attach: 12, voice: 5, forward: 4, look: 5 } },
  sofia: { name: 'Sofia Lindgren', does: 'uses only the keyboard', devices: ['desktop'], pace: [300, 2000], words: 'plain', keys: true, likes: { keys: 10, search: 4 } },
  tom: { name: 'Tom', does: 'is new and confused: opens, cancels and goes back, on a very small and very slow phone', devices: ['small'], processor: 6, pace: [200, 2500], words: 'short', likes: { wander: 14, back: 4, settings: 5, reload: 3 } },
  nils: { name: 'Nils Åkesson', does: 'locks the app, loses the phone, signs in again and recovers', devices: ['phone'], pace: [500, 3000], words: 'plain', likes: { lock: 6, newphone: 3, reload: 3, look: 2 } },
  zara: { name: 'Zara Okoye', does: 'calls everyone, all day', devices: ['desktop'], pace: [500, 3000], words: 'plain', likes: { call: 14, incall: 8, hangup: 3 } },
}
export const PASSWORD = 'correct horse battery 42'

const LINES = {
  quick: ['ok', 'yes!!', 'on my way', 'wait', 'no the other one', 'lol', 'did you see that', 'sec', 'k', 'coming', 'where are you??', 'nvm found it'],
  short: ['Hello?', 'Is this working', 'how do i send a picture', 'Test', 'sorry wrong button', 'ok thanks', '?'],
  plain: [
    'Can someone bring the big pan on Saturday?', 'The train leaves at 7:42, platform 3.', 'I’ll be ten minutes late, start without me.', 'Dinner is at eight. Bring a jacket, it gets cold by the water.',
    'https://example.org/a/very/long/path?with=things&and=more#part', 'Two things: 1) the key is under the pot 2) don’t feed the cat again', 'Did you get the tickets, or should I?', 'It was 23.50 € each, so 94 in total.',
    'She said “maybe”, which means no.', 'line one\nline two\n\nline four', '   spaces   around   everything   ', '<b>not bold</b> & "quotes" \\ backslash `code`', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
    'I read the whole thing twice and I still don’t know who pays for the boat, who has the key, or when we are supposed to be back. Could we please write it down somewhere, in one place, so that nobody has to scroll up for it? '.repeat(4).trim(),
  ],
  telugu: ['నేను ఐదు నిమిషాల్లో వస్తున్నాను', 'రేపు ఎన్ని గంటలకు కలుద్దాం?', 'భోజనం అయిందా?', 'कल सुबह स्टेशन पर मिलते हैं', 'ठीक है, मैं टिकट ले लूँगा', 'క్షమించండి, ఆలస్యం అయింది 🙏', 'शुभ जन्मदिन! 🎂', 'మీరు ఎక్కడ ఉన్నారు? Main gate దగ్గర?'],
  arabic: ['وصلت إلى المحطة', 'هل نلتقي غدًا في الساعة ٨؟', 'شكرًا جزيلًا 🌹', 'العنوان هو 12 Harbour Street، الطابق الثالث', 'لا تنسَ المفتاح!', '👨‍👩‍👧‍👦 👍🏽 🇮🇳 ❤️‍🔥', 'שלום, מה שלומך?', 'اللقاء (الجديد) في الساعة 7:30 PM'],
}
export const words = (kind, dice) => dice.pick(LINES[kind])
export const EMOJI = ['👍', '❤️', '😂', '😮', '😢', '🙏']
export const GROUPS = ['Goa trip', 'Flat 4B', 'పెళ్లి ప్లాన్', 'Sunday football', 'عائلة', 'Book club 📚', 'Mum’s 60th', 'Work, not work']
