// One step of a thinking test user. See live.mjs.
const [port, who, what, ...rest] = process.argv.slice(2)
const answer = await fetch(`http://127.0.0.1:${port}`, { method: 'POST', body: JSON.stringify({ who, what, arg: rest.join(' ') }) })
console.log(await answer.text())
