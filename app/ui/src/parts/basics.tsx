import { X, type LucideIcon } from 'lucide-react'
import { type ButtonHTMLAttributes, type KeyboardEvent as ReactKeyboardEvent, type ReactNode, type RefObject, type TouchEvent, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { createPortal } from 'react-dom'
import { initials } from '../format'
import { giveBack } from '../focus'
import { useFace } from '../media'
import { CLOSED } from '../phase'
import { app, leftChoosing, Store, toasts, useStore } from '../store'
import { guardPresses } from '../system'

/** The mark: a nacre spiral on deep teal. Drawn here so that it can sit on any ground. */
export function Mark({ size = 40, onDark }: { size?: number; onDark?: boolean }) {
  const id = useId()
  return (
    <svg viewBox="0 0 64 64" width={size} height={size} className={`mark ${onDark ? 'on-dark' : ''}`} aria-hidden>
      <defs>
        <linearGradient id={id} x1="0" y1="0" x2="1" y2="1">
          <stop offset="0" stopColor="#fff5e8" /><stop offset=".3" stopColor="#b6e2db" />
          <stop offset=".55" stopColor="#f5cdc2" /><stop offset=".78" stopColor="#c0d1f2" /><stop offset="1" stopColor="#faf0e2" />
        </linearGradient>
      </defs>
      <rect className="mark-ground" width="64" height="64" rx="15" />
      <path d="M32 13c11.6 0 20 8.3 20 18.6C52 42 43.6 50 33 50c-8.7 0-15.5-6.2-15.5-14.2 0-6.9 5.5-12.3 12.5-12.3 5.9 0 10.3 4.2 10.3 9.6 0 4.6-3.5 8.1-7.9 8.1-3.6 0-6.3-2.4-6.3-5.6" fill="none" stroke={`url(#${id})`} strokeWidth="5.5" strokeLinecap="round" />
    </svg>
  )
}

/** Three breathing dots, after "typing". */
export function Dots() {
  return <span className="dots" aria-hidden><i /><i /><i /></span>
}

/** The hue comes from the name, so that people keep their color everywhere. */
const hue = (seed: string) => [...seed].reduce((sum, letter) => (sum * 31 + letter.codePointAt(0)!) % 360, 7)

/** With hundreds of chats all their pictures would be opened and made small at each start, long before anybody scrolls there. */
const nearby = sees('.list-scroll, .timeline, .details-scroll', '600px')

/** The same for photos, a few screens ahead. One that is far away again is let go. */
const around = sees('.timeline', '2500px')
/** What lies in a box that scrolls is only seen ahead by an observer of that box: the margin of the window's own ends at the box. */
function sees(box: string, rootMargin: string) {
  if (typeof IntersectionObserver === 'undefined') return null
  const hears = new WeakMap<Element, (near: boolean) => void>(), eyes = new WeakMap<object, IntersectionObserver>()
  return (here: Element, hear: (near: boolean) => void) => {
    const scrolls = (one: Element | null): Element | null => !one || /auto|scroll/.test(getComputedStyle(one).overflowY) ? one : scrolls(one.parentElement?.closest(box) ?? null)
    const root = scrolls(here.closest(box))
    let eye = eyes.get(root ?? document)
    if (!eye) eyes.set(root ?? document, eye = new IntersectionObserver((all) => all.forEach(({ isIntersecting, target }) => hears.get(target)?.(isIntersecting)), { root, rootMargin }))
    const sure = eye
    hears.set(here, hear)
    sure.observe(here)
    return () => sure.unobserve(here)
  }
}
/** Whether the window is that small, or whatever else is asked, also after it has changed. */
export function useMatches(query: string): boolean {
  const asked = useMemo(() => matchMedia(query), [query])
  return useSyncExternalStore((then) => { asked.addEventListener('change', then); return () => asked.removeEventListener('change', then) }, () => asked.matches)
}

export function useNear(place: RefObject<Element | null>): boolean {
  const [is, set] = useState(!around)
  useEffect(() => {
    return around?.(place.current!, set)
  }, [])
  return is
}

export function Avatar({ name, seed, url, size = 44 }: { name: string; seed: string; url?: string | null; size?: number }) {
  const place = useRef<HTMLSpanElement>(null)
  const [near, setNear] = useState(!nearby)
  useEffect(() => {
    if (near || !url) return
    return nearby!(place.current!, (is) => is && setNear(true))
  }, [near, Boolean(url)])
  const picture = useFace(near ? url : null, seed)
  return (
    <span ref={place} className="avatar" style={{ width: size, height: size, fontSize: size * 0.38, ['--hue' as string]: hue(seed) }} aria-hidden>
      {picture.url ? <img src={picture.url} alt="" draggable={false} /> : initials(name)}
    </span>
  )
}

type ButtonProps = ButtonHTMLAttributes<HTMLButtonElement> & {
  look?: 'main' | 'soft' | 'plain' | 'danger'
  busy?: boolean
  wide?: boolean
}
export function Button({ look = 'soft', busy, wide, className = '', children, disabled, ...rest }: ButtonProps) {
  const place = useRef<HTMLButtonElement>(null)
  useEffect(() => { if (busy === false) giveBack(place.current) }, [busy])
  return (
    <button ref={place} type="button" className={`button ${look} ${wide ? 'wide' : ''} ${className}`} disabled={disabled || busy} aria-busy={busy} {...rest}>
      {busy && <span className="spinner" aria-hidden />}
      {children}
    </button>
  )
}

export function IconButton({ icon: Icon, label, look = '', size = 20, busy, onClick, ...rest }: { icon: LucideIcon; label: string; look?: string; size?: number; busy?: boolean } & ButtonHTMLAttributes<HTMLButtonElement>) {
  return (
    <button type="button" className={`icon-button ${look}`} aria-label={label} title={label} aria-busy={busy} onClick={busy ? undefined : onClick} {...rest}>
      {busy ? <span className="spinner" aria-hidden /> : <Icon size={size} strokeWidth={1.9} aria-hidden />}
    </button>
  )
}

export function Field({ label, hint, error, children }: { label: string; hint?: ReactNode; error?: string | null; children: (id: string) => ReactNode }) {
  const id = useId()
  const said = Boolean(error || hint)
  useLayoutEffect(() => {
    const field = document.getElementById(id)
    if (!field) return
    field.toggleAttribute('aria-invalid', false)
    if (error) field.setAttribute('aria-invalid', 'true')
    if (said) field.setAttribute('aria-describedby', `${id}-said`)
    else field.removeAttribute('aria-describedby')
  }, [id, Boolean(error), said])
  return (
    <div className="field">
      <label htmlFor={id}>{label}</label>
      {children(id)}
      {error ? <p id={`${id}-said`} className="field-error" role="alert">{error}</p> : hint ? <p id={`${id}-said`} className="field-hint">{hint}</p> : null}
    </div>
  )
}

export function Switch({ on, onChange, label, hint, disabled }: { on: boolean; onChange: (on: boolean) => void; label: string; hint?: string; disabled?: boolean }) {
  return (
    <button type="button" role="switch" aria-checked={on} className="row switch-row" onClick={() => onChange(!on)} disabled={disabled}>
      <span className="row-text">
        <span>{label}</span>
        {hint && <small>{hint}</small>}
      </span>
      <span className="switch" aria-hidden><i /></span>
    </button>
  )
}

export function Row({ icon: Icon, title, hint, end, onClick, danger, disabled }: { icon?: LucideIcon; title: ReactNode; hint?: ReactNode; end?: ReactNode; onClick?: () => void; danger?: boolean; disabled?: boolean }) {
  const inside = (
    <>
      {Icon && <span className="row-icon"><Icon size={19} strokeWidth={1.9} aria-hidden /></span>}
      <span className="row-text">
        <span>{title}</span>
        {hint && <small>{hint}</small>}
      </span>
      {end && <span className="row-end">{end}</span>}
    </>
  )
  return onClick ? (
    <button type="button" className={`row ${danger ? 'danger' : ''}`} onClick={onClick} disabled={disabled}>{inside}</button>
  ) : (
    <div className="row">{inside}</div>
  )
}

const FIELDS = '.dialog-content :is(input:not([type=checkbox], [type=radio], [type=range], [type=file], [hidden]), textarea)'

/** Whether this key still belongs to the word that someone puts together, as in Japanese or Chinese.
 *  Safari and the app on a Mac tell of the Enter that ends it only by its number. */
export const composing = (event: ReactKeyboardEvent) => event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229

/** Goes up when a window opens or closes that lies over all others, whatever their z-index. */
export const layers = new Store(0)
export function modal(dialog: HTMLDialogElement) {
  const before = document.activeElement as HTMLElement | null
  dialog.showModal()
  layers.set((n) => n + 1)
  return () => {
    dialog.close()
    // It's out of the page by now, and then the browser doesn't bring the focus back: what is typed next would be lost.
    // On a phone that could bring up a keyboard that was put away.
    const isBack = document.activeElement && document.activeElement !== document.body
    if (!isBack && before?.isConnected && !(matchMedia('(pointer: coarse)').matches && before.matches('input, textarea'))) before.focus({ preventScroll: true })
    layers.set((n) => n + 1)
  }
}

/** Whether a window lies over the page that stands in this part of it. Such a part must not be `inert`: a file that
 *  was picked before and comes late opens a window in it, and that couldn't be pressed, nor anything else. */
export const holdsWindow = (part: Element | null | undefined) => Boolean(part?.querySelector('dialog:modal'))

/** A dialog that keeps the keyboard inside, closes with Escape and gives the focus back. */
/** `onAside`: what Escape, “Back” and a press beside the window do, when that isn't the same as “Close”. */
/** `sudden`: as with `Confirm`, for all of its buttons. */
export function Dialog({ title, onClose, onAside, children, wide, footer, sudden = false }: { title: string; onClose?: () => void; onAside?: () => void; children: ReactNode; wide?: boolean; footer?: ReactNode; sudden?: boolean }) {
  const early = useEarly(sudden)
  const box = useRef<HTMLDialogElement>(null)
  const close = useRef(onClose)
  close.current = onAside ?? onClose
  const opened = useRef(performance.now())
  // When the page moves what it stands in, it stays open but doesn't lie over the rest any more.
  useLayoutEffect(() => {
    if (!box.current?.open || box.current.matches(':modal')) return
    box.current.removeAttribute('open')
    box.current.showModal()
  })
  useEffect(() => {
    const dialog = box.current!
    let here = true
    // Browsers let nobody hold a window open: the second Escape in a row closes it without asking.
    // The app would go on as if it were there, and a question that needs an answer would be gone.
    const gone = () => {
      if (!here || dialog.open) return
      close.current?.()
      setTimeout(() => here && !dialog.open && dialog.showModal())
    }
    dialog.addEventListener('close', gone)
    const shutIt = modal(dialog)
    // Most questions stand in one. Nobody presses there through what another app lays over it.
    guardPresses(1)
    const shut = () => {
      here = false
      guardPresses(-1)
      dialog.removeEventListener('close', gone)
      shutIt()
    }
    // The browser picks the first button, which closes it. Whoever has a keyboard wants to type.
    // On a phone that would bring up the keyboard without being asked.
    if (!matchMedia('(pointer: coarse)').matches) (dialog.querySelector<HTMLElement>(FIELDS) ?? dialog.querySelector<HTMLElement>('.dialog-body'))?.focus()
    return shut
  }, [])
  // The button that was pressed can go with the page it stood on, and then what is typed next goes nowhere.
  const had = useRef<Element | null>(null)
  useEffect(() => {
    const dialog = box.current!
    const note = (event: FocusEvent) => { had.current = event.target as Element }
    dialog.addEventListener('focusin', note)
    return () => dialog.removeEventListener('focusin', note)
  }, [])
  useEffect(() => {
    const dialog = box.current!
    if (!had.current || had.current.isConnected || (document.activeElement && document.activeElement !== document.body)) return
    had.current = null
    const field = wide || matchMedia('(pointer: coarse)').matches ? null : dialog.querySelector<HTMLElement>(FIELDS)
    ;(field ?? dialog.querySelector<HTMLElement>('.dialog-body'))?.focus({ preventScroll: true })
  })
  return (
    <dialog
      ref={box}
      className={`dialog ${wide ? 'wide' : ''}`}
      aria-label={title}
      onCancel={(event) => {
        // One from a window inside of this one comes along here too, and one from the window where
        // the system lets someone pick a file.
        if (event.target !== box.current) return
        event.preventDefault()
        close.current?.()
      }}
      onKeyDown={(event) => {
        if (event.key === 'Escape' && !close.current) event.preventDefault()
        else if (event.currentTarget === (event.target as Element).closest('dialog')) scrollBelow(event)
      }}
      // Two quick clicks on what opened it are no press beside it.
      onMouseDown={(event) => event.target === box.current && performance.now() - opened.current > (sudden ? 700 : 400) && close.current?.()}
    >
      <div className="dialog-body" tabIndex={-1}>
        <header>
          <h2>{title}</h2>
          {onClose && <IconButton icon={X} label="Close" onClick={() => { if (!early) onClose() }} />}
        </header>
        <div className="dialog-content">{children}</div>
        {footer && <footer inert={early}>{footer}</footer>}
      </div>
    </dialog>
  )
}

/** The keys scroll what has the focus. That is the window here, or a button at its edge, and never the long text in it. */
function scrollBelow(event: ReactKeyboardEvent<HTMLDialogElement>) {
  const at = event.target as Element, text = event.currentTarget.querySelector<HTMLElement>('.dialog-content')
  if (!text || event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey || at.closest('input, textarea, select, [role="menu"]')) return
  if (text.contains(at) && !at.matches('.dialog-back')) return
  const page = text.clientHeight * 0.9
  const by = { ArrowDown: 48, ArrowUp: -48, PageDown: page, PageUp: -page, End: text.scrollHeight, Home: -text.scrollHeight, ' ': at.closest('button') ? 0 : event.shiftKey ? -page : page }[event.key]
  if (!by || text.scrollHeight <= text.clientHeight) return
  event.preventDefault()
  text.scrollBy({ top: by })
}

/** When someone last wrote something, on a keyboard or on the glass. */
let wrote = 0
addEventListener('input', () => (wrote = Date.now()), true)
/** Whoever sends something has written it to the end. */
export const endOfWriting = () => void (wrote = 0)
const PAUSE = 1500
const WAITS_AT_MOST = 10_000

/** Around a button that opens the system's window for choosing a file: what the app says if it locks meanwhile. */
export function useChooser() {
  const open = useRef(false)
  useEffect(() => {
    const over = () => { open.current = false }
    addEventListener('pointerdown', over, true)
    return () => {
      removeEventListener('pointerdown', over, true)
      if (open.current && CLOSED.includes(app.get().phase)) leftChoosing()
    }
  }, [])
  return [(field: HTMLInputElement | null) => {
    open.current = true
    field?.addEventListener('cancel', () => { open.current = false }, { once: true })
    field?.click()
  }, () => { open.current = false }] as const
}

/** For a window that opens by itself: it waits until the writer pauses, or it would take the keyboard
 *  away in the middle of a word. Says whether it may show, and what was shown last. */
export function useQuiet(what: string | null): [boolean, string | null] {
  const [shown, setShown] = useState<string | null>(null)
  const writes = Boolean(what && shown !== what && Date.now() - wrote < PAUSE)
  useEffect(() => {
    if (!what || shown === what) return
    if (!writes) return setShown(what)
    const came = Date.now()
    const timer = setInterval(() => {
      if (Date.now() - wrote >= PAUSE || Date.now() - came >= WAITS_AT_MOST) setShown(what)
    }, 100)
    return () => clearInterval(timer)
  }, [what, shown, writes])
  return [!writes, shown]
}

/** The letter that a shortcut goes by. On a Russian or a Greek keyboard the same key gives another one. */
export const letterOf = ({ key, code }: { key: string; code: string }) =>
  (/^[\x20-\x7e]$/.test(key) ? key : code === 'Comma' ? ',' : /^Key[A-Z]$/.test(code) ? code.slice(3) : '').toLowerCase()

/** For a field that is the only one in its window. */
export const onEnter = (act: () => unknown) => (event: ReactKeyboardEvent) => {
  if (event.key !== 'Enter' || composing(event)) return
  event.preventDefault()
  if (!('repeat' in event && event.repeat)) void act()
}

/** `sudden`: it opens by itself, perhaps right under a finger that taps twice. A press counts a moment later. */
/** Nothing can be called back once it's on its way to the server, so for a while the window stays and says no
 *  “Cancel”. When it takes long, it can be closed, and goes on. */
export function useHeld(busy: boolean) {
  const [long, setLong] = useState(false)
  useEffect(() => {
    if (!busy) return
    const timer = setTimeout(() => setLong(true), 8000)
    return () => { clearTimeout(timer); setLong(false) }
  }, [busy])
  return busy && !long
}

/** The button that closes such a window. */
export function Cancel({ busy, onClose }: { busy: boolean; onClose: () => void }) {
  const held = useHeld(busy)
  return <Button look="plain" disabled={held} onClick={onClose}>{busy && !held ? 'Close, it goes on' : 'Cancel'}</Button>
}

export function useEarly(sudden: boolean) {
  const [early, setEarly] = useState(sudden)
  useEffect(() => {
    const timer = setTimeout(() => setEarly(false), 700)
    return () => clearTimeout(timer)
  }, [])
  return early
}

export function Confirm({ title, children, action, danger, sudden = false, onDone }: { title: string; children: ReactNode; action: string; danger?: boolean; sudden?: boolean; onDone: (yes: boolean) => void | Promise<unknown> }) {
  const [busy, setBusy] = useState(false)
  const early = useEarly(sudden)
  const held = useHeld(busy)
  return (
    <Dialog
      title={title}
      onClose={held ? undefined : () => void onDone(false)}
      footer={
        <>
          <Cancel busy={busy} onClose={() => void onDone(false)} />
          <Button
            look={danger ? 'danger' : 'main'}
            busy={busy}
            aria-disabled={early || undefined}
            onClick={async () => {
              if (early) return
              setBusy(true)
              await onDone(true)
              setBusy(false)
            }}
          >
            {action}
          </Button>
        </>
      }
    >
      {children}
    </Dialog>
  )
}

export type MenuEntry = { icon: LucideIcon; label: string; run: () => void; danger?: boolean } | null

/** How long a finger stays before a menu opens, and how far it may move by then: none stays quite still. */
const HOLD = 420
const STILL = 10

/** A finger that stays where it is. An iPhone tells of no right click, so without this it has no menus. */
export function useHold(open: (at: { x: number; y: number; target: Element }) => void) {
  const now = useRef({ x: 0, y: 0, timer: 0, held: false })
  const stop = () => clearTimeout(now.current.timer)
  useEffect(() => stop, [])
  return {
    onTouchStart: (event: TouchEvent) => {
      stop()
      if (event.touches.length > 1) return
      const { clientX: x, clientY: y } = event.touches[0], target = event.target as Element
      now.current = { x, y, held: false, timer: window.setTimeout(() => { now.current.held = true; open({ x, y, target }) }, HOLD) }
    },
    onTouchMove: (event: TouchEvent) => {
      const { clientX, clientY } = event.touches[0]
      if (Math.hypot(clientX - now.current.x, clientY - now.current.y) > STILL) stop()
    },
    onTouchEnd: (event: TouchEvent) => {
      stop()
      // Lifting it isn't a tap on what lies there.
      if (now.current.held) event.preventDefault()
    },
    onTouchCancel: stop,
  }
}

/** Where to put a menu: at the pointer, or below what was pressed with the keyboard. */
export function spot(event: { clientX: number; clientY: number; currentTarget: Element }) {
  if (event.clientX || event.clientY) return { x: event.clientX, y: event.clientY }
  const { left, bottom } = event.currentTarget.getBoundingClientRect()
  return { x: left, y: bottom + 4 }
}

/** A menu at a point on the screen, or a sheet from below on a phone. */
export function Menu({ at, entries, onClose, head }: { at: { x: number; y: number }; entries: MenuEntry[]; onClose: () => void; head?: ReactNode }) {
  const box = useRef<HTMLDivElement>(null)
  const [place, setPlace] = useState<{ left: number; top: number } | null>(null)
  // Its entries change while it's open, for example once a message has been sent, and the window can
  // get smaller. No entry may end up outside.
  const rows = entries.filter((entry) => entry !== null).length
  useLayoutEffect(() => {
    const fit = () => {
      const { offsetWidth: width, offsetHeight: height } = box.current!
      setPlace({
        left: Math.max(8, Math.min(at.x, innerWidth - width - 8)),
        top: Math.max(8, Math.min(at.y, innerHeight - height - 8)),
      })
    }
    fit()
    addEventListener('resize', fit)
    return () => removeEventListener('resize', fit)
  }, [at.x, at.y, rows, Boolean(head)])
  // What is hidden can't have the focus, so this waits until the menu has its place.
  const shown = place !== null
  useEffect(() => {
    if (!shown) return
    const before = document.activeElement as HTMLElement | null
    box.current!.querySelector<HTMLElement>('button')?.focus()
    return () => {
      // As with a dialog: nothing moves for it, no keyboard comes up, and whoever is somewhere else by now stays there.
      const isBack = document.activeElement && document.activeElement !== document.body
      if (!isBack && before?.isConnected && !(matchMedia('(pointer: coarse)').matches && before.matches('input, textarea'))) before.focus({ preventScroll: true })
    }
  }, [shown])
  const close = useRef(onClose)
  close.current = onClose
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || box.current?.contains(event.target as Node)) return
      event.stopPropagation()
      close.current()
    }
    addEventListener('keydown', onKey, true)
    return () => removeEventListener('keydown', onKey, true)
  }, [])
  const move = (step: number) => {
    const all = [...box.current!.querySelectorAll<HTMLElement>('[role=menuitem]')]
    all[(all.indexOf(document.activeElement as HTMLElement) + step + all.length) % all.length]?.focus()
  }
  // On the page's body, so that no pane with a blur or a slide behind it becomes the box it's placed in.
  return createPortal(
    <div className="menu-back" role="dialog" aria-label="Menu" onMouseDown={(event) => event.target === event.currentTarget && onClose()} onContextMenu={(event) => event.preventDefault()}>
      <div
        ref={box}
        className="menu"
        role="menu"
        style={place ?? { visibility: 'hidden' }}
        onKeyDown={(event) => {
          if (event.key === 'Escape') {
            event.stopPropagation()
            return onClose()
          }
          // Nothing lies behind it that could be reached, and it would stay open.
          const step = event.key === 'Tab' ? (event.shiftKey ? -1 : 1) : { ArrowDown: 1, ArrowRight: 1, ArrowUp: -1, ArrowLeft: -1 }[event.key]
          if (!step) return
          event.preventDefault()
          move(step)
        }}
      >
        {head}
        {entries.filter((entry) => entry !== null).map(({ icon: Icon, label, run, danger }) => (
          <button
            key={label}
            type="button"
            role="menuitem"
            className={`menu-entry ${danger ? 'danger' : ''}`}
            onClick={() => {
              onClose()
              run()
            }}
          >
            <Icon size={18} strokeWidth={1.9} aria-hidden />
            {label}
          </button>
        ))}
      </div>
    </div>,
    document.body,
  )
}

