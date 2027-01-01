import type { Order } from './order'
export type Protection = {
  identity: boolean
  device_approved: boolean
  recovery: boolean
  /** `false` until the server has told what the account has. */
  recovery_known?: boolean
  backup: boolean
  /** A device that was removed knows its key. */
  backup_shared?: boolean
  /** The server hasn't taken the newest keys for some minutes. */
  backup_late?: boolean
  /** False once the server has refused to show this device's certificate to others. */
  certificate_shown: boolean
  key_exchange: string
}

export type AppState = {
  order?: Order
  phase: 'starting' | 'closed' | 'damaged' | 'locked' | 'signed_out' | 'needs_password' | 'needs_approval' | 'needs_recovery' | 'ready'
  has_passcode: boolean
  short_passcode?: boolean
  user_id?: string
  /** Whose password is needed, with `needs_password`. */
  account?: string
  /** The server still has this device, and somebody else used its sign-in. */
  copied?: boolean
  device_id?: string
  server?: string
  /** With `needs_recovery`: one was made, and the app was closed before anybody said that they kept it. */
  recovery_made?: boolean
  protection?: Protection
  /** What the system says, with `closed`. */
  problem?: string
  /** With `damaged`: only the key is missing here. */
  key_gone?: boolean
  connection?: 'online' | 'connecting' | 'offline'
  /** The user lets something on the way to the server open the connection. */
  read_along?: boolean
  /** Approved an hour ago or earlier, and the user hasn't said yet that they know them. */
  /** This device was approved before, and somebody has made new keys since. */
  replaced?: boolean
  /** Somebody signed in with the password, and nobody approved that device. */
  sign_ins?: { id: string; name: string | null; at: number; gone?: boolean; read?: boolean }[]
  /** After starting over: whom this person had blocked, as only the server says. */
  blocked_before?: string[]
  /** The app was closed while the password was being changed. */
  password_waits?: boolean
  new_devices?: { id: string; mark: string; code: string; name: string | null; at: number; gone?: boolean; /** Not approved since the user started over. */ left_out?: boolean; cut?: boolean; out_by?: { name: string | null; code: string; /** It only passed that on. */ heard?: boolean } | null }[]
}

export type Content = {
  kind: string
  type?: string
  /** Somebody went out of a call. */
  empty?: boolean
  text?: string
  edited?: boolean
  /** What keeps an undecryptable message closed, if it isn’t the key. */
  why?: string | null
  forwarded?: boolean
  /** Whoever sent it didn’t have the chat in front of them: it was passed on, or waited for a connection. */
  apart?: boolean
  /** Only the server says that it was deleted. */
  unproven?: boolean
  mentions?: string[]
  file?: FileInfo
  reply?: Quote
  change?: string
  person?: string
  person_name?: string | null
  video?: boolean
  declined_by?: string[]
}

export type FileInfo = {
  source: MediaSource
  name: string
  waveform?: number[]
  info?: {
    mimetype?: string
    size?: number
    w?: number
    h?: number
    duration?: number
    thumbnail_file?: object
    thumbnail_info?: { size?: number }
    thumbnail_url?: string
  }
}

export type MediaSource = { url: string } | { file: { url: string } & Record<string, unknown> }

export type Quote = { event: string; sender?: string; name?: string; own?: boolean; content?: Content; expires_at?: number | null }

export type Item = Content & {
  id: string
  event: string | null
  transaction: string | null
  sender: string
  name: string | null
  avatar: string | null
  own: boolean
  at: number
  state: 'sending' | 'waiting' | 'failed' | 'sent'
  problem: string | null
  /** Of a file that is on its way, in percent. */
  uploaded?: number | null
  reactions: { key: string; mine: boolean; people: string[] }[]
  read_by: string[]
  mentions_me: boolean
  editable: boolean
  warning: string | null
  expires_at: number | null
  /** It’s deleted, going by the server alone. */
  unproven?: boolean
  /** It stays closed, because whoever wrote it has another security identity than the one that this user goes by. */
  other_identity?: boolean
  /** What a change to the chat's settings says. */
  detail?: { name?: string | null; seconds?: number; admins?: string[]; not_admins?: string[] } | null
}

export type RoomSummary = {
  id: string
  name: string
  avatar: string | null
  direct: boolean
  contact: string | null
  invited: boolean
  /** Someone else took the user out of it. It can only be read. */
  over?: boolean
  /** Some of the people in a group, if another one has its name. */
  with?: string[]
  /** The newest thing there is a call that nobody here took. It counts as one of the mentions. */
  missed?: boolean
  /** The other one of a chat for two went out of it. Nothing is sent there any more. */
  left?: boolean
  /** The other one of a chat for two is blocked. Nothing is sent to them. */
  blocked?: boolean
  inviter: { user_id?: string; name?: string } | null
  encrypted: boolean
  unread: number
  mentions: number
  marked_unread: boolean
  pinned: boolean
  archived: boolean
  muted: boolean
  in_call: boolean
  people: number
  /** Somebody in a group has the name of whom this chat is with. */
  twin?: boolean
  preview: { own: boolean; state?: string; sender?: string; name?: string; /** Somebody else there has that name too. */ twin?: boolean; /** When it got its newest words, if it was changed. */ changed_at?: number; /** The message itself, if it came from somebody else. */ event?: string; content: Content } | null
  at: number | null
  /** Nothing that was written there is known here: not yet, or not any more. */
  quiet?: boolean
}

/** What is missing in someone's security keys. With all but `older`, nothing is sent to them. */
export type Keys = 'older' | 'needs_update' | 'incomplete'

export type Person = {
  user_id: string
  name: string | null
  avatar: string | null
  admin?: boolean
  /** Nobody can change it, or not this person: whoever made the group, and another admin. */
  role_stays?: boolean
  invited?: boolean
  me?: boolean
  verified?: boolean
  /** The pictures weren't the same the last time. */
  different?: boolean
  blocked?: boolean
  keys?: Keys | null
}

export type RoomInfo = {
  /** From when the chat was open the last time. The next answer takes its place. */
  old?: boolean
  id: string
  name: string
  direct: boolean
  encrypted: boolean
  disappearing: number | null
  people: Person[]
  /** False while the server hasn't said yet who else is in it. */
  complete?: boolean
  /** Who becomes admin when you, the only one, leave. */
  heir?: string | null
  can: Record<'rename' | 'invite' | 'remove' | 'set_roles' | 'set_disappearing', boolean>
}

export type Verification = {
  flow: string
  user: string
  own_device: boolean
  incoming: boolean
  step: 'waiting' | 'asked' | 'starting' | 'compare' | 'confirmed' | 'done' | 'unsigned' | 'cancelled'
  emoji?: [string, string][]
  numbers?: [number, number, number]
  reason?: string
  /** Another device of this person goes on with it. */
  elsewhere?: boolean
  /** It was cancelled because one of the two apps doesn't know this way to compare. */
  update?: boolean
  late?: boolean
  /** This device’s own yes didn’t get out. */
  unsent?: boolean
}

export type Ringing = {
  room: string
  room_name: string
  event: string
  call: string
  from: string
  me: string
  video: boolean
  until: number
  /** When it began to ring, by the server's clock. */
  began: number
}
