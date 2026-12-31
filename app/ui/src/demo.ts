/**
 * A stand-in engine, to look at every screen without a server or an account.
 *
 *     npm run dev        then        http://127.0.0.1:5173/?demo
 *
 * `?demo=welcome|recovery|approve|locked|empty|offline|changed|typing|verify|incoming|call`
 * picks a scene. `&open=tomas` opens a chat right away, and `&keys=older|needs_update|incomplete` says
 * what is missing in Olaf's and Jonas's security keys. Development builds only: `import.meta.env.DEV`
 * guards the import in engine.ts, so no production build carries this file or its made-up people.
 */
import type { AppState, Content, Item, Keys, Person, RoomInfo, RoomSummary, Verification } from './types'

type Deliver = (event: string, data: unknown) => void

const ME = '@mira:harbour.example'
const PEOPLE: Record<string, Person> = {
  mira: { user_id: ME, name: 'Mira Lindqvist', avatar: null, me: true, admin: true },
  tomas: { user_id: '@tomas:harbour.example', name: 'Tomás Reyes', avatar: null, verified: true },
  ines: { user_id: '@ines:harbour.example', name: 'Ines Okafor', avatar: null, verified: true, admin: true },
  olaf: { user_id: '@olaf:harbour.example', name: 'Olaf Berg', avatar: null },
  priya: { user_id: '@priya:harbour.example', name: 'Priya Natarajan', avatar: null, invited: true },
  jonas: { user_id: '@jonas:harbour.example', name: 'Jonas Weber', avatar: null },
  amara: { user_id: '@amara:harbour.example', name: 'Amara Diallo', avatar: null, verified: true },
}
const who = (key: string) => PEOPLE[key]
const now = Date.now()
const minutes = (count: number) => now - count * 60_000
const hours = (count: number) => minutes(count * 60)
const days = (count: number) => hours(count * 24)

let next = 1
const item = (sender: string, at: number, content: Content, more: Partial<Item> = {}): Item => {
  const person = who(sender)
  const id = `$${next++}`
  return {
    id, event: id, transaction: null, sender: person.user_id, name: person.name, avatar: null, own: sender === 'mira', at,
    state: 'sent', problem: null, reactions: [], read_by: [], mentions_me: false, editable: sender === 'mira', warning: null, expires_at: null,
    ...content, ...more,
  }
}
const text = (sender: string, at: number, words: string, more: Partial<Item> = {}) => item(sender, at, { kind: 'message', type: 'text', text: words }, more)
const marker = (kind: string, at: number): Item => ({ ...item('mira', at, { kind }), event: null, editable: false })

