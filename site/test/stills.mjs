// npm run stills: a picture of each scene, for the first moment of loading and for browsers without WebGL2.
import { mkdirSync } from 'node:fs'
import { studio } from './still.mjs'
mkdirSync('stills', { recursive: true })
const only = process.argv[2]
for (const [name, w, h, tier, turns] of [['', 1600, 1000, 'high', 12], ['-tall', 780, 1400, 'low', 7], ['-large', 2880, 1800, 'high', 12], ['-wide', 3000, 1200, 'high', 12]]) { if (only && only !== (name || 'wide')) continue; const s = studio(w, h, tier, turns); s.world.layers.forEach((l, i) => s.shoot(`stills/${l.id}${name}.webp`, { u: i, v: i ? .75 : 0, quality: 74 })) }
process.exit(0)
