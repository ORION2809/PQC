import { useEffect, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from 'react'
import { ofAccount, Store, useStore } from '../store'

/** Only until the app ends: what the page keeps isn't encrypted, and these were put into messages. */
const recent = new Store<string[]>([])
localStorage.removeItem('recent-emoji')
ofAccount.push(() => recent.set([]))

const GROUPS: [string, string][] = [
  ['Faces', '😀😃😄😁😆😅🤣😂🙂🙃😉😊😇🥰😍🤩😘😗😚😋😛😜🤪😝🤗🤭🤫🤔🤐🤨😐😑😶😏😒🙄😬😌😔😪🤤😴😷🤒🤕🤢🤮🤧🥵🥶🥴😵🤯🤠🥳😎🤓🧐😕😟🙁😮😯😲😳🥺😦😧😨😰😥😢😭😱😖😣😞😓😩😫🥱😤😡😠🤬😈💀💩🤡👻👽🤖'],
  ['Hands and people', '👋🤚🖐✋🖖👌🤌🤏✌🤞🤟🤘🤙👈👉👆👇☝👍👎✊👊🤛🤜👏🙌👐🤲🤝🙏✍💅🤳💪🦾👀👁👅👄🧠🫀👶🧒👦👧🧑👱👨🧔👩🧓👴👵🙍🙎🙅🙆💁🙋🧏🙇🤦🤷👮🕵💂👷🤴👸🧙🧚🧛🧜🧝🏃💃🕺🧗🏇🏂🏌🏄🚣🏊🚴🧘'],
  ['Hearts', '❤🧡💛💚💙💜🖤🤍🤎💔❣💕💞💓💗💖💘💝💟💯💢💥💫💦💨💣💬💤'],
  ['Animals and nature', '🐶🐱🐭🐹🐰🦊🐻🐼🐨🐯🦁🐮🐷🐸🐵🙈🙉🙊🐔🐧🐦🐤🦆🦅🦉🦇🐺🐗🐴🦄🐝🐛🦋🐌🐞🐜🐢🐍🦎🐙🦑🦐🦀🐡🐠🐟🐬🐳🐋🦈🐊🐅🐆🦓🐘🦏🐪🦒🦘🐎🐑🐐🦌🐕🐈🐓🦃🦚🦜🦢🌵🎄🌲🌳🌴🌱🌿☘🍀🍁🍂🍃🍄🌾💐🌷🌹🌺🌸🌼🌻🌞🌝🌚🌙🌎⭐🌟✨⚡🔥🌈☀⛅☁🌧⛈❄⛄🌊'],
  ['Food', '🍏🍎🍐🍊🍋🍌🍉🍇🍓🍈🍒🍑🥭🍍🥥🥝🍅🍆🥑🥦🥬🥒🌶🌽🥕🥔🍠🥐🍞🥖🧀🥚🍳🥞🧇🥓🍔🍟🍕🌭🥪🌮🌯🥗🍝🍜🍲🍛🍣🍱🥟🍤🍙🍚🍘🍥🍡🍧🍨🍦🥧🧁🍰🎂🍮🍭🍬🍫🍿🍩🍪🌰🥜🍯☕🍵🥤🍶🍺🍻🥂🍷🥃🍸🍹🍾'],
  ['Things and places', '⚽🏀🏈⚾🎾🏐🏉🎱🏓🏸🥊🎽🛹⛸🎿🏆🥇🥈🥉🎯🎳🎮🎲🧩🎨🎭🎤🎧🎼🎹🥁🎷🎺🎸🎻🚗🚕🚙🚌🏎🚓🚑🚒🚚🚜🏍🚲✈🚀🚁⛵🚢🏠🏡🏢🏥🏫🏰🗼🗽⛪🌉🎡🎢⌚📱💻⌨🖥📷🎥📞📺⏰💡🔦💰💳💎🔧🔨🔑🔒🔓🚪🛏🛁🎁🎈🎉🎊📦📬📝📅📌📎✂🔍'],
  ['Signs', '✅❌❎❓❗‼⁉➕➖✔☑🔴🟠🟡🟢🔵🟣⚫⚪🟤🔺🔻🔔🔕🎵🎶➡⬅⬆⬇↩↪🔁🔄🆗🆕🆒🆓🔜🔝♻⚠🚫⛔📵🔞'],
]
const split = (text: string) => Array.from(new Intl.Segmenter('en', { granularity: 'grapheme' }).segment(text), ({ segment }) => segment)
// Older signs are drawn as text unless they ask for color.
const colored = (one: string) => (/^\P{Emoji_Presentation}$/u.test(one) ? `${one}\uFE0F` : one)

export function EmojiPicker({ onPick, onClose }: { onPick: (emoji: string) => void; onClose: () => void }) {
  const last = useStore(recent)
  const [group, setGroup] = useState(0)
  const box = useRef<HTMLDivElement>(null)
  useEffect(() => {
    const away = (event: Event) => {
      const target = event.target as HTMLElement
      if (!box.current?.contains(target) && !target.closest('[aria-label="Emoji"]')) onClose()
    }
    const key = (event: KeyboardEvent) => event.key === 'Escape' && onClose()
    addEventListener('pointerdown', away)
    addEventListener('keydown', key)
    return () => {
      removeEventListener('pointerdown', away)
      removeEventListener('keydown', key)
    }
  }, [onClose])
  // Whoever opened it with the keyboard goes on there with the arrow keys, and Escape brings them back.
  useEffect(() => {
    const from = document.activeElement as HTMLElement | null
    if (!from?.matches('[aria-label="Emoji"]:focus-visible')) return
    const here = box.current
    here!.querySelector<HTMLElement>('.emoji-grid button')?.focus()
    return () => { if (here!.contains(document.activeElement) || document.activeElement === document.body) from.focus() }
  }, [])
  const walk = (event: ReactKeyboardEvent) => {
    const at = document.activeElement as HTMLElement
    if (!event.key.startsWith('Arrow') || !box.current!.contains(at)) return
    event.preventDefault()
    const all = [...at.parentElement!.querySelectorAll<HTMLElement>('button')], now = all.indexOf(at)
    const [left, top] = [at.offsetLeft, at.offsetTop]
    const to = { ArrowLeft: now - 1, ArrowRight: now + 1 }[event.key]
    if (to !== undefined) return all[to]?.focus()
    // The next row up or down, and there whoever stands closest.
    const rows = event.key === 'ArrowDown' ? all.filter((one) => one.offsetTop > top) : all.filter((one) => one.offsetTop < top).reverse()
    const off = (one: HTMLElement) => Math.abs(one.offsetLeft - left)
    rows.filter((one) => one.offsetTop === rows[0].offsetTop).sort((a, b) => off(a) - off(b))[0]?.focus()
  }
  // They stay where they are while it's open. Whoever presses one three times means that one.
  const [row] = useState(last)
  const pick = (one: string) => {
    recent.set([one, ...last.filter((other) => other !== one)].slice(0, 16))
    onPick(one)
  }
  return (
    <div className="emoji-picker" ref={box} role="dialog" aria-label="Pick an emoji" onKeyDown={walk}>
      <div className="emoji-tabs" role="tablist">
        {GROUPS.map(([name, all], index) => (
          <button key={name} type="button" role="tab" aria-selected={group === index} aria-label={name} title={name} onClick={() => setGroup(index)}>{colored(split(all)[0])}</button>
        ))}
      </div>
      <div className="emoji-grid">
        {group === 0 && row.length > 0 && <>{row.map((one) => <button key={`r${one}`} type="button" onClick={() => pick(one)}>{one}</button>)}<hr /></>}
        {split(GROUPS[group][1]).map(colored).map((one) => <button key={one} type="button" onClick={() => pick(one)}>{one}</button>)}
      </div>
    </div>
  )
}
