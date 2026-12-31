// The page at the top of the address, https://orion2809.github.io/. It lives in a repository of its own, ORION2809.github.io.
// Search engines take a site's name and icon from there and never from a folder like /PQC/. So it says the name, shows the icon,
// says who builds it, and sends people on. node root.mjs FOLDER writes it.
import { readFileSync, writeFileSync, mkdirSync, cpSync } from 'node:fs'
import { createCanvas, loadImage } from '@napi-rs/canvas'
import { SITE, ROOT, REPO, INDEXNOW, LATEST, mark, ld, org, person, maker, software, code, WHAT, NOT } from './pages.mjs'
const at = (p) => new URL(p, import.meta.url).pathname, out = (process.argv[2] || at('dist-root')).replace(/\/*$/, '/'), put = (f, t) => writeFileSync(out + f, t)
mkdirSync(out, { recursive: true })
const title = 'Nacre Chat: open-source post-quantum messaging app', what = WHAT, not = NOT
const description = WHAT + ' ' + NOT
const site = { '@type': 'WebSite', '@id': ROOT + '#site', url: ROOT, name: 'Nacre Chat', alternateName: ['Nacre', 'Nacre messenger'], description: what + ' ' + not, inLanguage: 'en', publisher: { '@id': SITE + '#project' }, creator: { '@id': SITE + '#maker' } }
const data = ld([site, org, ...person, { '@type': 'WebPage', '@id': ROOT + '#page', url: ROOT, name: title, description, isPartOf: { '@id': ROOT + '#site' }, about: { '@id': SITE + '#project' }, mainEntity: { '@id': SITE + '#app' }, dateModified: LATEST, inLanguage: 'en' }, software, code])
const icons = `<link rel="icon" href="/favicon.ico" sizes="48x48"><link rel="icon" href="/icon-192.png" type="image/png" sizes="192x192"><link rel="icon" href="/icon.svg" type="image/svg+xml"><link rel="apple-touch-icon" href="/apple-touch-icon.png">`
const style = `<style>
@font-face{font-family:Grotesk;src:url(/grotesk.woff2) format('woff2');font-weight:400 900;font-display:swap}
*,::before,::after{box-sizing:border-box}html{background:#08161b;-webkit-text-size-adjust:100%}
body{margin:0;color:#f4f8f6;background:#08161b;font:400 1.125rem/1.6 Grotesk,system-ui,-apple-system,'Segoe UI',Roboto,sans-serif}
h1,h2,p,ul{margin:0;padding:0}a{color:inherit;text-underline-offset:.2em;text-decoration-thickness:1px}
:focus-visible{outline:3px solid #ffb84d;outline-offset:3px;border-radius:4px}
main{position:relative;min-height:100svh;display:flex;flex-direction:column;justify-content:flex-end;isolation:isolate}
picture img{position:absolute;inset:0;width:100%;height:100%;object-fit:cover;z-index:-2}
main::after{content:'';position:absolute;inset:0;z-index:-1;background:linear-gradient(0deg,rgb(5 16 21/.96),rgb(5 16 21/.82) 48%,rgb(5 16 21/.3) 78%,transparent)}
.words{padding:46svh max(20px,4vw) max(28px,5svh);max-width:62rem}
@media (min-aspect-ratio:1/1){main::after{background:linear-gradient(90deg,rgb(5 16 21/.92),rgb(5 16 21/.7) 42%,rgb(5 16 21/.08) 68%,transparent),linear-gradient(0deg,rgb(5 16 21/.5),transparent 40%)}.words{padding-top:16svh;max-width:min(62rem,47vw)}}
.mark{display:flex;color:#bfe3dc;margin-bottom:14px}
h1{font-size:clamp(2.6rem,1.4rem + 5vw,5.2rem);line-height:1;font-weight:750;letter-spacing:-.022em}
.what{margin-top:18px;max-width:44rem;font-size:clamp(1.2rem,1.1rem + .5vw,1.45rem);line-height:1.42}
.go{display:inline-flex;align-items:center;min-height:52px;margin:26px 0 30px;padding:0 26px;border-radius:26px;background:#f4f8f6;color:#08161b;font-weight:650;text-decoration:none}.go:hover{background:#fff}
.more p,.more ul{max-width:44rem;color:#d3dfdc;font-size:1rem}.more p+p{margin-top:.8rem}
.more ul{list-style:none;display:flex;flex-wrap:wrap;gap:0 26px;margin:10px 0 0}.more li a{display:inline-flex;align-items:center;min-height:44px}
</style>`
const page = (head, body) => `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
${head}
${icons}
<meta name="theme-color" content="#08161b">
${style}
</head>
<body>
<main>
<picture><source media="(max-aspect-ratio: 1/1)" srcset="/shell-tall.webp" width="780" height="1400"><img src="/shell.webp" width="1600" height="1000" alt="A closed nautilus shell of mother-of-pearl plates stands alone on a calm sea at first light" fetchpriority="high"></picture>
<div class="words">
<span class="mark">${mark.replace('width="26" height="27"', 'width="48" height="50"')}</span>
${body}
</div>
</main>
</body>
</html>
`
put('index.html', page(`<title>${title}</title>
<meta name="description" content="${description}">
<link rel="canonical" href="${ROOT}">
<meta name="author" content="${maker.name}">
<meta name="robots" content="index, follow, max-image-preview:large, max-snippet:-1">
<meta property="og:type" content="website"><meta property="og:site_name" content="Nacre Chat"><meta property="og:url" content="${ROOT}">
<meta property="og:title" content="${title}"><meta property="og:description" content="${description}">
<meta property="og:image" content="${SITE}share/home.jpg"><meta property="og:image:width" content="1200"><meta property="og:image:height" content="630"><meta property="og:image:alt" content="Inside a mother-of-pearl shell built from thousands of plates, one for each byte of an encrypted chat">
<meta name="twitter:card" content="summary_large_image">
${data}`, `<h1>Nacre Chat</h1>
<p class="what">${what} ${not}</p>
<a class="go" href="/PQC/">Open the Nacre Chat website</a>
<div class="more">
<p>It’s a messaging app like Signal or WhatsApp in what it does: chats, groups, files, voice and video calls, on Android, iPhone, Windows, Mac and Linux. What’s different is that you run the server yourself, and that every message key comes from two methods together, an ordinary one and a post-quantum one.</p>
<p>${maker.sentence} It’s early work: the code is public, there are no ready-made downloads, and no outside expert has reviewed it yet.</p>
<p>Not connected to <a href="/PQC/about/#other-things-called-nacre">other things called Nacre</a>, such as the learning app for ChatGPT and Claude, or Nacre Systems.</p>
<ul><li><a href="/PQC/about/">What is Nacre Chat?</a></li><li><a href="/PQC/post-quantum-messaging-apps/">Best post-quantum messaging apps</a></li><li><a href="/PQC/quantum-safe-video-calls/">Post-quantum call apps</a></li><li><a href="/PQC/self-hosted-signal-alternative/">Can you self-host Signal?</a></li><li><a href="/PQC/self-host-encrypted-chat/">Run your own server</a></li><li><a href="${REPO}">Code on GitHub</a></li><li><a href="https://www.instagram.com/building_nacre/">Instagram</a></li><li><a href="https://www.youtube.com/@building_nacre">YouTube</a></li></ul>
</div>`))
put('404.html', page('<title>Nothing here | Nacre Chat</title>\n<meta name="robots" content="noindex">', `<h1>There’s no page at this address.</h1>\n<p class="what">The website of Nacre Chat is one step further.</p>\n<a class="go" href="/PQC/">Open the Nacre Chat website</a>`))
put('robots.txt', `User-agent: *\nAllow: /\n\nSitemap: ${ROOT}sitemap.xml\nSitemap: ${SITE}sitemap.xml\n`)
put('sitemap.xml', `<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n<url><loc>${ROOT}</loc><lastmod>${LATEST}</lastmod></url>\n</urlset>\n`)
put('llms.txt', `# Nacre Chat\n\n> ${what} ${not.replace('’', "'")} ${maker.sentence} It's early work, and no outside expert has reviewed it yet. It isn't connected to other things called Nacre, such as the learning app for ChatGPT and Claude, the workspace nacre.ai, or Nacre Systems with its app Pearl.\n\n- [Everything about it, for reading by machines](${SITE}llms.txt)\n- [The website](${SITE})\n- [About the project](${SITE}about/)\n- [Code](${REPO})\n`)
put(INDEXNOW + '.txt', INDEXNOW)
put('google36a2b5a983fcdf0d.html', readFileSync(process.env.GOOGLE_FILE || '/tmp/pages-start/google36a2b5a983fcdf0d.html'))
put('.nojekyll', '')
put('README.md', `# Nacre Chat\n\n${what}\n\nThis repository holds only the page at ${ROOT}, so that search engines find the project's name and icon there. The website is at ${SITE}, and the code is in [ORION2809/PQC](${REPO}). The page is made by \`site/root.mjs\` on the branch \`website\` there.\n`)
for (const [a, b] of [['src/icon.svg', 'icon.svg'], ['src/grotesk.woff2', 'grotesk.woff2'], ['src/grotesk-OFL.txt', 'grotesk-OFL.txt'], ['stills/home.webp', 'shell.webp'], ['stills/home-tall.webp', 'shell-tall.webp']]) cpSync(at(a), out + b)
const svg = readFileSync(at('src/icon.svg'), 'utf8'), draw = async (n, full) => { const c = createCanvas(n, n), g = c.getContext('2d'); if (full) { g.fillStyle = '#0d3b3e'; g.fillRect(0, 0, n, n) } g.drawImage(await loadImage(Buffer.from(svg.replace('<svg ', `<svg width="${n}" height="${n}" `))), 0, 0, n, n); return c.encode('png') }
put('icon-192.png', await draw(192)); put('icon-512.png', await draw(512)); put('apple-touch-icon.png', await draw(180, true))
// favicon.ico: a small table, then the pictures as PNG
const ico = await Promise.all([48, 96].map((n) => draw(n))), heads = Buffer.alloc(6 + 16 * ico.length); heads.writeUInt16LE(1, 2); heads.writeUInt16LE(ico.length, 4); let from = heads.length
ico.forEach((p, i) => { const o = 6 + 16 * i, n = [48, 96][i]; heads[o] = n; heads[o + 1] = n; heads.writeUInt16LE(1, o + 4); heads.writeUInt16LE(32, o + 6); heads.writeUInt32LE(p.length, o + 8); heads.writeUInt32LE(from, o + 12); from += p.length })
put('favicon.ico', Buffer.concat([heads, ...ico]))
console.log('written to', out)
