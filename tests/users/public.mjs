// Prints a round's result for GitHub's public log. What was held back is only counted.
import { existsSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
const dir = process.argv[2]
const read = (name) => (existsSync(join(dir, name)) ? readFileSync(join(dir, name), 'utf8') : '')
const result = JSON.parse(read('result.json') || '{}')
console.log('RESULT', JSON.stringify({ ...result, costs: undefined }))
for (const one of result.costs ?? []) console.log('COST', JSON.stringify(one))
const told = new Set()
const log = read('log.jsonl').split('\n').filter(Boolean).flatMap((line) => { try { return [JSON.parse(line)] } catch { return [] } })
const seen = {}
// What happened to this message, and else what this device did last: enough to try it again.
function before(finding) {
  const token = finding.seen?.token ?? /#(\w{6})/.exec(JSON.stringify(finding.seen ?? ''))?.[1]
  const at = finding.at ?? Infinity
  const about = token ? log.filter((one) => one.t <= at && one.kind !== 'checked' && JSON.stringify(one.args ?? one).includes(token)) : []
  const near = about[0] ? log.filter((one) => one.kind === 'trouble' && one.t > about[0].t - 25 && one.t < about.at(-1).t + 25) : []
  const own = log.filter((one) => one.t <= at && one.t > at - 400 && one.gadget === (finding.whose ?? finding.device) && ['move', 'trouble', 'failed'].includes(one.kind) && (one.kind !== 'move' || !/^(say|react|look|wander|back|emoji)$/.test(one.move))).slice(-14)
  // A change that got lost: what happened on that device right after it.
  const then = about[0] && finding.whose ? log.filter((one) => one.t >= about.at(-1).t && one.t < about.at(-1).t + 90 && one.gadget === finding.whose).slice(0, 14) : []
  return [...new Set([...about.slice(-8), ...near.slice(0, 6), ...then, ...(about.length ? [] : own)])].sort((a, b) => a.t - b.t).map((one) => JSON.stringify(one).slice(0, 260))
}
for (const line of read('findings.jsonl').split('\n').filter(Boolean)) {
  const one = JSON.parse(line)
  // Three examples of each are enough.
  if ((seen[one.check] = (seen[one.check] ?? 0) + 1) > 3) continue
  console.log('FINDING', JSON.stringify(one).slice(0, one.seen?.news ? 7000 : /^(unreadable|stranger)$/.test(one.check) ? 6000 : 1800))
  // Everything that this person did in that chat around then.
  if (['lost', 'text-differs'].includes(one.check) && one.seen?.token) {
    const note = log.find((other) => JSON.stringify(other.args ?? '').includes(one.seen.token))
    for (const other of note ? log.filter((other) => Math.abs(other.t - note.t) < 40 && (other.args?.room === note.args.room || other.kind === 'trouble')).slice(0, 25) : []) console.log('  there', JSON.stringify(other).slice(0, 220))
  }
  // What the sender's device went through while it wrote that.
  if (/^unreadable/.test(one.check) && one.seen?.at) {
    const at = (one.seen.at - Date.parse(result.began)) / 1000
    for (const other of log.filter((other) => other.t > at - 60 && other.t < at + 15 && other.gadget?.startsWith(`${one.seen.sender}-`) && ['move', 'trouble'].includes(other.kind)).slice(-12)) console.log('  sender', at.toFixed(1), JSON.stringify(other).slice(0, 200))
  }
  // Who was asked, taken out or left there, and when a device had no connection then.
  if (one.check === 'stranger') for (const other of log.filter((other) => other.t <= one.at && other.t > one.at - 400 && (other.kind === 'trouble' || (other.args?.room === one.room && /person|leave|remove|accept|group|identity/.test(other.move ?? '')))).slice(-25)) console.log('  there', JSON.stringify(other).slice(0, 220))
  // The app showed it and it never went out: what its device did from then on, and what the engine said in the next two minutes.
  if (one.check === 'lost' && one.seen?.at && !told.has(one.seen.token)) {
    told.add(one.seen.token)
    const at = (one.seen.at - Date.parse(result.began)) / 1000
    for (const other of log.filter((other) => other.t > at - 20 && other.t <= one.at && other.gadget === one.device && ['move', 'trouble'].includes(other.kind)).slice(0, 40)) console.log('  its', at.toFixed(1), JSON.stringify(other).slice(0, 160))
    // eslint-disable-next-line no-control-regex
    const lines = read(`world/logs/engine-${one.device}.log`).replace(/\x1b\[[0-9;]*m/g, '').split(/\n(?=\d{4}-\d\d-\d\dT)/)
    const near = lines.filter((line) => { const then = Date.parse(line.slice(0, 27)); return then > one.seen.at - 3000 && then < one.seen.at + 120_000 && /send_queue|upload|nacre_engine|media/.test(line) })
    for (const line of near.slice(0, 40)) console.log('  said', line.slice(11, 300).replace(/\s+/g, ' '))
  }
  if (!one.private) for (const line of before(one)) console.log('  before', line)
}
// What the engine of a device said that got stuck: each thing once, with its first time and how often.
const stuck = read('findings.jsonl').split('\n').filter(Boolean).map((line) => JSON.parse(line)).filter((one) => /^(endless-wait|stands-still|unread-stays|search-misses|stranger|missing|stays-offline|history-won’t-load|unreadable|never-leaves|order|text-differs|failed-stays|lost|deleted-shows|reactions-differ|picture-stays|not-at-home)$/.test(one.check) && !one.private)
for (const device of new Set(stuck.flatMap((one) => [one.device, one.whose]).filter(Boolean))) {
  const said = new Map()
  let all = 0
  // eslint-disable-next-line no-control-regex
  for (const line of read(`world/logs/engine-${device}.log`).replace(/\x1b\[[0-9;]*m/g, '').split(/\n(?=\d{4}-\d\d-\d\dT)/)) {
    const found = /^\S+T(\S+?)\.\d+Z\s+(WARN|ERROR)\s+([^]*)/.exec(line)
    if (!found) continue
    // What surrounds it can be longer than what it says. Two different things would look the same.
    const whole = found[3].replace(/\s+/g, ' '), at = whole.search(/: (nacre|matrix|tantivy|eyeball|livekit)\w*(::\w+)*: /), inner = at > 60 ? `${whole.slice(at + 2, at + 260)} IN ${whole.slice(0, 200)}` : whole
    const what = inner.slice(0, 460), same = /known_events/.test(what) && all++ < 25 ? what : what.replace(/[\d$!][\w:.-]*/g, '').slice(0, 160)
    const one = said.get(same)
    said.set(same, one ? { ...one, times: one.times + 1, last: found[1] } : { first: found[1], times: 1, what })
  }
  console.log(`ENGINE ${device}`)
  for (const one of [...said.values()].slice(-40)) console.log('  ', one.first, one.times > 1 ? `${one.times}x until ${one.last}` : '', one.what)
}
const failed = log.filter((one) => one.kind === 'failed')
for (const one of failed.slice(0, 60)) console.log('FAILED', JSON.stringify({ t: one.t, gadget: one.gadget, move: one.move, calm: one.calm, words: one.words?.slice(0, 700), heading: one.seen?.heading, call: one.seen?.call, toasts: one.seen?.toasts }))