/** Pictures are drawn here, so that no file has to be in the repository. */
function drawn(name: string): string {
  const canvas = document.createElement('canvas')
  canvas.width = 960
  canvas.height = name === 'pier' ? 640 : 960
  const art = canvas.getContext('2d')!
  const { width, height } = canvas
  if (name === 'pier') {
    const sky = art.createLinearGradient(0, 0, 0, height * 0.6)
    sky.addColorStop(0, '#b9d6e6'); sky.addColorStop(0.7, '#f3d8c7'); sky.addColorStop(1, '#f7e3cf')
    art.fillStyle = sky; art.fillRect(0, 0, width, height)
    art.fillStyle = '#f8ecd2'; art.beginPath(); art.arc(width * 0.72, height * 0.42, 54, 0, Math.PI * 2); art.fill()
    art.fillStyle = '#4f7a86'; art.beginPath(); art.moveTo(0, height * 0.52); art.quadraticCurveTo(width * 0.3, height * 0.42, width * 0.55, height * 0.5); art.quadraticCurveTo(width * 0.8, height * 0.57, width, height * 0.47); art.lineTo(width, height * 0.6); art.lineTo(0, height * 0.6); art.fill()
    const sea = art.createLinearGradient(0, height * 0.58, 0, height)
    sea.addColorStop(0, '#2f8d8e'); sea.addColorStop(1, '#0f4e52')
    art.fillStyle = sea; art.fillRect(0, height * 0.58, width, height)
    art.strokeStyle = 'rgba(255,255,255,0.35)'; art.lineWidth = 2
    for (let line = 0; line < 14; line++) { art.beginPath(); art.moveTo(width * 0.1 + line * 23, height * (0.66 + line * 0.022)); art.lineTo(width * 0.3 + line * 31, height * (0.66 + line * 0.022)); art.stroke() }
    art.fillStyle = '#5b3d2e'
    for (let post = 0; post < 5; post++) art.fillRect(60 + post * 70, height * 0.63, 14, height * 0.3)
    art.fillRect(40, height * 0.62, 400, 16)
    art.fillStyle = '#c84b3a'; art.beginPath(); art.moveTo(560, height * 0.78); art.lineTo(780, height * 0.78); art.lineTo(740, height * 0.86); art.lineTo(600, height * 0.86); art.fill()
    art.fillStyle = '#fff6ea'; art.beginPath(); art.moveTo(660, height * 0.78); art.lineTo(660, height * 0.5); art.lineTo(760, height * 0.76); art.fill()
  } else {
    const wash = art.createLinearGradient(0, 0, width, height)
    wash.addColorStop(0, '#0d3b3e'); wash.addColorStop(0.5, '#14646a'); wash.addColorStop(1, '#7ed0c5')
    art.fillStyle = wash; art.fillRect(0, 0, width, height)
    art.strokeStyle = 'rgba(255,244,230,0.55)'; art.lineWidth = 6
    for (let ring = 0; ring < 9; ring++) { art.beginPath(); art.ellipse(width * 0.55, height * 0.55, 400 - ring * 40, 360 - ring * 36, -0.4 + ring * 0.05, 0, Math.PI * 2); art.stroke() }
  }
  return canvas.toDataURL('image/png').split(',')[1]
}

const picture = (name: string, w: number, h: number, text?: string) =>
  ({ kind: 'message', type: 'image', text, file: { source: { url: `demo://${name}` }, name: `${name}.jpg`, info: { mimetype: 'image/jpeg', size: 184_322, w, h, thumbnail_file: { url: `demo://${name}` } } } }) as Content

function tomasChat(): Item[] {
  const wave = Array.from({ length: 48 }, (_, i) => Math.round(1024 * (0.2 + 0.7 * Math.abs(Math.sin(i / 2.3) * Math.cos(i / 7)))))
  return [
    marker('start', days(3)),
    marker('day', days(3)),
    item('tomas', days(3), { kind: 'membership', change: 'Joined', person: who('tomas').user_id, person_name: 'Tomás Reyes' }, { editable: false }),
    text('mira', days(3) + 60_000, 'Hej Tomás! Did you find the boat?', { read_by: [who('tomas').user_id] }),
    text('tomas', days(3) + 180_000, 'Yes, down by the old pier 🚤'),
    text('tomas', days(3) + 200_000, 'It needs paint, but the hull is dry. I can bring the trailer on Saturday if the weather holds.'),
    item('tomas', days(3) + 230_000, picture('pier', 960, 640, 'There she is')),
    text('mira', days(3) + 400_000, 'Saturday is good. I’ll ask Ines for the key.', { read_by: [who('tomas').user_id] }),
    marker('day', hours(5)),
    text('tomas', hours(5), 'Which color are we thinking? The yard has a sale on marine paint until Friday: https://harbour.example/yard'),
    text('mira', hours(4.9), 'Then Saturday it is. Which color?', { reply: { event: '$5', sender: who('tomas').user_id, name: 'Tomás Reyes', content: { kind: 'message', type: 'text', text: 'It needs paint, but the hull is dry.' } }, edited: true, read_by: [who('tomas').user_id] }),
    item('tomas', hours(4.8), { kind: 'message', type: 'voice', file: { source: { url: 'demo://voice' }, name: 'Voice message', waveform: wave, info: { mimetype: 'audio/ogg', duration: 11_400, size: 48_000 } } }),
    item('tomas', hours(4.7), { kind: 'message', type: 'file', file: { source: { url: 'demo://list' }, name: 'paint-list.pdf', info: { mimetype: 'application/pdf', size: 1_284_000 } } }),
    text('mira', hours(4.5), 'Red. Always red.', { reactions: [{ key: '❤️', mine: false, people: [who('tomas').user_id] }], read_by: [who('tomas').user_id] }),
    item('tomas', hours(4.4), { kind: 'call', video: false }, { editable: false }),
    text('tomas', hours(1), '🎉'),
    item('tomas', minutes(50), { kind: 'deleted' }, { editable: false }),
    marker('unread', minutes(31)),
    text('tomas', minutes(30), 'One more thing: the harbour master wants the mooring form by Monday. Forwarding it to you.'),
    text('tomas', minutes(29), 'Mooring form, berth 14, season 2027. Bring the registration and a photo of the hull.', { forwarded: true }),
    text('mira', minutes(2), 'Got it. I’ll sort it tomorrow morning.', { state: 'sending', event: null, transaction: 't1', expires_at: now + 86_400_000 }),
  ]
}

