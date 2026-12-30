// Puts Synapse and the ticket service behind one address, the way a real
// server does with its reverse proxy. For tests on this computer only.
import http from 'node:http'

http.createServer((request, answer) => {
  // On a real server nacre-update writes down which version of the app is the newest one.
  if (request.url === '/.well-known/nacre/app' && process.env.NACRE_TEST_NEWEST) return answer.end(process.env.NACRE_TEST_NEWEST)
  const port = request.url.startsWith('/_nacre/call/') ? 8090 : 8008
  const forward = http.request({ host: '127.0.0.1', port, path: request.url, method: request.method, headers: request.headers }, (from) => {
    answer.writeHead(from.statusCode, from.headers)
    from.pipe(answer)
  })
  forward.on('error', () => answer.destroy())
  answer.on('close', () => forward.destroy())
  request.pipe(forward)
}).listen(8018, '127.0.0.1')
