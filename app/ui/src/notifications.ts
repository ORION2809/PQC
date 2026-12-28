import { useEffect } from 'react'
import { gist } from './format'
import { inApp } from './engine'
import { unmarked } from './names'
import { notify, openChat, openRoom, rooms } from './store'
import { inView, PHONE } from './system'
import type { AppState, RoomSummary } from './types'

export async function allowNotifications(): Promise<boolean> {
  if (!('Notification' in window)) return false
  return (await Notification.requestPermission()) === 'granted'
}

/** Shows what's new while the app runs. Nothing about it leaves the device. */
export function useNotifications(state: AppState) {
  const me = state.user_id
  useEffect(() => {
    if (!me) return
    let before: Map<string, RoomSummary> | null = null
    const stop = rooms.subscribe(() => {
      const list = rooms.get()
      if (!list) return
      const unread = list.reduce((sum, room) => sum + (room.muted ? 0 : room.unread), 0)
      document.title = unread ? `(${unread}) Nacre` : 'Nacre'
      for (const room of before ? list : []) {
        const old = before!.get(room.id)
        // The number alone isn't enough: reading one message and getting the next can arrive as one change.
        const newer = room.unread > 0 && (room.at ?? 0) > (old?.at ?? 0) && room.preview?.content.kind === 'message' && !room.preview.content.edited
        const isNew = room.invited ? !old : room.unread > (old?.unread ?? 0) || newer
        const looking = inView() && openRoom.get() === room.id
        if (isNew && !room.muted && !looking && !room.preview?.own && room.preview?.content.kind !== 'blocked') show(room, me)
      }
      before = new Map(list.map((room) => [room.id, room]))
    })
    return () => {
      stop()
      document.title = 'Nacre'
    }
  }, [me])
}

function show(room: RoomSummary, me: string) {
  const { show_content } = notify.get()
  const body = room.invited
    ? 'New invitation'
    : show_content
      ? gist(room.preview?.content, me, room.preview?.sender, room.preview?.name)
      : 'New message'
  post(room, body, room.id)
}

/** Someone calls, or called and nobody answered. */
export function showCall(room: RoomSummary, body: string) {
  if (!room.muted && !inView()) post(room, body, `call ${room.id}`)
}

function post(room: RoomSummary, body: string, tag: string) {
  const { on, show_content } = notify.get()
  if (!on || !('Notification' in window) || Notification.permission !== 'granted') return
  // A phone needs a number and a drawing of one color. It gives the chat back when someone taps.
  const phone = { id: number(tag), icon: 'ic_stat_nacre', extra: { room: room.id } }
  const note = new Notification(show_content ? room.name : 'Nacre', { body: LINUX ? unmarked(body) : body, tag, silent: false, ...(PHONE ? phone : { icon: './icon.svg' }) })
  note.onclick = () => {
    window.focus()
    void openChat(room.id)
    note.close()
  }
}

/** Many desktops on Linux read the text of a notification as a little page, with links and pictures. */
const LINUX = inApp && !PHONE && navigator.userAgent.includes('Linux')

/** The same number for the same words, so that a newer notification takes the place of an older one. */
const number = (text: string) => [...text].reduce((sum, letter) => (Math.imul(sum, 31) + letter.codePointAt(0)!) | 0, 7)

if (inApp && PHONE) {
  void import('@tauri-apps/api/core').then(({ addPluginListener, invoke }) => {
    void addPluginListener('notification', 'actionPerformed', ({ notification }: { notification?: { extra?: { room?: string } } }) => {
      if (notification?.extra?.room) void openChat(notification.extra.room)
    })
    // What was read needs no notification any more.
    const seen = () => {
      const room = openRoom.get()
      if (!room || !inView()) return
      const notifications = [room, `call ${room}`].map((tag) => ({ id: number(tag) }))
      void invoke('plugin:notification|remove_active', { notifications }).catch(() => {})
    }
    openRoom.subscribe(seen)
    document.addEventListener('visibilitychange', seen)
  })
}