function clubChat(): Item[] {
  return [
    marker('start', days(9)),
    marker('day', days(1)),
    item('olaf', days(1), { kind: 'state', type: 'm.room.name' }, { editable: false }),
    text('ines', days(1) + 300_000, 'Slip is booked for Saturday, 9 to 1. Who’s coming?', { read_by: [who('olaf').user_id, who('tomas').user_id, who('amara').user_id] }),
    text('olaf', days(1) + 360_000, 'I’ll be there with the sander.'),
    text('amara', days(1) + 420_000, 'Me too. I can bring coffee for everyone ☕'),
    text('mira', days(1) + 500_000, '@Ines can you leave the key in the box?', { mentions: [who('ines').user_id], read_by: [who('ines').user_id, who('olaf').user_id] }),
    marker('day', hours(2)),
    item('ines', hours(2), { kind: 'membership', change: 'Invited', person: who('priya').user_id, person_name: 'Priya Natarajan' }, { editable: false }),
    text('tomas', hours(1.5), 'Weather looks fine. Light wind from the west.', { reactions: [{ key: '👍', mine: true, people: [ME, who('olaf').user_id] }, { key: '🎉', mine: false, people: [who('amara').user_id] }] }),
    text('ines', minutes(12), '@Mira yes, it’s in the box already. Code is the usual.', { mentions: [ME], mentions_me: true }),
    text('olaf', minutes(3), 'Starting a call for the final list, join if you can.'),
  ]
}

