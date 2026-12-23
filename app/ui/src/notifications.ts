import { useEffect } from 'react'
import { gist } from './format'
import { notify, openChat, openRoom, rooms } from './store'
import { inView } from './system'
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
    return rooms.subscribe(() => {
      const list = rooms.get()
      if (!list) return
      const unread = list.reduce((sum, room) => sum + (room.muted ? 0 : room.unread), 0)
      document.title = unread ? `(${unread}) Nacre` : 'Nacre'
      for (const room of before ? list : []) {
        const old = before!.get(room.id)
        const isNew = room.invited ? !old : room.unread > (old?.unread ?? 0)
        const looking = inView() && openRoom.get() === room.id
        if (isNew && !room.muted && !looking && !room.preview?.own) show(room, me)
      }
      before = new Map(list.map((room) => [room.id, room]))
    })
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
  const note = new Notification(show_content ? room.name : 'Nacre', { body, tag, icon: './icon.svg', silent: false })
  note.onclick = () => {
    window.focus()
    void openChat(room.id)
    note.close()
  }
}
