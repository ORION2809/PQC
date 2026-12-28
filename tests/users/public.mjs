// Prints a round's result for GitHub's public log. What was held back is only counted.
import { existsSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
const dir = process.argv[2]
const read = (name) => (existsSync(join(dir, name)) ? readFileSync(join(dir, name), 'utf8') : '')
const result = JSON.parse(read('result.json') || '{}')
console.log('RESULT', JSON.stringify({ ...result, costs: undefined }))
for (const one of result.costs ?? []) console.log('COST', JSON.stringify(one))
const seen = {}
for (const line of read('findings.jsonl').split('\n').filter(Boolean)) {
  const one = JSON.parse(line)
  // Three examples of each are enough.
  if ((seen[one.check] = (seen[one.check] ?? 0) + 1) <= 3) console.log('FINDING', JSON.stringify(one).slice(0, 1800))
}
const failed = read('log.jsonl').split('\n').filter((line) => line.includes('"kind":"failed"')).map((line) => JSON.parse(line))
for (const one of failed.slice(0, 25)) console.log('FAILED', JSON.stringify({ t: one.t, gadget: one.gadget, move: one.move, calm: one.calm, words: one.words?.slice(0, 260), heading: one.seen?.heading, call: one.seen?.call, toasts: one.seen?.toasts }))