const ROOMS: Record<string, RoomSummary> = {
  tomas: { id: '!tomas', name: 'Tomás Reyes', avatar: null, direct: true, contact: who('tomas').user_id, invited: false, inviter: null, encrypted: true, unread: 0, mentions: 0, marked_unread: false, pinned: false, archived: false, muted: false, in_call: false, people: 2, preview: { own: true, content: { kind: 'message', type: 'text', text: 'Got it. I’ll sort it tomorrow morning.' } }, at: minutes(2) },
  club: { id: '!club', name: 'Boat club', avatar: 'demo://club', direct: false, contact: null, invited: false, inviter: null, encrypted: true, unread: 3, mentions: 1, marked_unread: false, pinned: true, archived: false, muted: false, in_call: true, people: 6, preview: { own: false, sender: who('olaf').user_id, name: 'Olaf Berg', content: { kind: 'message', type: 'text', text: 'Starting a call for the final list, join if you can.' } }, at: minutes(3) },
  ines: { id: '!ines', name: 'Ines Okafor', avatar: null, direct: true, contact: who('ines').user_id, invited: false, inviter: null, encrypted: true, unread: 2, mentions: 0, marked_unread: false, pinned: false, archived: false, muted: false, in_call: false, people: 2, preview: { own: false, sender: who('ines').user_id, name: 'Ines Okafor', content: { kind: 'message', type: 'image', text: 'Yes, but it sticks a little' } }, at: minutes(26) },
  olaf: { id: '!olaf', name: 'Olaf Berg', avatar: null, direct: true, contact: who('olaf').user_id, invited: false, inviter: null, encrypted: true, unread: 0, mentions: 0, marked_unread: false, pinned: false, archived: false, muted: true, in_call: false, people: 2, preview: { own: false, sender: who('olaf').user_id, name: 'Olaf Berg', content: { kind: 'message', type: 'text', text: 'Sent it back with two comments' } }, at: hours(6) },
  crew: { id: '!crew', name: 'Harbour crew', avatar: null, direct: false, contact: null, invited: false, inviter: null, encrypted: true, unread: 0, mentions: 0, marked_unread: false, pinned: false, archived: false, muted: false, in_call: false, people: 4, preview: { own: false, sender: who('amara').user_id, name: 'Amara Diallo', content: { kind: 'message', type: 'voice' } }, at: days(1) },
  jonas: { id: '!jonas', name: 'Jonas Weber', avatar: null, direct: true, contact: who('jonas').user_id, invited: false, inviter: null, encrypted: true, unread: 0, mentions: 0, marked_unread: false, pinned: false, archived: false, muted: false, in_call: false, people: 2, preview: { own: true, state: 'failed', content: { kind: 'message', type: 'text', text: 'Can you send the invoice again?' } }, at: days(2) },
  priya: { id: '!priya', name: 'Priya Natarajan', avatar: null, direct: true, contact: who('priya').user_id, invited: true, inviter: { user_id: who('priya').user_id, name: 'Priya Natarajan' }, encrypted: true, unread: 0, mentions: 0, marked_unread: false, pinned: false, archived: false, muted: false, in_call: false, people: 2, preview: null, at: minutes(40) },
  pier: { id: '!pier', name: 'Old pier project', avatar: null, direct: false, contact: null, invited: false, inviter: null, encrypted: true, unread: 0, mentions: 0, marked_unread: false, pinned: false, archived: true, muted: false, in_call: false, people: 3, preview: { own: true, content: { kind: 'message', type: 'text', text: 'Done. Thanks everyone.' } }, at: days(40) },
}

const INFO: Record<string, RoomInfo> = {
  '!tomas': { id: '!tomas', name: 'Tomás Reyes', topic: null, direct: true, encrypted: true, disappearing: 86_400, people: [who('mira'), who('tomas')], can: { rename: false, invite: false, remove: false, set_roles: false, set_disappearing: true } },
  '!club': { id: '!club', name: 'Boat club', topic: 'Saturdays at the slip. Paint, coffee, and the occasional sail.', direct: false, encrypted: true, disappearing: null, people: [who('mira'), who('ines'), who('tomas'), who('olaf'), who('amara'), who('priya')], can: { rename: true, invite: true, remove: true, set_roles: true, set_disappearing: true } },
}
const keysOfPeople = () => new URLSearchParams(location.search).get('keys') as Keys | null
const info = (room: string): RoomInfo => INFO[room] ?? { id: room, name: ROOMS[room.slice(1)]?.name ?? 'Chat', topic: null, direct: true, encrypted: true, disappearing: null, people: [who('mira'), who(room.slice(1)) ?? who('olaf')], can: { rename: false, invite: false, remove: false, set_roles: false, set_disappearing: true } }

const EMOJI: [string, string][] = [['🐴', 'Horse'], ['🔨', 'Hammer'], ['🍎', 'Apple'], ['🌵', 'Cactus'], ['🐰', 'Rabbit'], ['✂️', 'Scissors'], ['🐶', 'Dog']]

