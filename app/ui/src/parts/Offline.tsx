import { WifiOff } from 'lucide-react'
import { useStore, wrongDate } from '../store'

/** Why nothing goes out. On a phone an open chat covers the list, so both of them say it. */
export function Offline({ inChat }: { inChat?: boolean }) {
  const outOfDate = useStore(wrongDate)
  return (
    <p className={inChat ? 'offline in-chat' : 'offline'}><WifiOff size={15} aria-hidden /> {outOfDate ? 'The server can’t be reached, because its certificate doesn’t fit the date of this device. Check the date and time here.' : navigator.onLine ? 'The server can’t be reached. Messages are sent once it can.' : 'Offline. Messages are sent when you’re back.'}</p>
  )
}
