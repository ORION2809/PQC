// Puts Synapse and the ticket service behind one address, the way a real
// server does with its reverse proxy. For tests on this computer only.
import http from 'node:http'

http.createServer((request, answer) => {
  const port = request.url.startsWith('/_nacre/call/') ? 8090 : 8008
  const forward = http.request({ host: '127.0.0.1', port, path: request.url, method: request.method, headers: request.headers }, (from) => {
    answer.writeHead(from.statusCode, from.headers)
    from.pipe(answer)
  })
  forward.on('error', () => answer.destroy())
  answer.on('close', () => forward.destroy())
  request.pipe(forward)
}).listen(8018, '127.0.0.1')