export function Toasts() {
  const all = useStore(toasts)
  const layer = useStore(layers)
  const box = useRef<HTMLDivElement>(null)
  // A window makes everything beside it silent for a screen reader, so it stands inside of the topmost one.
  const [inside, setInside] = useState<Element | null>(null)
  useEffect(() => setInside([...document.querySelectorAll('dialog:modal')].at(-1) ?? null), [layer])
  // Over the settings too. Else someone presses a button there, and what went wrong stands behind it.
  useEffect(() => {
    // The window that it was in can be gone. Then this runs once more, where it stands next.
    if (!box.current?.showPopover || !box.current.isConnected) return
    if (box.current.matches(':popover-open')) box.current.hidePopover()
    box.current.showPopover()
  }, [layer, inside])
  // One that comes just as its window closes would stand in a new box from the start, and a screen reader says
  // nothing of that. So the box is there a moment before the words are.
  const [ready, setReady] = useState(false)
  /** Those that were said before the box moved. */
  const said = useRef(new Set<unknown>())
  const here = useRef(all)
  here.current = all
  useEffect(() => {
    const timer = setTimeout(() => setReady(true), 100)
    return () => {
      clearTimeout(timer)
      setReady((was) => {
        if (was) said.current = new Set(here.current.map(({ id }) => id))
        return false
      })
    }
  }, [inside])
  return createPortal(
    <div ref={box} className="toasts" popover="manual" role="status" aria-live="polite">
      {ready && all.map((toast) => (
        <div key={toast.id} className={`toast ${toast.tone}`} aria-hidden={said.current.has(toast.id) || undefined}>{toast.text}</div>
      ))}
    </div>,
    inside ?? document.body,
  )
}

