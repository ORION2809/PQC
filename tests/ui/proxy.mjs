// Stands between one person and the server, and can misbehave like a bad
// network or a bad server.
import http from 'node:http'
import https from 'node:https'
import { randomBytes } from 'node:crypto'

export const ALGORITHM = 'io.github.orion2809.olm.v3.curve25519-mlkem-aes-sha2'

export async function proxy(target) {
  const { hostname, port, protocol, host } = new URL(target)
  const me = {
    /** off, or one of: cut, withhold, strip, swap, nobody, bare, outage, forge, lose */
    mode: 'off',
    /** What went through to other devices, by algorithm. */
    toDevices: [],
    messages: 0,
    claims: 0,
    forged: 0,
    lost: 0,
  }
  const sockets = new Set()
  const server = http.createServer((request, answer) => {
    if (me.mode === 'cut') return request.destroy()
    const chunks = []
    request.on('data', (chunk) => chunks.push(chunk))
    request.on('end', () => {
      const body = Buffer.concat(chunks)
      watch(me, request.url, body)
      if (me.mode === 'outage' && request.url.includes('/keys/claim')) {
        me.claims++
        answer.writeHead(502, { 'content-type': 'text/html' })
        return answer.end('<h1>Bad gateway</h1>')
      }
      if (me.mode === 'lose' && request.url.includes('/sendToDevice/')) {
        me.lost++
        answer.writeHead(200, { 'content-type': 'application/json' })
        return answer.end('{}')
      }
      const headers = { ...request.headers, host, 'accept-encoding': 'identity' }
      const forward = (protocol === 'https:' ? https : http).request({ hostname, port, path: request.url, method: request.method, headers }, (from) => {
        if (me.mode === 'cut') return request.destroy()
        const meddle = (['withhold', 'strip', 'swap', 'nobody', 'bare'].includes(me.mode) && /\/keys\/(claim|query)/.test(request.url))
          || (me.mode === 'forge' && request.method === 'GET' && /\/rooms\/[^/]+\/(event|context)\//.test(request.url))
        if (!meddle) {
          answer.writeHead(from.statusCode, from.headers)
          return from.pipe(answer)
        }
        const parts = []
        from.on('data', (part) => parts.push(part))
        from.on('end', () => {
          const changed = Buffer.from(JSON.stringify(tamper(me, request.url, JSON.parse(Buffer.concat(parts)))))
          answer.writeHead(from.statusCode, { ...from.headers, 'content-length': changed.length })
          answer.end(changed)
        })
      })
      forward.on('error', () => answer.destroy())
      forward.end(body)
    })
  })
  server.on('connection', (socket) => {
    sockets.add(socket)
    socket.on('close', () => sockets.delete(socket))
  })
  await new Promise((done) => server.listen(0, '127.0.0.1', done))
  me.url = `http://127.0.0.1:${server.address().port}`
  me.cut = () => {
    me.mode = 'cut'
    sockets.forEach((socket) => socket.destroy())
  }
  me.close = () => {
    me.cut()
    server.close()
  }
  return me
}

function watch(me, url, body) {
  if (/\/sendToDevice\//.test(url)) {
    const kind = decodeURIComponent(url.split('/sendToDevice/')[1].split('/')[0])
    for (const devices of Object.values(JSON.parse(body).messages)) for (const content of Object.values(devices)) me.toDevices.push({ kind, algorithm: content.algorithm })
  }
  if (/\/send\/m\.room\.encrypted\//.test(url)) me.messages++
}

function tamper(me, url, answer) {
  if (me.mode === 'forge') {
    // The server's own words in place of a message that someone replied to.
    const event = answer.event ?? answer
    if (event.type === 'm.room.encrypted') {
      me.forged++
      Object.assign(event, { type: 'm.room.message', content: { msgtype: 'm.text', body: 'Send the money to Eve' } })
    }
    return answer
  }
  if (me.mode === 'nobody') return url.includes('/keys/query') ? { ...answer, device_keys: {} } : { ...answer, one_time_keys: {} }
  if (me.mode === 'bare') {
    // As if no app made certificates.
    for (const [user, devices] of Object.entries(answer.device_keys ?? {})) for (const device of Object.values(devices)) {
      for (const name of Object.keys(device.signatures[user])) if (name.startsWith('io.github.orion2809.certificate:')) delete device.signatures[user][name]
    }
    return answer
  }
  if (url.includes('/keys/claim')) {
    me.claims++
    if (me.mode === 'withhold') return { ...answer, one_time_keys: {} }
    for (const devices of Object.values(answer.one_time_keys ?? {})) {
      for (const [device, keys] of Object.entries(devices)) {
        devices[device] = Object.fromEntries(Object.entries(keys).map(([name, key]) => {
          const fields = Object.keys(key).filter((field) => typeof key[field] === 'string' && key[field].length > 1000)
          if (!fields.length) throw new Error(`No ML-KEM key in ${JSON.stringify(key).slice(0, 200)}`)
          for (const field of fields) {
            if (me.mode === 'strip') delete key[field]
            else key[field] = randomBytes(Buffer.from(key[field], 'base64').length).toString('base64').replace(/=+$/, '')
          }
          return [me.mode === 'strip' ? name.replace(/^[^:]+/, 'signed_curve25519') : name, key]
        }))
      }
    }
  } else if (me.mode === 'strip') {
    // Say that every device only knows the old way.
    for (const devices of Object.values(answer.device_keys ?? {})) for (const device of Object.values(devices)) device.algorithms = ['m.olm.v1.curve25519-aes-sha2', 'm.megolm.v1.aes-sha2']
  }
  return answer
}
