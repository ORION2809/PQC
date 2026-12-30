// What the test cameras see. Chromium's own test picture is dark green, and so is a picture made of
// nothing: a decoder that gets noise paints parts of it in just that colour. So a stranger who saw
// nothing sometimes seemed to see a quarter of the picture.
import { rmSync, writeFileSync } from 'node:fs'

const [WIDTH, HEIGHT, FRAMES, BLOCK] = [640, 360, 12, 40]
/** The two colour values of this blue. Noise rarely has both. */
export const BLUE = [170, 100]

/** Writes a small film: one blue, in squares whose brightness changes all the time. */
export function film(path) {
  const parts = [Buffer.from(`YUV4MPEG2 W${WIDTH} H${HEIGHT} F10:1 Ip A1:1 C420\n`)]
  for (let frame = 0; frame < FRAMES; frame++) {
    const light = Buffer.alloc(WIDTH * HEIGHT)
    for (let y = 0; y < HEIGHT; y++) for (let x = 0; x < WIDTH; x++) {
      const square = Math.floor(x / BLOCK) * 31 + Math.floor(y / BLOCK) * 17 + frame * 7
      light[y * WIDTH + x] = 85 + ((square * square) % 51)
    }
    parts.push(Buffer.from('FRAME\n'), light, ...BLUE.map((value) => Buffer.alloc((WIDTH * HEIGHT) / 4, value)))
  }
  writeFileSync(path, Buffer.concat(parts))
  process.on('exit', () => rmSync(path, { force: true }))
  return path
}

/** How much of a picture has that blue, from 0 to 1. Gets the bytes of a canvas, and runs in pages too. */
export function share(data, [u, v] = BLUE) {
  let count = 0
  for (let at = 0; at < data.length; at += 4) {
    const [red, green, blue] = [data[at], data[at + 1], data[at + 2]]
    const near = [128 - 0.148 * red - 0.291 * green + 0.439 * blue - u, 128 + 0.439 * red - 0.368 * green - 0.071 * blue - v]
    if (data[at + 3] > 0 && near.every((one) => Math.abs(one) < 14)) count++
  }
  return +(count / (data.length / 4)).toFixed(2)
}
