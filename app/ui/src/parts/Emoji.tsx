import { useEffect, useRef, useState } from 'react'
import { kept, useStore } from '../store'

const recent = kept<string[]>('recent-emoji', [], true)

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
const colored = (one: string) => (/^[\u2000-\u2BFF]$/.test(one) ? `${one}\uFE0F` : one)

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
  const pick = (one: string) => {
    recent.set([one, ...last.filter((other) => other !== one)].slice(0, 16))
    onPick(one)
  }
  return (
    <div className="emoji-picker" ref={box} role="dialog" aria-label="Pick an emoji">
      <div className="emoji-tabs" role="tablist">
        {GROUPS.map(([name, all], index) => (
          <button key={name} type="button" role="tab" aria-selected={group === index} aria-label={name} title={name} onClick={() => setGroup(index)}>{colored(split(all)[0])}</button>
        ))}
      </div>
      <div className="emoji-grid">
        {group === 0 && last.length > 0 && <>{last.map((one) => <button key={`r${one}`} type="button" onClick={() => pick(one)}>{one}</button>)}<hr /></>}
        {split(GROUPS[group][1]).map(colored).map((one) => <button key={one} type="button" onClick={() => pick(one)}>{one}</button>)}
      </div>
    </div>
  )
}
