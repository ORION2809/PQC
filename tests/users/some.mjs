// Picks some of the twelve by a seed: node some.mjs <seed> <how many>
import { Dice } from './dice.mjs'
import { PEOPLE } from './people.mjs'
const dice = new Dice(`some ${process.argv[2]}`)
console.log(Object.keys(PEOPLE).map((id) => [dice.next(), id]).toSorted(([a], [b]) => a - b).slice(0, Number(process.argv[3])).map(([, id]) => id).join(','))
