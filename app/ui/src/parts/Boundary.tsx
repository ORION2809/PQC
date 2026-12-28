import { Component, type ReactNode } from 'react'
import { CircleAlert } from 'lucide-react'
import { Button, Empty } from './basics'

/** When something in here can't be shown, the rest of the app stays, and there's a way back. */
export class Boundary extends Component<{ children: ReactNode; instead: (again: () => void) => ReactNode }, { failed: boolean }> {
  state = { failed: false }
  static getDerivedStateFromError = () => ({ failed: true })
  render = () => (this.state.failed ? this.props.instead(() => this.setState({ failed: false })) : this.props.children)
}

export function Failed({ what, again, back }: { what: string; again: () => void; back?: () => void }) {
  return (
    <Empty icon={CircleAlert} title={`${what} can’t be shown`} action={
      <div className="pair">
        {back && <Button onClick={back}>Back to chats</Button>}
        <Button look="main" onClick={again}>Try again</Button>
      </div>
    }>
      Something in it surprised Nacre. Nothing is lost.
    </Empty>
  )
}