export function demo(deliver: Deliver, scene: string) {
  const params = new URLSearchParams(location.search)
  const phase: AppState['phase'] = ({ welcome: 'signed_out', recovery: 'needs_recovery', approve: 'needs_approval', locked: 'locked' } as Record<string, AppState['phase']>)[scene] ?? 'ready'
  const state: AppState = {
    phase, has_passcode: scene === 'locked' || phase === 'ready', user_id: phase === 'signed_out' ? undefined : ME, device_id: 'NACREDEMO1', server: 'https://harbour.example',
    protection: { identity: true, device_approved: true, recovery: true, backup: true, certificate_shown: true, key_exchange: 'X25519 and ML-KEM-1024 together' },
    connection: scene === 'offline' ? 'offline' : 'online',
    new_devices: scene === 'added' ? [{ id: 'PHONE01', mark: 'PHONE01 key', code: 'K7F2 M9QX 3DWA H5TC', name: 'iPhone', at: Date.now() - 4_000_000 }] : [],
  }
  const rooms = () => (scene === 'empty' ? [] : Object.values(ROOMS))
  const timelines: Record<string, Item[]> = { '!tomas': tomasChat(), '!club': clubChat() }
  const shown = (room: string) => timelines[room] ?? [marker('start', days(2)), marker('day', days(2)), ...(ROOMS[room.slice(1)]?.preview ? [item(room.slice(1), ROOMS[room.slice(1)].at!, ROOMS[room.slice(1)].preview!.content, { own: ROOMS[room.slice(1)].preview!.own, state: ROOMS[room.slice(1)].preview!.state as Item['state'] ?? 'sent', problem: ROOMS[room.slice(1)].preview!.state === 'failed' ? 'other' : null })] : [])]
  const pictures = new Map<string, string>()
  const settle = <T,>(value: T, wait = 120) => new Promise<T>((resolve) => setTimeout(() => resolve(value), wait))

  // What happens by itself once the page is up.
  setTimeout(async () => {
    const open = params.get('open')
    if (open && ROOMS[open]) {
      const { openChat } = await import('./store')
      void openChat(ROOMS[open].id)
    }
    if (scene === 'typing' || scene === 'chats') setTimeout(() => deliver('timeline.typing', { room: '!ines', people: [who('ines').user_id] }), 600)
    if (scene === 'typing') setTimeout(() => deliver('timeline.typing', { room: '!tomas', people: [who('tomas').user_id] }), 600)
    if (scene === 'verify') setTimeout(() => deliver('trust.verification', { flow: 'demo', user: who('tomas').user_id, own_device: false, incoming: false, step: 'compare', emoji: EMOJI } satisfies Verification), 500)
    if (scene === 'incoming') setTimeout(() => deliver('calls.ringing', { room: '!ines', room_name: 'Ines Okafor', event: '$ring', call: 'one', from: who('ines').user_id, me: ME, video: true, until: now + 600_000, began: now }), 500)
    if (scene === 'call') {
      const { call } = await import('./call')
      const seat = (key: string, more = {}) => ({ identity: `${key}:D1`, user: who(key).user_id, me: key === 'mira', speaking: false, muted: false, camera: null, screen: null, weak: false, open: true, ...more })
      const group = params.has('group')
      call.set({
        room: group ? '!club' : '!tomas', name: group ? 'Boat club' : 'Tomás Reyes', avatar: null, direct: !group, contact: group ? null : who('tomas').user_id,
        names: Object.fromEntries(Object.values(PEOPLE).map((person) => [person.user_id, person.name!])), calls: false, call: 'demo', status: 'on', since: performance.now() - 129_000, mic: true, camera: false, screen: false, small: params.has('small'),
        seats: group ? [seat('mira'), seat('ines', { speaking: true }), seat('tomas'), seat('olaf', { muted: true }), seat('amara', { weak: true })] : [seat('mira'), seat('tomas', { speaking: true })],
      })
    }
  }, 50)

  return {
    async run(command: string, args: any): Promise<any> {
      switch (command) {
        case 'app.start': case 'app.state': return settle(state, 200)
        case 'app.unlock': if (args.passcode === '1234') { state.phase = 'ready'; return state } throw { code: 'wrong_passcode', message: 'That isn’t the passcode.' }
        case 'rooms.list': return scene === 'loading' ? new Promise(() => {}) : settle({ rooms: rooms() }, 300)
        case 'rooms.info': return settle({ ...info(args.room), people: info(args.room).people.map((one) => ([who('olaf'), who('jonas')].includes(one) ? { ...one, keys: keysOfPeople() } : one)) })
        case 'timeline.need': return settle(null)
        case 'timeline.drafts': return settle({})
        case 'timeline.open': return settle({ items: shown(args.room), draft: args.room === '!olaf' ? 'Thanks, I’ll look at the comments ton' : null, session: 1 }, 250)
        case 'timeline.older': return { at_start: true }
        case 'timeline.search': return settle({ results: Object.values(timelines).flat().filter((one) => one.text?.toLowerCase().includes(String(args.query).toLowerCase())).map((one) => ({ room: one.sender === who('ines').user_id ? '!club' : '!tomas', room_name: one.sender === who('ines').user_id ? 'Boat club' : 'Tomás Reyes', event: one.event, sender: one.sender, at: one.at, content: one })) })
        case 'rooms.strangers': return { people: scene === 'strangers' && args.room === '!club' ? [who('jonas').user_id] : [] }
        case 'account.absences': return []
        case 'account.receipts': return { on: null }
        case 'timeline.missing': return { missing: scene === 'missing' && args.room === '!club' ? [{ from: who('olaf').user_id, at: Date.now() }] : [], late: scene === 'missing' && args.room === '!club' ? [{ event: timelines['!club'].findLast((one) => one.kind === 'message')!.event!, written: Date.now() - 7_000_000, disagrees: true }] : [], moved: [] }
        case 'trust.changed': return { people: scene === 'changed' && args.room === '!tomas' ? [{ user: who('tomas').user_id, identity: '', again: false }] : [] }
        case 'trust.contact': return { known: true, verified: args.user !== who('olaf').user_id && args.user !== who('jonas').user_id, changed: false, keys: [who('olaf').user_id, who('jonas').user_id].includes(args.user) ? keysOfPeople() : null, compared_before: args.user === who('ines').user_id }
        case 'trust.devices': return settle({ devices: [
          { id: 'NACREDEMO1', name: 'MacBook Air', last_seen: now, this: true, approved: true, certificate: true },
          { id: 'PHONE01', name: 'iPhone', last_seen: hours(3), this: false, approved: true, certificate: true, added: scene === 'added' ? Date.now() - 4_000_000 : null },
          { id: 'OLD02', name: null, last_seen: days(12), this: false, approved: false, certificate: false },
        ] })
        case 'trust.know_devices': deliver('app.state', { ...state, new_devices: [] }); return {}
        case 'account.profile': return who('mira')
        case 'account.server_keeps': return { days: 30 }
        case 'people.blocked': return { people: [] }
        case 'people.search': return settle({ people: Object.values(PEOPLE).filter((one) => !one.me && (one.name ?? '').toLowerCase().includes(String(args.query).toLowerCase())) })
        case 'calls.members': return { members: args.room === '!club' ? [{ user: who('olaf').user_id }, { user: who('ines').user_id }] : [] }
        case 'media.get': {
          const name = String(args.source?.url ?? args.source?.file?.url ?? '').replace('demo://', '')
          if (!pictures.has(name)) pictures.set(name, drawn(name))
          return settle({ data: pictures.get(name) }, 80)
        }
        case 'trust.create_recovery': return settle({ recovery_key: 'EsTc 7hKq pR2n Vw9d Lm4y Zb8s Qf3j Xa6u Nt5e Hc1g Jr7w Yk2p' }, 400)
        case 'timeline.send': {
          const sent = text('mira', Date.now(), args.text, { reply: args.reply_to ? { event: args.reply_to, name: 'Tomás Reyes', content: { kind: 'message', type: 'text', text: 'Earlier message' } } : undefined })
          const list = (timelines[args.room] ??= shown(args.room))
          list.push(sent)
          deliver('timeline.changes', { room: args.room, session: 1, changes: [{ op: 'append', items: [sent] }] })
          return {}
        }
        default: return settle({}, 60)
      }
    },
  }
}
