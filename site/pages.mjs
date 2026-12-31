// Turns src/pages/*.html into whole pages, and says the same things again in the forms that machines read:
// titles, descriptions, structured data, a sitemap and llms.txt. Everything a page says is in its HTML, no script needed.
import { createHash } from 'node:crypto'
import { readFileSync, readdirSync, writeFileSync, mkdirSync, existsSync } from 'node:fs'
const at = (p) => new URL(p, import.meta.url).pathname
export const SITE = (process.env.SITE_URL || 'https://orion2809.github.io/PQC/').replace(/\/*$/, '/')
/** The top of the same address. Google takes a site's name and icon from there only, never from a folder, so the name lives there: see root.mjs. */
export const ROOT = new URL('/', SITE).href
export const FLAT = !!process.env.FLAT // one folder without subfolders, for a preview that can't open folders
export const INDEXNOW = '0155590a3994142e7c3910c79fe4c154'
export const COMMIT = '235b98e', REPO = 'https://github.com/ORION2809/PQC', PUBLISHED = '2026-12-29', CHANGED = '2026-12-29', LATEST = '2026-12-31' // the day of the newest page
const day = (d) => new Date(d + 'T12:00Z').toLocaleDateString('en-GB', { day: 'numeric', month: 'long', year: 'numeric', timeZone: 'UTC' })
const esc = (s) => s.replace(/&(?!\w+;)/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;')
const plain = (s) => s.replace(/<[^>]+>/g, '').replace(/&amp;/g, '&').replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/\s+/g, ' ').trim()
const id = (s) => plain(s).toLowerCase().replace(/[’']/g, '').replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '')

export function load() {
  const order = ['post-quantum-messaging-apps', 'did-ai-break-rsa', 'quantum-encrypted-chat-app', 'is-matrix-quantum-safe', 'post-quantum-group-chats', 'quantum-safe-video-calls', 'self-hosted-post-quantum-messenger', 'self-hosted-signal-alternative', 'post-quantum-team-chat', 'check-what-your-matrix-server-can-read', 'harvest-now-decrypt-later', 'post-quantum-encryption-cost',
    'post-quantum-matrix', 'post-quantum-double-ratchet', 'build-a-post-quantum-messenger', 'what-a-chat-server-sees', 'self-host-encrypted-chat', 'post-quantum-calls', 'about']
  const found = readdirSync(at('src/pages')).map((f) => f.replace('.html', ''))
  if (found.sort().join() !== [...order].sort().join()) throw new Error('src/pages and the list in pages.mjs differ')
  return order.map((slug) => { const t = readFileSync(at(`src/pages/${slug}.html`), 'utf8'), m = t.match(/^<!--(\{[\s\S]*?\})-->/); return { slug, ...JSON.parse(m[1]), body: t.slice(m[0].length) } })
}
/** On a phone each row of a table becomes a block, so every cell gets its column's name, and roles keep it a table for screen readers. */
const tables = (html) => html.replace(/<table>[\s\S]*?<\/table>/g, (t) => { const names = [...t.matchAll(/<th scope="col">(.*?)<\/th>/g)].map((m) => plain(m[1])); return t.replace('<table>', '<table role="table">').replace(/<(thead|tbody)>/g, '<$1 role="rowgroup">').replace(/<tr>([\s\S]*?)<\/tr>/g, (_, r) => { let k = 0; return '<tr role="row">' + r.replace(/<(th scope="(col|row)"|td)( class="n")?>/g, (_, tag, kind, c) => `<${tag}${c || ''} role="${kind === 'col' ? 'columnheader' : kind === 'row' ? 'rowheader' : 'cell'}"${kind ? (k++, '') : names.length < 3 ? '' : ` data-l="${esc(names[k++])}"`}>`) + '</tr>' }) })
export const url = (slug) => SITE + (slug ? slug + '/' : '')
export const mark = '<svg viewBox="12 8 46 48" width="26" height="27" aria-hidden="true"><path d="M32 13c11.6 0 20 8.300 20 18.600C52 42 43.600 50 33 50c-8.700 0-15.500-6.200-15.500-14.200 0-6.900 5.500-12.300 12.500-12.300 5.900 0 10.300 4.200 10.300 9.600 0 4.600-3.500 8.100-7.900 8.100-3.600 0-6.300-2.400-6.300-5.600" fill="none" stroke="currentColor" stroke-width="5.500" stroke-linecap="round"/></svg>'

/** What it is, word for word the same on every page, in the data, in the readme and at the top of the address. */
export const WHAT = 'Nacre Chat is an open-source messenger for post-quantum encrypted chats and calls between people, on a server of your own.', NOT = 'It isn’t an AI chatbot or a plugin for one.'
/** What else has the name. Search engines and AI answers mixed these up on 30 December 2026. */
const APART = 'A messenger for chats and calls between people. Not an AI chatbot or a plugin for one, and not connected to other things called Nacre: the learning app for ChatGPT and Claude (nacrelearning.com), the workspace for teams and AI agents (nacre.ai), Nacre Software Services, Nacre Systems with its app Pearl, or the app that checks seafarers’ certificates.'

/** Who makes it, in their own words. As long as the name is empty, no page and no data says anything about them. */
export const maker = JSON.parse(readFileSync(at('src/maker.json'), 'utf8'))
if (!maker.name && (maker.sentence || maker.about || maker.links.length)) throw new Error('src/maker.json: details without a name')
if (maker.name && !maker.sentence.includes(maker.name)) throw new Error('src/maker.json: the sentence has to hold the name')
export const person = maker.name ? [{ '@type': 'Person', '@id': SITE + '#maker', name: maker.name, jobTitle: maker.jobTitle, description: maker.sentence, url: url('about') + '#who-builds-nacre-chat', sameAs: [...maker.links.map((l) => l[1]), ...(maker.alsoAt || [])] }] : []
const makerLinks = maker.links.map(([name, to]) => `<a href="${to}">${name}</a>`).join(', ')
const making = {
  page: maker.name ? `<section><h2>Who builds Nacre Chat?</h2>\n<p><b>${maker.sentence}</b> ${maker.about}</p>\n<p>All of it is public: ${makerLinks}.</p>\n</section>` : '',
  question: maker.name ? `<details><summary>Who builds Nacre Chat?</summary><p>${maker.sentence} ${maker.about}</p></details>\n    ` : '',
  foot: maker.name ? `<p>${maker.sentence.replace('Nacre Chat', `<a href="${ROOT}">Nacre Chat</a>`)}</p>` : '', // the link to the front page, so that search engines find their way there from every page
  line: maker.name ? `- ${maker.sentence} ${maker.about.replace(/’/g, "'")}\n` : '',
}
/** true as soon as the page at the top of the address is online: from then on the data names that page as the site. */
const TOP = true, WEBSITE = TOP ? ROOT : SITE
export const org = { '@type': 'Organization', '@id': SITE + '#project', name: 'Nacre Chat', alternateName: ['Nacre', 'Nacre messenger', 'building_nacre'], disambiguatingDescription: APART, url: SITE, logo: SITE + 'icon-512.png', ...(maker.name ? { founder: { '@id': SITE + '#maker' } } : {}), sameAs: [REPO, 'https://www.instagram.com/building_nacre/', 'https://www.youtube.com/@building_nacre'] }
export const site = { '@type': 'WebSite', '@id': WEBSITE + '#site', url: WEBSITE, name: 'Nacre Chat', alternateName: ['Nacre', 'Nacre messenger', ...(TOP ? [new URL(ROOT).host] : [])], description: WHAT + ' ' + NOT, disambiguatingDescription: APART, inLanguage: 'en', publisher: { '@id': SITE + '#project' }, ...(maker.name ? { creator: { '@id': SITE + '#maker' } } : {}) }
export const software = {
  '@type': 'SoftwareApplication', '@id': SITE + '#app', name: 'Nacre Chat', alternateName: ['Nacre', 'Nacre messenger'], sameAs: [REPO], url: SITE, image: SITE + 'share/home.jpg', applicationCategory: 'CommunicationApplication',
  disambiguatingDescription: APART,
  description: WHAT + ' ' + NOT + ' Every message key comes from X25519 and ML-KEM together. Early work: no outside expert has reviewed it, and there are no ready-made downloads.',
  operatingSystem: 'Android, iOS, Windows, macOS, Linux', isAccessibleForFree: true, offers: { '@type': 'Offer', price: '0', priceCurrency: 'USD' }, license: REPO + '/blob/main/LICENSE', softwareHelp: { '@type': 'CreativeWork', name: 'Readme', url: REPO + '#readme' }, releaseNotes: REPO + '#what-isnt-ready', creativeWorkStatus: 'In development', author: maker.name ? [{ '@id': SITE + '#maker' }, { '@id': SITE + '#project' }] : { '@id': SITE + '#project' }, ...(maker.name ? { creator: { '@id': SITE + '#maker' } } : {}),
  featureList: ['Chats for two and for groups', 'Encrypted files and voice messages', 'Voice and video calls with end-to-end encrypted sound and pictures', 'Your own server: Synapse and LiveKit, unmodified'],
}
const code = { '@type': 'SoftwareSourceCode', '@id': REPO + '#code', name: 'Nacre Chat', codeRepository: REPO, license: 'https://www.apache.org/licenses/LICENSE-2.0', programmingLanguage: ['Rust', 'JavaScript'], ...(maker.name ? { author: { '@id': SITE + '#maker' } } : {}), targetProduct: { '@id': SITE + '#app' } }
export const ld = (graph) => `<script type="application/ld+json">${JSON.stringify({ '@context': 'https://schema.org', '@graph': graph }).replace(/</g, '\\u003c')}</script>`

/** Our own films, from our own server: no player of someone else, so nobody else learns who watches. */
const films = JSON.parse(readFileSync(at('src/films.json'), 'utf8'))
const film = (n, root) => { const f = films[n]; if (!f) throw new Error('no film ' + n); return `<figure class="film" id="film-${n}"><video controls playsinline preload="none" width="720" height="1280" poster="${root}films/${n}.jpg" aria-label="${esc(f.title)}"><source src="${root}films/${n}.mp4" type="video/mp4"></video><figcaption><b>${f.title}</b><span>${f.about}</span>${f.note ? `<span>${f.note}</span>` : ''}<span class="where">${f.seconds} seconds, made with AI. ${f.youtube ? `Also <a href="${f.youtube}">on YouTube</a>.` : `More on <a href="https://www.youtube.com/@building_nacre">YouTube</a>.`}</span><details><summary>What’s said in the film</summary><p>${f.words}</p></details></figcaption></figure>` }
const video = (n, slug) => { const f = films[n]; return { '@type': 'VideoObject', '@id': `${url(slug)}#film-${n}`, name: f.title, description: f.about, thumbnailUrl: [`${SITE}films/${n}.jpg`], contentUrl: `${SITE}films/${n}.mp4`, uploadDate: f.date + 'T19:00:00+05:30', duration: `PT${f.seconds}S`, transcript: f.words, inLanguage: 'en', isFamilyFriendly: true, publisher: { '@id': SITE + '#project' }, isPartOf: { '@id': url(slug) + '#article' }, ...(f.youtube ? { sameAs: f.youtube } : {}) } }
const filmsIn = (p) => [...p.body.matchAll(/\{\{film:([\w-]+)\}\}/g)].map((m) => m[1])

/** What both kinds of page have in their head. */
export const head = ({ slug, title, description, image, alt, type = 'article' }) => `<title>${esc(title)}</title>
<meta name="description" content="${esc(description)}">
<link rel="canonical" href="${url(slug)}">
${maker.name && (slug === '' || slug === 'about') ? `<meta name="author" content="${esc(maker.name)}">\n` : ''}<meta name="robots" content="index, follow, max-image-preview:large, max-snippet:-1">
<meta property="og:type" content="${type}"><meta property="og:site_name" content="Nacre Chat"><meta property="og:url" content="${url(slug)}">
<meta property="og:title" content="${esc(title)}"><meta property="og:description" content="${esc(description)}">
<meta property="og:image" content="${SITE}share/${image}.jpg"><meta property="og:image:width" content="1200"><meta property="og:image:height" content="630"><meta property="og:image:alt" content="${esc(alt)}">
<meta name="twitter:card" content="summary_large_image">
<link rel="alternate" type="application/atom+xml" title="Nacre Chat: new pages" href="${SITE}feed.xml">`

/** {{home}}, {{p:slug}}, {{code:path}} and {{still:name|alt|caption}} in the words become links and pictures. */
export function fill(html, root, pages) {
  const link = (slug) => { if (!pages.some((p) => p.slug === slug)) throw new Error('no page ' + slug); return FLAT ? slug + '.html' : `${root}${slug}/` }
  return html.replace(/\{\{maker\}\}\n?/g, making.page).replace(/\{\{home\}\}/g, FLAT ? 'index.html' : root || './').replace(/\{\{p:([\w-]+)\}\}/g, (_, s) => link(s))
    .replace(/\{\{site\}\}/g, SITE).replace(/\{\{code:([^}]+)\}\}/g, (_, p) => `${REPO}/blob/${/^(docs\/\w+(-2)?\.md|[A-Z]+(\.md)?)(#|$)/.test(p) ? 'main' : COMMIT}/${p}`)
    .replace(/\{\{film:([\w-]+)\}\}/g, (_, n) => film(n, FLAT ? '' : root))
    .replace(/\{\{still:([^|]+)\|([^|]+)\|([^}]+)\}\}/g, (_, n, alt, cap) => `<figure class="pic"><img src="${FLAT ? '' : root}stills/${n}.webp" width="1600" height="1000" loading="lazy" decoding="async" alt="${esc(alt)}"><figcaption>${cap}</figcaption></figure>`)
}
const card = (p, root) => `<li><a href="{{p:${p.slug}}}"><img src="${root}stills/${p.hero}.webp" width="1600" height="1000" loading="lazy" decoding="async" alt=""><b>${p.h1}</b><span>${p.card}</span></a></li>`
export const cards = (pages, root) => `<ul class="cards">${pages.map((p) => card(p, root)).join('')}</ul>`
export const list = (pages) => `<ul class="plain">${pages.map((p) => `<li><a href="{{p:${p.slug}}}">${p.h1}</a></li>`).join('')}</ul>`
const by = (pages, group) => pages.filter((p) => p.group === group)
/** At the end of a page: the five that go on from there with pictures, and the others as a list. */
const next = (p, pages, root) => { const near = p.related.map((s) => { const x = pages.find((q) => q.slug === s); if (!x || x === p) throw new Error(p.slug + ' names ' + s); return x }); return cards(near, root) + `<h3>All the other pages</h3>` + list(pages.filter((q) => q !== p && !near.includes(q))) }
export const words = (p) => plain(p.body).split(' ').length

function page(p, pages) {
  const root = FLAT ? '' : '../', heads = []
  const body = tables(p.body.replace(/\{\{maker\}\}\n?/g, making.page.replace(/<section id="[^"]*">/, '<section>'))).replace(/<section>\s*<h2>(.*?)<\/h2>/g, (_, h) => { heads.push([id(h), h]); return `<section id="${id(h)}">\n<h2>${h}</h2>` })
  const asked = [...p.body.matchAll(/<h3>([^<]*\?)<\/h3>\s*<p>([\s\S]*?)<\/p>/g)].map(([, q, a]) => ({ '@type': 'Question', name: plain(q), acceptedAnswer: { '@type': 'Answer', text: plain(a) } }))
  const about = (p.about || []).map(([name, sameAs]) => ({ '@type': 'Thing', name, sameAs })), n = words(p)
  const graph = [org, site, ...person, ...(p.slug === 'about' ? [software, code] : []), { '@type': p.slug === 'about' ? 'AboutPage' : 'TechArticle', '@id': url(p.slug) + '#article', headline: p.h1, description: p.description, url: url(p.slug), mainEntityOfPage: url(p.slug), image: [`${SITE}share/${p.slug}.jpg`, `${SITE}stills/${p.hero}.webp`], datePublished: p.published || PUBLISHED, dateModified: p.changed || CHANGED, inLanguage: 'en', isAccessibleForFree: true, wordCount: n, author: { '@id': SITE + '#project' }, publisher: { '@id': SITE + '#project' }, isPartOf: { '@id': WEBSITE + '#site' }, about, ...(p.slug === 'about' ? { mainEntity: { '@id': SITE + '#project' } } : {}) },
    ...filmsIn(p).map((n) => video(n, p.slug)),
    ...(asked.length > 2 ? [{ '@type': 'FAQPage', '@id': url(p.slug) + '#questions', isPartOf: { '@id': url(p.slug) + '#article' }, mainEntity: asked }] : []),
    { '@type': 'BreadcrumbList', itemListElement: [{ '@type': 'ListItem', position: 1, name: 'Nacre Chat', item: ROOT }, { '@type': 'ListItem', position: 2, name: p.h1, item: url(p.slug) }] }]
  return fill(`<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
${head({ ...p, image: p.slug, alt: p.heroAlt })}
<meta property="article:modified_time" content="${p.changed || CHANGED}"><meta property="article:published_time" content="${p.published || PUBLISHED}">
<meta name="theme-color" content="#0a1a20">
<link rel="icon" href="${root}icon-96.png" type="image/png" sizes="96x96"><link rel="icon" href="${root}icon.svg" type="image/svg+xml">
<link rel="preload" href="${root}grotesk.woff2" as="font" type="font/woff2" crossorigin>
<link rel="stylesheet" href="${root}read.css">
${ld(graph)}
</head>
<body>
<a class="skip" href="#words">Skip to the words</a>
<main>
<div class="hero">
<picture><source media="(max-aspect-ratio: 1/1)" srcset="${root}stills/${p.hero}-tall.webp" width="780" height="1400"><img src="${root}stills/${p.hero}.webp" width="1600" height="1000" alt="${esc(p.heroAlt)}" fetchpriority="high"></picture>
<header><a class="mark" href="{{home}}">${mark}Nacre</a><a class="calm" href="{{home}}#h-deep">Questions</a><a class="calm" href="{{p:about}}">About</a><a class="go" href="${REPO}">Code<span class="long">&nbsp;on GitHub</span></a></header>
<div class="title"><p class="crumb"><a href="{{home}}">See it in 3D, byte by byte</a></p><h1>${p.h1.replace(/ML-KEM/g, '<span class="nb">ML-KEM</span>')}</h1><p class="deck">${p.deck}</p><p class="dates">Checked on <time datetime="${p.checked || CHANGED}">${day(p.checked || CHANGED)}</time>. About ${Math.max(3, Math.round(n / 220))} minutes to read.</p></div>
</div>
<div class="sheet" id="words">
<div class="toc"><nav aria-labelledby="on"><h2 id="on">On this page</h2><ol>${heads.map(([i, h]) => `<li><a href="#${i}">${h}</a></li>`).join('')}</ol></nav></div>
<article>${body}
<section id="how-this-page-was-made"><h2>How this page was made</h2><p class="notes">Written with AI for the Nacre project, from the project’s own design, code and test results and the pages linked here, and checked against them on ${day(p.checked || CHANGED)}. Links into the code point at one commit, so they stay right. Something wrong? Please <a href="${REPO}/issues">open an issue</a>.</p></section>
</article>
</div>
</main>
<section class="next" aria-labelledby="more"><h2 id="more">Read on</h2>${next(p, pages, root)}</section>
<footer>${making.foot}<p>Nacre Chat is early work, and no outside expert has reviewed it yet. Don’t rely on it for anything sensitive. Free under the <a href="${REPO}/blob/main/LICENSE">Apache License 2.0</a>, without any warranty.</p><p>This page has no cookies, no tracking and no scripts, and loads nothing from anyone else.</p><p>Follow the build on <a href="https://www.instagram.com/building_nacre/">Instagram</a> and <a href="https://www.youtube.com/@building_nacre">YouTube</a>, and read <a href="${REPO}">the code on GitHub</a>.</p></footer>
</body>
</html>
`, root, pages)
}

export function writePages(out) {
  // Each page asks for the script and the styles by their content, so nobody gets a new page with an old script.
  const stamp = (t) => FLAT ? t : t.replace(/((?:src|href)="[^"]*?)(main\.js|style\.css|read\.css)"/g, (_, a, f) => `${a}${f}?v=${createHash('sha256').update(readFileSync(at(`${out}/${f}`))).digest('hex').slice(0, 10)}"`)
  const pages = load(), put = (f, t) => { if (f.endsWith('.html')) t = stamp(t); mkdirSync(at(`${out}/${f}`).replace(/[^/]*$/, ''), { recursive: true }); writeFileSync(at(`${out}/${f}`), t) }
  for (const p of pages) put(FLAT ? p.slug + '.html' : p.slug + '/index.html', page(p, pages))
  // the first page: its words stay in src/index.html
  const home = JSON.parse(readFileSync(at('src/home.json'), 'utf8')); let t = readFileSync(at('src/index.html'), 'utf8').replace('<!--maker-->', making.question).replace('<!--maker-foot-->', making.foot)
  const qa = [...t.matchAll(/<details><summary>(.*?)<\/summary><p>(.*?)<\/p><\/details>/g)].map(([, q, a]) => ({ '@type': 'Question', name: plain(q), acceptedAnswer: { '@type': 'Answer', text: plain(a) } }))
  t = t.replace('<!--head-->', head({ slug: '', ...home, image: 'home', type: 'website' })).replace('<!--ld-->', ld([org, site, ...person, { '@type': 'WebPage', '@id': SITE + '#page', url: SITE, name: home.title, description: home.description, isPartOf: { '@id': WEBSITE + '#site' }, about: { '@id': SITE + '#app' }, inLanguage: 'en' }, software, code, { '@type': 'FAQPage', '@id': SITE + '#questions', isPartOf: { '@id': SITE + '#page' }, mainEntity: qa }])).replace('<!--ask-->', cards(by(pages, 'ask'), '')).replace('<!--deep-->', cards(by(pages, 'deep'), ''))
  put('index.html', fill(t, '', pages))
  put('404.html', `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>Nothing here | Nacre</title><meta name="robots" content="noindex"><link rel="icon" href="${SITE}icon.svg"><link rel="stylesheet" href="${SITE}read.css"></head><body><main class="hero" style="min-height:100svh"><picture><img src="${SITE}stills/storm.webp" width="1600" height="1000" alt=""></picture><header><a class="mark" href="${SITE}">${mark}Nacre</a></header><div class="title"><h1>There’s no page at this address.</h1><p class="deck">Try <a href="${SITE}">the start</a>, or one of these: ${pages.map((p) => `<a href="${url(p.slug)}">${p.h1}</a>`).join(', ')}.</p></div></main></body></html>`)
  // for search engines. A robots.txt only counts at the top of a domain, so it starts working with a name of its own.
  const pic = (n, c) => `<image:image><image:loc>${SITE}stills/${n}.webp</image:loc></image:image>`
  const inside = (p) => [...new Set([p.hero, ...[...p.body.matchAll(/\{\{still:([^|]+)\|/g)].map((m) => m[1])])].map(pic).join('') + filmsIn(p).map((n) => `<video:video><video:thumbnail_loc>${SITE}films/${n}.jpg</video:thumbnail_loc><video:title>${esc(films[n].title)}</video:title><video:description>${esc(films[n].about)}</video:description><video:content_loc>${SITE}films/${n}.mp4</video:content_loc><video:duration>${films[n].seconds}</video:duration><video:publication_date>${films[n].date}</video:publication_date></video:video>`).join('')
  put('sitemap.xml', `<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9" xmlns:image="http://www.google.com/schemas/sitemap-image/1.1" xmlns:video="http://www.google.com/schemas/sitemap-video/1.1">\n<url><loc>${SITE}</loc><lastmod>${LATEST}</lastmod>${pic('open')}</url>\n${pages.map((p) => `<url><loc>${url(p.slug)}</loc><lastmod>${p.changed || CHANGED}</lastmod>${inside(p)}</url>`).join('\n')}\n</urlset>\n`)
  // Search Console often can't fetch a file that is called sitemap.xml on GitHub Pages, and takes the same one under another name
  // (github.com/orgs/community/discussions/199426). This copy has the front page in it too.
  put('sitemap-nacre.xml', readFileSync(at(`${out}/sitemap.xml`), 'utf8').replace(`<url><loc>${SITE}</loc>`, `<url><loc>${ROOT}</loc><lastmod>${LATEST}</lastmod></url>\n<url><loc>${SITE}</loc>`))
  // IndexNow (Bing, Yandex, Seznam, Naver and others): this public file shows that whoever reports a changed page runs the site.
  put(INDEXNOW + '.txt', INDEXNOW)
  // for feed readers, and for the services that watch feeds
  const x = (s) => esc(s).replace(/&(?!(amp|quot|lt);)/g, '&amp;'), when = (d) => d + 'T12:00:00Z'
  put('feed.xml', `<?xml version="1.0" encoding="UTF-8"?>\n<feed xmlns="http://www.w3.org/2005/Atom" xml:lang="en">\n<title>Nacre Chat: new pages</title><subtitle>${x(site.description)}</subtitle><id>${SITE}</id><link href="${SITE}"/><link rel="self" type="application/atom+xml" href="${SITE}feed.xml"/><updated>${when(LATEST)}</updated><author><name>Nacre Chat</name><uri>${SITE}</uri></author><icon>${SITE}icon.svg</icon>\n${pages.map((p) => `<entry><title>${x(p.h1)}</title><id>${url(p.slug)}</id><link href="${url(p.slug)}"/><published>${when(p.published || PUBLISHED)}</published><updated>${when(p.changed || CHANGED)}</updated><summary>${x(p.description)}</summary></entry>`).join('\n')}\n</feed>\n`)
  put('sitemap.txt', ['', ...pages.map((p) => p.slug)].map(url).join('\n') + '\n') // the same list, plain, for an engine that has trouble with the other
  put('robots.txt', `User-agent: *\nAllow: /\n\nSitemap: ${SITE}sitemap.xml\n`)
  put('llms.txt', readFileSync(at('src/llms.md'), 'utf8').replace('{{maker}}\n', making.line).replace('{{pages}}', pages.map((p) => `- [${p.h1}](${url(p.slug)}): ${plain(p.body.match(/<p class="answer">([\s\S]*?)<\/p>/)[1])}`).join('\n')).replace(/\{\{site\}\}/g, SITE).replace(/\{\{repo\}\}/g, REPO))
  return pages
}
