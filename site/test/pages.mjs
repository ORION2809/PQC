// What a search engine, a screen reader and a link preview get from every page of dist/, with no script running.
import { readFileSync, readdirSync, existsSync, statSync } from 'node:fs'
import assert from 'node:assert/strict'
import { JSDOM } from 'jsdom'
import { load, url, SITE } from '../pages.mjs'
const dist = new URL('../dist/', import.meta.url).pathname, pages = ['', ...load().map((p) => p.slug)], titles = new Set(), descriptions = new Set(), linked = {}
const file = (slug) => dist + (slug ? slug + '/' : '') + 'index.html', docs = Object.fromEntries(pages.map((s) => [s, new JSDOM(readFileSync(file(s), 'utf8')).window.document]))
const { default: axe } = await import('axe-core')
// Words that docs/CLAIMS.md rules out, or that nobody could keep.
const never = /unbreakable|unhackable|can(’|')t fail|never fail|100 ?%|military[- ]grade|bulletproof|world(’|')s first|the first (app|chat|messenger|matrix)|quantum[- ]proof|completely secure|perfectly (safe|secure)|guarantee/i
const glyphs = new Set(' !"#$%&\'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~²³·×–—‘’“”…\n\t')
for (const s of pages) {
  const d = docs[s], q = (x) => d.querySelector(x), meta = (n) => q(`meta[name="${n}"],meta[property="${n}"]`)?.content, name = s || 'start'
  assert.ok(d.title.length >= 30 && d.title.length <= 60, `${name}: title has ${d.title.length} characters`); assert.ok(!titles.has(d.title)); titles.add(d.title)
  const about = meta('description'); assert.ok(about.length >= 110 && about.length <= 160, `${name}: description has ${about.length}`); assert.ok(!descriptions.has(about)); descriptions.add(about)
  assert.equal(d.querySelectorAll('h1').length, 1, name); assert.equal(q('link[rel=canonical]').href, url(s)); assert.equal(meta('og:url'), url(s)); assert.ok(!/noindex/.test(meta('robots')))
  assert.ok(existsSync(dist + meta('og:image').replace(SITE, '')), `${name}: sharing picture`); assert.ok(statSync(dist + meta('og:image').replace(SITE, '')).size < 300e3)
  let level = 1; for (const h of d.querySelectorAll('h1,h2,h3,h4')) { const n = +h.tagName[1]; assert.ok(n <= level + 1 || level === 1, `${name}: jumps to ${h.textContent}`); level = n }
  const graph = JSON.parse(q('script[type="application/ld+json"]').textContent)['@graph'], body = d.body.cloneNode(true); body.querySelectorAll('script,style').forEach((e) => e.remove()); const text = body.textContent.replace(/\s+/g, ' ')
  for (const n of graph) { assert.ok(n['@type']); if (n['@type'] === 'TechArticle') assert.equal(n.headline, q('h1').textContent); if (n['@type'] === 'FAQPage') { assert.ok(n.mainEntity.length > 3); for (const x of n.mainEntity) assert.ok(text.includes(x.name) && text.includes(x.acceptedAnswer.text), 'answers are the ones on the page') } }
  for (const e of d.querySelectorAll('article [class]')) for (const c of e.classList) assert.ok(/^(answer|n|bars|old|table|warn|go-see|steps|pic|film|where|notes|nb|pl)$/.test(c), `${name}: class ${c} isn't made for the reading pages, see it on the screen first`)   // .dates once made a list nearly invisible
  assert.ok(!never.test(text), `${name}: “${text.match(never)?.[0]}”`); assert.ok(text.split(' ').length > 800, `${name}: only ${text.split(' ').length} words`); assert.ok(!/\{\{|<!--(head|ld|cards)/.test(d.documentElement.outerHTML), name)
  const own = d.body.cloneNode(true); own.querySelectorAll('script,style,pre,code,.formula').forEach((e) => e.remove()); const odd = [...own.textContent].filter((c) => !glyphs.has(c) && !c.match(/\s/)); assert.deepEqual([...new Set(odd)], [], `${name}: letters that the font lacks`)
  assert.match(text, /no outside expert has reviewed/i); assert.ok(s === '' || !d.querySelector('script:not([type])'), 'no scripts')
  for (const i of d.querySelectorAll('img')) { assert.ok(i.hasAttribute('alt') && i.getAttribute('width') && i.getAttribute('height'), `${name}: ${i.src}`) }
  for (const e of d.querySelectorAll('img,link[rel=stylesheet],link[rel=icon],link[rel=preload],script[src],source')) { const f = e.getAttribute('src') || e.getAttribute('srcset') || e.getAttribute('href'); assert.ok(!/^https?:/.test(f), 'nothing from elsewhere'); assert.ok(existsSync(new URL(f, 'file://' + file(s))), `${name}: ${f}`) }
  for (const v of d.querySelectorAll('video')) { assert.ok(existsSync(new URL(v.getAttribute('poster'), 'file://' + file(s))) && v.preload === 'none' && v.controls, `${name}: film`); const o = graph.find((n) => n['@id'].endsWith('#' + v.closest('figure').id)); assert.ok(o && text.includes(o.transcript) && existsSync(dist + o.contentUrl.replace(SITE, '')) && existsSync(dist + o.thumbnailUrl[0].replace(SITE, '')), `${name}: film's data`) }
  linked[s] = new Set()
  for (const a of d.querySelectorAll('a[href]')) {
    const h = a.getAttribute('href'); assert.ok(a.textContent.trim(), `${name}: empty link`); if (/^https:/.test(h)) continue
    const [path, hash] = h.split('#'), to = path === '' ? s : new URL(path, 'http://x/' + (s ? s + '/' : '')).pathname.slice(1).replace(/\/$/, ''); assert.ok(to in docs, `${name}: ${h}`); if (hash) assert.ok(docs[to].getElementById(hash), `${name}: ${h}`); linked[s].add(to)
  }
  const w = new JSDOM(readFileSync(file(s), 'utf8').replace(/<script src[^>]*><\/script>/, ''), { runScripts: 'outside-only', pretendToBeVisual: true }).window; w.eval(axe.source); const r = await w.eval(`axe.run(document,{rules:{'color-contrast':{enabled:false}}})`); assert.equal([...r.violations].map((v) => v.id + ' ' + v.nodes[0].html.slice(0, 120)).join('\n'), '', name)
}
for (const s of pages) for (const t of pages) if (s !== t) assert.ok(linked[s].has(t), `${s || 'start'} links to ${t || 'start'}`)
const map = new JSDOM(readFileSync(dist + 'sitemap.xml', 'utf8'), { contentType: 'text/xml' }).window.document; assert.deepEqual([...map.getElementsByTagName('url')].map((u) => u.getElementsByTagName('loc')[0].textContent), pages.map(url)); for (const i of map.getElementsByTagName('image:loc')) assert.ok(existsSync(dist + i.textContent.replace(SITE, '')))
assert.match(readFileSync(dist + 'robots.txt', 'utf8'), /Allow: \/\n[\s\S]*Sitemap: https:/); const l = readFileSync(dist + 'llms.txt', 'utf8'); for (const s of pages) assert.ok(l.includes(url(s))); assert.ok(!never.test(l)); assert.ok(!l.includes('{{'))
console.log(`pages: ${pages.length} pages with their titles, descriptions, structured data, pictures and ${Object.values(linked).reduce((n, x) => n + x.size, 0)} links between them are in order; axe finds nothing`)
process.exit(0)