export function Empty({ icon: Icon, title, children, action }: { icon?: LucideIcon; title: string; children?: ReactNode; action?: ReactNode }) {
  return (
    <div className="empty">
      {Icon && <span className="empty-icon"><Icon size={26} strokeWidth={1.7} aria-hidden /></span>}
      <h3>{title}</h3>
      {children && <p>{children}</p>}
      {action}
    </div>
  )
}

/** How tall the text box is by now, or what stands in its place. What floats over the messages, like a small call, stays above it. */
export function measured(footer: HTMLElement | null) {
  if (!footer) return
  const { style } = document.documentElement
  const tell = () => style.setProperty('--composer', `${footer.offsetHeight + parseFloat(getComputedStyle(footer).marginBottom)}px`)
  const observer = new ResizeObserver(tell)
  observer.observe(footer)
  tell()
  return () => {
    observer.disconnect()
    style.removeProperty('--composer')
  }
}

/** The server can fail once while the line is good. Nothing would ask again. */
export function NotLoaded({ problem, again }: { problem: string; again: () => void }) {
  return (
    <div className="stack">
      <p role="alert">This couldn’t be loaded. {problem}</p>
      <Button onClick={again}>Try again</Button>
    </div>
  )
}

/** Among choices of which one counts, the arrows go from one to the next, as a screen reader says they do. */
export function arrows(event: ReactKeyboardEvent<HTMLElement>) {
  const by = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[event.key as 'ArrowUp']
  const all = [...event.currentTarget.querySelectorAll<HTMLElement>('[role=radio]:not(:disabled)')]
  const at = all.indexOf(document.activeElement as HTMLElement)
  if (!by || at < 0) return
  event.preventDefault()
  all[(at + by + all.length) % all.length].focus()
}
