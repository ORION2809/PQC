import { useEffect } from 'react'
import { gist } from './format'
import { notify, openChat, openRoom, rooms } from './store'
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
        const looking = document.hasFocus() && openRoom.get() === room.id
        if (isNew && !room.muted && !looking && !room.preview?.own) show(room, me)
      }
      before = new Map(list.map((room) => [room.id, room]))
    })
  }, [me])
}

function show(room: RoomSummary, me: string) {
  const { on, show_content } = notify.get()
  if (!on || !('Notification' in window) || Notification.permission !== 'granted') return
  const body = room.invited
    ? 'New invitation'
    : show_content
      ? gist(room.preview?.content, me, room.preview?.sender, room.preview?.name)
      : 'New message'
  const note = new Notification(show_content ? room.name : 'Nacre', { body, tag: room.id, icon: './icon.svg', silent: false })
  note.onclick = () => {
    window.focus()
    void openChat(room.id)
    note.close()
  }
}
