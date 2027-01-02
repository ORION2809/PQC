// Everything the test users need, on this computer only: the chat server, the media server, the
// ticket service, and for every device an engine and a line to the server of its own. That way one
// person's app can crash, lose the connection, fill its disk or have a wrong clock, and nobody else's.
import { execFileSync, spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { appendFileSync, closeSync, existsSync, mkdirSync, openSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import http from 'node:http'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { DatabaseSync } from 'node:sqlite'
import { gunzipSync } from 'node:zlib'
import { Dice, until, wait } from './dice.mjs'

const here = dirname(fileURLToPath(import.meta.url))
export const REPO = resolve(here, '../..')
export const DOMAIN = 'pqc.localhost'

// For a world with many chats: nobody has to wait for the server's limits.
const HIGH = '{per_second: 1000, burst_count: 10000}'
const MANY = `rc_room_creation: ${HIGH}\nrc_invites: {per_room: ${HIGH}, per_user: ${HIGH}, per_issuer: ${HIGH}}\nrc_joins: {local: ${HIGH}, remote: ${HIGH}}\nrc_joins_per_room: ${HIGH}\n`

/** What the real server allows, from the file that sets it up. With NACRE_LIMITS=real the test server allows no more. */
const REAL = () => [...readFileSync(join(REPO, 'hosting/server/settings.py'), 'utf8').matchAll(/^ {12}"(rc_\w+)": (\{(?:.*\},|[^]*?^ {12}\},))$/gm)].map(([, name, limits]) => `${name}: ${limits.slice(0, -1).replace(/\s+/g, ' ')}\n`).join('')

/** The real server forgets messages after some weeks. With NACRE_KEEP=40s one can wait for that. */
const forgetful = (keep) => `retention: {enabled: true, default_policy: {min_lifetime: 1s, max_lifetime: ${keep}}, allowed_lifetime_min: 1s, allowed_lifetime_max: ${keep}, purge_jobs: [{interval: 10s}]}\nmedia_retention: {local_media_lifetime: ${keep}, remote_media_lifetime: ${keep}}\n`

process.setMaxListeners(200)

/**
 * @param dir a new folder for this world
 * @param offset added to every port, so that several worlds can run side by side
 */
export async function stack(dir, { offset = 0, bin = process.env.NACRE_BIN, python = process.env.PYTHON ?? 'python3', shim = process.env.NACRE_SHIM_LIB, many = false } = {}) {
  mkdirSync(join(dir, 'logs'), { recursive: true })
  mkdirSync(join(dir, 'synapse'), { recursive: true })
  mkdirSync(join(dir, 'shim'), { recursive: true })
  const ports = { synapse: 8008 + offset, livekit: 7880 + offset, tcp: 7881 + offset, udp: 7882 + offset, tickets: 8090 + offset, bridge: 4200 + offset }
  const livekit = { key: `test${randomBytes(6).toString('hex')}`, secret: randomBytes(32).toString('hex') }
  const running = new Map()
  /** With the shim, the clock of the whole world can jump. */
  const world = shim ? { LD_PRELOAD: shim, NACRE_SHIM: join(dir, 'shim') } : {}

  const start = (name, command, args, { cwd = dir, env = {} } = {}) => {
    const log = openSync(join(dir, 'logs', `${name}.log`), 'a')
    const child = spawn(command, args, { cwd, env: { ...process.env, ...env }, stdio: ['ignore', log, log] })
    // Also when the test itself breaks off, nothing keeps running.
    process.once('exit', () => child.kill('SIGKILL'))
    closeSync(log)
    child.on('exit', (code, signal) => {
      if (running.get(name) === child) {
        running.delete(name)
        child.unexpected = !child.asked
        if (child.unexpected) appendFileSync(join(dir, 'logs', 'deaths.log'), `${new Date().toISOString()} ${name} ended by itself: ${code ?? signal}\n`)
      }
    })
    running.set(name, child)
    return child
  }
  const stop = async (name, signal = 'SIGTERM') => {
    const child = running.get(name)
    if (!child) return
    child.asked = true
    const gone = new Promise((done) => child.once('exit', done))
    child.kill(signal)
    await Promise.race([gone, wait(15_000).then(() => child.kill('SIGKILL'))])
    await gone
  }
  const answers = async (url, name) => {
    for (let tries = 0; tries < 240; tries++) {
      if (await fetch(url).then((answer) => answer.ok, () => false)) return
      await wait(250)
    }
    throw new Error(`${name} doesn’t answer: ${readFileSync(join(dir, 'logs', `${name}.log`), 'utf8').slice(-1500)}`)
  }

  const synapse = join(dir, 'synapse')
  if (!existsSync(join(synapse, 'homeserver.yaml'))) {
    execFileSync(python, ['-m', 'synapse.app.homeserver', '--server-name', DOMAIN, '--config-path', 'homeserver.yaml', '--generate-config', '--report-stats=no'], { cwd: synapse, stdio: 'ignore' })
    const file = join(synapse, 'homeserver.yaml')
    writeFileSync(file, readFileSync(file, 'utf8').replace(/port: 8008/, `port: ${ports.synapse}`).replace(/bind_addresses: \[.*\]|- '?::1'?\n\s*/, (found) => (found.startsWith('bind') ? "bind_addresses: ['127.0.0.1']" : '')))
  }
  writeFileSync(join(synapse, 'more.yaml'), `user_directory: {search_all_users: true}\nmax_upload_size: 60M\npresence: {enabled: false}\nrefreshable_access_token_lifetime: ${process.env.NACRE_TOKEN_LIFE ?? '45s'}\n` + (many ? MANY : process.env.NACRE_LIMITS === 'real' ? REAL() : '') + (process.env.NACRE_KEEP ? forgetful(process.env.NACRE_KEEP) : '')
    // The real server has PostgreSQL. This names an empty database there, as in user=synapse,host=127.0.0.1,port=5432,database=round.
    + (process.env.NACRE_DATABASE ? `database: {name: psycopg2, args: {${process.env.NACRE_DATABASE.replace(/=/g, ': ').replace(/,/g, ', ')}}}\n` : ''))
  const startSynapse = async () => {
    start('synapse', python, ['-m', 'synapse.app.homeserver', '-c', 'homeserver.yaml', '-c', join(REPO, 'tests/synapse-extra.yaml'), '-c', 'more.yaml'], { cwd: synapse, env: { ...world, PYTHONPATH: join(REPO, 'hosting/server') } })
    await answers(`http://127.0.0.1:${ports.synapse}/_matrix/client/versions`, 'synapse')
  }
  writeFileSync(join(dir, 'livekit.yaml'), `port: ${ports.livekit}
bind_addresses: ["127.0.0.1"]
rtc: {tcp_port: ${ports.tcp}, udp_port: ${ports.udp}, node_ip: ${process.env.NACRE_TEST_MEDIA_IP ?? "127.0.0.1"}, use_external_ip: false, enable_loopback_candidate: true}
keys: {${livekit.key}: ${livekit.secret}}
`)
  const startMedia = async () => {
    start('livekit', process.env.LIVEKIT ?? 'livekit-server', ['--config', join(dir, 'livekit.yaml')])
    await answers(`http://127.0.0.1:${ports.livekit}`, 'livekit')
  }
  await Promise.all([startSynapse(), startMedia()])
  start('tickets', join(bin, 'nacre-call-token'), [], { env: { MATRIX_SERVER_NAME: DOMAIN, MATRIX_URL: `http://127.0.0.1:${ports.synapse}`, LIVEKIT_URL: `ws://127.0.0.1:${ports.livekit}`, LIVEKIT_KEY: livekit.key, LIVEKIT_SECRET: livekit.secret, LISTEN: `127.0.0.1:${ports.tickets}` } })
  await answers(`http://127.0.0.1:${ports.tickets}/healthz`, 'tickets')

  let next = ports.bridge
  /** One device: an engine with a folder of its own, behind a line of its own. */
  async function device(name, seed) {
    const port = next++
    const folder = join(dir, 'devices', name)
    const own = join(dir, 'shim', name)
    mkdirSync(folder, { recursive: true })
    mkdirSync(own, { recursive: true })
    const wire = await line(ports, seed)
    const env = { ...world, NACRE_SHIM_OWN: own, NACRE_CALL_SERVICE: '', RUST_BACKTRACE: '1',
      // Who was given which key, for a message that somebody can't open.
      RUST_LOG: process.env.RUST_LOG ?? 'warn,matrix_sdk::http_client=off,matrix_sdk::latest_events=off,matrix_sdk_crypto=info,matrix_sdk::news=debug' }
    const version = { bin, ui: process.env.NACRE_UI ?? join(REPO, 'app/ui/dist') }
    const up = async () => {
      start(`engine-${name}`, 'env', ['-u', 'NACRE_CALL_SERVICE', join(version.bin, 'nacre-bridge'), folder, version.ui, `127.0.0.1:${port}`], { env })
      await answers(`http://127.0.0.1:${port}/`, `engine-${name}`)
    }
    await up()
    const set = (file, value) => (value ? writeFileSync(join(own, file), String(value)) : rmSync(join(own, file), { force: true }))
    return {
      name, port, folder, line: wire,
      url: `http://127.0.0.1:${port}/?profile=${name}`,
      log: join(dir, 'logs', `engine-${name}.log`),
      alive: () => running.has(`engine-${name}`),
      pid: () => running.get(`engine-${name}`)?.pid,
      /** The way a phone kills an app: at once, without a word. */
      kill: () => stop(`engine-${name}`, 'SIGKILL'),
      up,
      /** Another version of the app, from the next start on. */
      becomes: (bin, ui) => void Object.assign(version, { bin, ui }),
      clock: (seconds) => set('clock-own', seconds),
      /** With 'search', only for what the search writes. */
      fullDisk: (on) => set('full', on === 'search' ? 2 : on ? 1 : 0),
      close: async () => { await stop(`engine-${name}`, 'SIGKILL'); wire.close() },
    }
  }

  return {
    dir, ports, livekit, device,
    /** Only the way to the server, for an app that brings its own engine. */
    line: (seed, port) => line(ports, seed, port),
    api: `http://127.0.0.1:${ports.synapse}`,
    db: join(synapse, 'homeserver.db'),
    /** What the server's database answers, from whichever kind it is. */
    ask(question) {
      if (process.env.NACRE_DATABASE) {
        const { user, host, port, database } = Object.fromEntries(process.env.NACRE_DATABASE.split(',').map((one) => one.split('=')))
        return JSON.parse(execFileSync('psql', ['-h', host, '-p', port, '-U', user, '-d', database, '-qAtc', `select coalesce(json_agg(t), '[]') from (${question}) t`], { maxBuffer: 2 ** 30 }))
      }
      const db = new DatabaseSync(join(synapse, 'homeserver.db'), { readOnly: true })
      try { db.exec('pragma busy_timeout = 10000'); return db.prepare(question).all() } finally { db.close() }
    },
    /** Everyone's clock jumps, the server's too. Only the media server stays behind. */
    clock: (seconds) => writeFileSync(join(dir, 'shim', 'clock'), String(seconds)),
    /** The server forgets all of a chat but its newest event, as the real one does after some weeks. */
    async forget(room) {
      const ask = (way, path, body, token) => fetch(`http://127.0.0.1:${ports.synapse}${path}`, { method: way, body: body && JSON.stringify(body), headers: token ? { authorization: `Bearer ${token}` } : {} }).then((answer) => answer.json())
      const { access_token: token, user_id: who } = await ask('POST', '/_matrix/client/v3/register', { username: `janitor${Date.now()}`, password: 'not for people', auth: { type: 'm.login.dummy' } })
      const db = new DatabaseSync(join(synapse, 'homeserver.db'))
      db.exec('PRAGMA busy_timeout = 10000')
      db.prepare('UPDATE users SET admin = 1 WHERE name = ?').run(who)
      const { event_id: newest } = db.prepare('SELECT event_id FROM events WHERE room_id = ? ORDER BY topological_ordering DESC, stream_ordering DESC LIMIT 1').get(room)
      db.close()
      const { purge_id: id } = await ask('POST', `/_synapse/admin/v1/purge_history/${encodeURIComponent(room)}/${encodeURIComponent(newest)}`, { delete_local_events: true }, token)
      return until(async () => (await ask('GET', `/_synapse/admin/v1/purge_history_status/${id}`, null, token)).status === 'complete', 20_000)
    },
    stopServer: () => stop('synapse'),
    killServer: () => stop('synapse', 'SIGKILL'),
    startServer: startSynapse,
    freezeMedia: () => running.get('livekit')?.kill('SIGSTOP'),
    wakeMedia: () => running.get('livekit')?.kill('SIGCONT'),
    async restartMedia() { await stop('livekit'); await startMedia() },
    pid: (name) => running.get(name)?.pid,
    alive: (name) => running.has(name),
    async close() { for (const name of [...running.keys()].reverse()) await stop(name, name === 'livekit' ? 'SIGKILL' : 'SIGTERM') },
  }
}

/** The way from one device to the server, good or bad. */
async function line(ports, seed, port = 0) {
  const dice = new Dice(`line ${seed}`)
  const sockets = new Set()
  const me = { told: [], syncs: [], mode: 'good', listening: new Set(), counts: { asked: 0, lost: 0, unanswered: 0, refused: 0 } }
  const server = http.createServer((request, answer) => {
    me.counts.asked++; me.hears?.(request)
    if (/\/sync(\?|$)/.test(request.url)) { me.listening.add(request.socket); answer.on('close', () => me.listening.delete(request.socket)) }
    // Over https the app itself gives a dead connection up after 15 seconds. Here it can't, so the line does.
    if ((request.socket.stale || me.mode === 'hang') && process.env.LINE_GIVES_UP) setTimeout(() => request.socket.destroy(), Number(process.env.LINE_GIVES_UP))
    if (request.socket.stale) return void me.counts.lost++
    // For how many days the server keeps messages. On the real one Caddy says it.
    if (me.keeps && request.url === '/.well-known/nacre/keep' && me.mode === 'good') return void answer.end(String(me.keeps))
    // 'unsent': everything works but messages. 'noticket': everything but joining calls. 'nonews': everything but what others do.
    if (me.mode === 'cut' || (me.mode === 'unsent' && /\/send\/m\.room\./.test(request.url)) || (me.mode === 'noticket' && request.url.startsWith('/_nacre/call/')) || (['nonews', 'halfway'].includes(me.mode) && /\/sync(\?|$)/.test(request.url))) return request.destroy()
    // 'nokeys': the server says that it took a key for someone, and throws it away.
    // The server has ended the session, and the device may keep what it has.
    if (me.mode === 'ended' && request.headers.authorization) { request.resume(); return void answer.writeHead(401, { 'content-type': 'application/json' }).end('{"errcode":"M_UNKNOWN_TOKEN","error":"Access token has expired","soft_logout":true}') }
    if (me.mode === 'ended' && /\/refresh(\?|$)/.test(request.url)) { request.resume(); return void answer.writeHead(401, { 'content-type': 'application/json' }).end('{"errcode":"M_UNKNOWN_TOKEN","error":"Unknown refresh token","soft_logout":true}') }
    if (me.mode === 'nokeys' && request.url.includes('/sendToDevice/')) { me.counts.lost++; request.resume(); return void answer.writeHead(200, { 'content-type': 'application/json' }).end('{}') }
    // Only what a test names never arrives.
    if (me.refuse?.test(request.url)) { me.counts.lost++; return request.destroy() }
    // A server that is busy for a while: the device gives up, and it's done all the same, so many milliseconds later. Once.
    if (me.holds && !me.holds.took && me.holds.path.test(request.url)) {
      const body = [], { holds } = me; holds.took = true
      request.on('data', (part) => body.push(part))
      request.on('end', () => { answer.destroy(); setTimeout(() => http.request({ host: '127.0.0.1', port: ports.synapse, path: request.url, method: request.method, headers: request.headers }, (from) => { holds.did = from.statusCode; from.resume() }).end(Buffer.concat(body)), holds.ms) })
      return
    }
    // Or the server has a problem with just that. `counts.sick`: how often. `refuses`: it has no room for it.
    if (me.sick?.test(`${request.method} ${request.url}`)) { me.counts.sick = (me.counts.sick ?? 0) + 1; request.resume(); return void answer.writeHead(me.refuses ? 403 : 500, { 'content-type': 'application/json', 'access-control-allow-origin': '*' }).end(me.refuses ? '{"errcode":"M_RESOURCE_LIMIT_EXCEEDED","error":"This server has no room right now","admin_contact":""}' : '{"errcode":"M_UNKNOWN","error":"Internal server error"}') }
    // Or isn't there any more, as a file after 30 days.
    if (me.forgot?.test(request.url)) { request.resume(); return void answer.writeHead(404, { 'content-type': 'application/json' }).end('{"errcode":"M_NOT_FOUND","error":"Not found"}') }
    // Or is never answered.
    if (me.hangs?.test(request.url)) return void me.counts.lost++
    // 'ill': the server's database is away. 'toofast': the server wants fewer requests.
    if (['ill', 'toofast'].includes(me.mode) && !/\/sync(\?|$)/.test(request.url)) {
      request.resume()
      return void answer.writeHead(me.mode === 'ill' ? 500 : 429, { 'content-type': 'application/json' }).end(me.mode === 'ill' ? '{"errcode":"M_UNKNOWN","error":"Internal server error"}' : '{"errcode":"M_LIMIT_EXCEEDED","error":"Too Many Requests","retry_after_ms":20000}')
    }
    // 'nolist': only the news fail, each time.
    if (me.mode === 'nolist' && /\/sync(\?|$)/.test(request.url)) { me.counts.nolist = (me.counts.nolist ?? 0) + 1; request.resume(); return void answer.writeHead(500, { 'content-type': 'application/json' }).end('{"errcode":"M_UNKNOWN","error":"Internal server error"}') }
    // 'full': the server's disk is nearly full, and what stands before it takes nothing.
    if (me.mode === 'full' && ['PUT', 'POST'].includes(request.method) && /\/(send|upload|account_data|tags)\//.test(request.url)) { request.resume(); return void answer.writeHead(403, { 'content-type': 'application/json' }).end('{"errcode":"M_RESOURCE_LIMIT_EXCEEDED","error":"This server has no room right now","admin_contact":""}') }
    // 'share': this one person keeps as much there as they may.
    if (me.mode === 'share' && ['PUT', 'POST'].includes(request.method) && /\/(send|account_data|tags)\//.test(request.url)) { request.resume(); return void answer.writeHead(403, { 'content-type': 'application/json' }).end('{"errcode":"M_RESOURCE_LIMIT_EXCEEDED","error":"You keep as much on this server as one person may","admin_contact":""}') }
    // 'nofiles': it's less full, and takes only files no more.
    if (me.mode === 'nofiles' && request.method === 'POST' && /\/_matrix\/media\//.test(request.url)) { request.resume(); return void answer.writeHead(403, { 'content-type': 'application/json' }).end('{"errcode":"M_RESOURCE_LIMIT_EXCEEDED","error":"This server has no room for files right now","admin_contact":""}') }
    // 'nobackup': only the keys that go into the backup don't get there.
    if (me.mode === 'nobackup' && request.method === 'PUT' && /\/room_keys\/keys/.test(request.url)) { me.counts.nobackup = (me.counts.nobackup ?? 0) + 1; request.resume(); return void answer.writeHead(502, { 'content-type': 'text/html' }).end('<h1>Bad gateway</h1>') }
    // 'nohistory': everything but what was said before.
    if (me.mode === 'busy' && /\/register(\?|$)/.test(request.url)) { request.resume(); return void answer.writeHead(429, { 'content-type': 'application/json' }).end('{"errcode":"M_LIMIT_EXCEEDED","error":"Too Many Requests","retry_after_ms":200}') }
    if (me.mode === 'nohistory' && /\/messages(\?|$)/.test(request.url)) return request.destroy()
    // 'files': only what asks for a file gets no answer, as on a connection that died halfway.
    if (me.mode === 'hang' || (me.mode === 'deaf' && /\/sync(\?|$)/.test(request.url)) || (me.mode === 'files' && /\/media\/.*download/.test(request.url))) return void me.counts.lost++
    // 'gate': the server is being started again behind its gate. 'portal': a Wi-Fi answers everything with its own page.
    if (me.mode === 'gate' || me.mode === 'portal') {
      request.resume()
      return void answer.writeHead(me.mode === 'gate' ? 502 : 200, { 'content-type': 'text/html' }).end('<!doctype html><title>Welcome</title><h1>One moment, please</h1>')
    }
    // 'fullshare': the person has filled their share of the server's disk.
    if (me.mode === 'fullshare' && request.method === 'POST' && /\/media\/.*upload/.test(request.url)) {
      request.resume()
      return void answer.writeHead(403, { 'content-type': 'application/json' }).end('{"errcode":"M_USER_LIMIT_EXCEEDED","error":"Media upload limit exceeded","info_uri":"about:blank"}')
    }
    // 'refused': the first two of what the server is to say later come at the moment the sign-in runs out.
    if (me.mode === 'refused' && /\/delayed_event\//.test(request.url) && (me.counts.expired = (me.counts.expired ?? 0) + 1) <= 2) {
      request.resume()
      return void answer.writeHead(401, { 'content-type': 'application/json' }).end('{"errcode":"M_UNKNOWN_TOKEN","error":"Access token has expired","soft_logout":true}')
    }
    // 'toolarge': the server takes no message, and says that it's too long.
    if (me.mode === 'toolarge' && /\/send\/m\.room\./.test(request.url)) {
      request.resume()
      return void answer.writeHead(413, { 'content-type': 'application/json' }).end('{"errcode":"M_TOO_LARGE","error":"event too large"}')
    }
    // 'weak': the server has a rule for passwords, and takes no new one.
    if (me.mode === 'weak' && /\/account\/password/.test(request.url)) {
      request.resume()
      return void answer.writeHead(400, { 'content-type': 'application/json' }).end('{"errcode":"M_PASSWORD_TOO_SHORT","error":"Password must be at least 14 characters long"}')
    }
    const bad = me.mode === 'lossy'
    // The request never arrives.
    if (bad && dice.chance(0.15)) { me.counts.lost++; return request.destroy() }
    if (bad && dice.chance(0.08)) {
      me.counts.refused++
      const busy = dice.chance(0.5)
      request.resume()
      answer.writeHead(busy ? 429 : 502, { 'content-type': 'application/json' })
      return answer.end(busy ? '{"errcode":"M_LIMIT_EXCEEDED","error":"Too fast","retry_after_ms":900}' : '<h1>Bad gateway</h1>')
    }
    // It arrives, but the device never hears of it. Doing it again must not do it twice.
    // `mutes`: the same for what a test names.
    const mute = (bad && request.method !== 'GET' && dice.chance(0.2)) || Boolean(me.mutes?.test(request.url, request.method))
    // 'unheard': once each, the server makes the chat or the account or takes the new password, and its
    // answer gets lost.
    const what = me.mode === 'unheard' && request.method === 'POST' && request.url.match(/\/(createRoom|register|password|deactivate|logout|device_signing\/upload|signatures\/upload)\b/)?.[1]
      // 'lost': the same for everything that isn't only a question. 'deaf': every one, and no news come either.
      // 'halfway': messages arrive, but their answers get lost, and no news come.
      || me.mode === 'halfway' && /\/send\/m\.room\./.test(request.url) && 'send'
      || (me.mode === 'lost' || me.mode === 'deaf') && !/GET/.test(request.method) && !/\/sync(\?|$)/.test(request.url) && `${request.method} ${request.url.split('?')[0]}`
    const slow = me.mode === 'slow' ? dice.between(300, 2500) : bad ? dice.between(0, 600) : /\/sync(\?|$)/.test(request.url) ? 0 : me.far ?? 0
    const port = request.url.startsWith('/_nacre/call/') ? ports.tickets : ports.synapse
    let asked = ''
    setTimeout(() => {
      const forward = http.request({ host: '127.0.0.1', port, path: request.url, method: request.method, headers: request.headers }, (from) => {
        // Only once it flows, or the device gets only the rest.
        const news = () => { if (/\/sync(\?|$)/.test(request.url)) takeDown(request, from, answer, asked) }
        if (mute) { news(); me.counts.unanswered++; from.resume(); return answer.destroy() }
        if (from.statusCode === 200 && /\/device_signing\/upload/.test(request.url)) me.counts.newKeys = (me.counts.newKeys ?? 0) + 1
        if (what && from.statusCode === 200 && (['deaf', 'halfway'].includes(me.mode) || !(me.unheard ??= new Set()).has(what))) { me.unheard?.add(what); me.counts.unheard = (me.counts.unheard ?? 0) + 1; from.resume(); return answer.destroy() }
        // 'code': the server took the invitation code, and its answer to that gets lost once.
        if (me.mode === 'code' && /\/register(\?|$)/.test(request.url) && (me.counts.codes = (me.counts.codes ?? 0) + 1) === 2) { from.resume(); return answer.destroy() }
        if (answer.destroyed) return void news()
        if (request.socket.stale) { news(); return void from.resume() }
        // 'late': what the server says to such a question is on its way for a long time.
        setTimeout(() => {
          if (answer.destroyed) { news(); return void from.resume() }
          answer.writeHead(from.statusCode, from.headers); from.pipe(answer); news()
          // For whoever wants to see what the server said. Not before, or the device gets only the rest.
          if (me.heard) { const parts = []; from.on('data', (part) => parts.push(part)); from.on('end', () => me.heard?.(request, from, Buffer.concat(parts))) }
        }, me.late?.path.test(request.url) && (me.late.body?.test(asked) ?? true) ? me.late.ms : 0)
        from.on('error', () => answer.destroy())
      })
      forward.on('error', () => answer.destroy())
      answer.on('close', () => { if (!answer.writableFinished && /\/download\//.test(request.url)) me.counts.dropped = (me.counts.dropped ?? 0) + 1; if (!mute) forward.destroy() })
      request.on('error', () => forward.destroy())
      if (me.late?.body || /\/sync(\?|$)/.test(request.url)) request.on('data', (part) => { asked += part })
      if (/\/media\/.*\/upload(\?|$)/.test(request.url)) me.counts.uploads = (me.counts.uploads ?? 0) + 1
      // `uploads`: so many bytes of a file go out in a second.
      if (!me.uploads || !/\/media\/.*\/upload(\?|$)/.test(request.url)) return void request.pipe(forward)
      request.on('data', (part) => { request.pause(); forward.write(part); setTimeout(() => request.resume(), part.length / me.uploads * 1000) })
      request.on('end', () => forward.end())
    }, slow)
  })
  // Which messages the server told of in which answer, and whether that got there. Without it nobody can say who lost one.
  const takeDown = (request, from, answer, asked) => {
    const parts = [], began = Date.now(); from.on('data', (part) => parts.push(part))
    from.on('end', () => {
      const end = (arrived) => {
        try {
          const all = Buffer.concat(parts), news = JSON.parse(from.headers['content-encoding'] === 'gzip' ? gunzipSync(all) : all), pos = (url) => new URL(url, 'http://line').searchParams.get('pos')
          const wanted = JSON.parse(asked || '{}'), lists = Object.values(wanted.lists ?? {}).map((one) => `${JSON.stringify(one.ranges)}x${one.timeline_limit}`).join(), own = Object.entries(wanted.room_subscriptions ?? {}).map(([room, one]) => `${room.slice(0, 6)}x${one.timeline_limit}`).join()
          const empty = Object.entries(news.rooms ?? {}).filter(([, one]) => !one.timeline?.length).map(([room, one]) => `${room.slice(0, 6)}${one.limited ? ' limited' : ''}${one.num_live ?? ''}`).join()
          me.syncs.push({ at: began, status: from.statusCode, pos: pos(request.url), next: news.pos, conn: wanted.conn_id, asked: `${lists} ${own}`.trim(), rooms: Object.keys(news.rooms ?? {}).map((room) => room.slice(0, 6)).join(), empty, arrived, code: news.errcode })
          me.syncs.splice(0, me.syncs.length - 6000)
          for (const [room, { timeline = [], limited, initial }] of Object.entries(news.rooms ?? {})) if (timeline.length) me.told.push({ at: began, pos: pos(request.url), next: news.pos, room, limited, initial, arrived, events: timeline.map((one) => one.event_id) })
          me.told.splice(0, me.told.length - 4000)
        } catch {}
      }
      // Whether the last byte went out shows a moment later.
      setTimeout(() => end(answer.writableFinished), 300)
    })
  }
  server.keepAliveTimeout = 60_000
  server.on('connection', (socket) => {
    sockets.add(socket)
    socket.on('error', () => {})
    socket.on('close', () => sockets.delete(socket))
  })
  await new Promise((done) => server.listen(port, '127.0.0.1', done))
  me.url = `http://127.0.0.1:${server.address().port}`
  me.set = (mode) => {
    me.mode = mode; me.unheard = null
    // What is on its way breaks off. A new network also means new connections.
    if (['cut', 'moved', 'deaf', 'gate', 'portal'].includes(mode)) sockets.forEach((socket) => socket.destroy())
    if (mode === 'moved') me.mode = 'good'
    if (['nonews', 'halfway'].includes(mode)) me.listening.forEach((socket) => socket.destroy())
    // What hung goes on hanging until the device gives up, as it does in a tunnel.
    // 'stale': the same for the connections of now, as after a walk out of the Wi-Fi. New ones work.
    if (mode === 'stale') { sockets.forEach((socket) => { socket.stale = true }); me.mode = 'good' }
  }
  me.close = () => { sockets.forEach((socket) => socket.destroy()); server.close() }
  return me
}
