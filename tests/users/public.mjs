// Prints a round's result for GitHub's public log. What was held back is only counted.
import { existsSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
const dir = process.argv[2]
const read = (name) => (existsSync(join(dir, name)) ? readFileSync(join(dir, name), 'utf8') : '')
const result = JSON.parse(read('result.json') || '{}')
console.log('RESULT', JSON.stringify({ ...result, costs: undefined }))
for (const one of result.costs ?? []) console.log('COST', JSON.stringify(one))
const log = read('log.jsonl').split('\n').filter(Boolean).flatMap((line) => { try { return [JSON.parse(line)] } catch { return [] } })
const seen = {}
// What happened to this message, and else what this device did last: enough to try it again.
function before(finding) {
  const token = finding.seen?.token ?? /#(\w{6})/.exec(JSON.stringify(finding.seen ?? ''))?.[1]
  const at = finding.at ?? Infinity
  const about = token ? log.filter((one) => one.t <= at && one.kind !== 'checked' && JSON.stringify(one.args ?? one).includes(token)) : []
  const near = about[0] ? log.filter((one) => one.kind === 'trouble' && one.t > about[0].t - 25 && one.t < about.at(-1).t + 25) : []
  const own = log.filter((one) => one.t <= at && one.t > at - 400 && one.gadget === (finding.whose ?? finding.device) && ['move', 'trouble', 'failed'].includes(one.kind) && (one.kind !== 'move' || !/^(say|react|look|wander|back|emoji)$/.test(one.move))).slice(-14)
  return [...new Set([...about.slice(-8), ...near.slice(0, 6), ...(about.length ? [] : own)])].sort((a, b) => a.t - b.t).map((one) => JSON.stringify(one).slice(0, 260))
}
for (const line of read('findings.jsonl').split('\n').filter(Boolean)) {
  const one = JSON.parse(line)
  // Three examples of each are enough.
  if ((seen[one.check] = (seen[one.check] ?? 0) + 1) > 3) continue
  console.log('FINDING', JSON.stringify(one).slice(0, 1800))
  if (!one.private) for (const line of before(one)) console.log('  before', line)
}
const failed = log.filter((one) => one.kind === 'failed')
for (const one of failed.slice(0, 60)) console.log('FAILED', JSON.stringify({ t: one.t, gadget: one.gadget, move: one.move, calm: one.calm, words: one.words?.slice(0, 700), heading: one.seen?.heading, call: one.seen?.call, toasts: one.seen?.toasts }))
