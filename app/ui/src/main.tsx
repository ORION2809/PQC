import './focus'
import '@fontsource-variable/schibsted-grotesk'
import '@fontsource/instrument-serif'
import '@fontsource/instrument-serif/400-italic.css'
import './app.css'
import './phone'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { App } from './App'
import { inApp } from './engine'
import { PHONE } from './system'
import { listenForTaps } from './taps'

// The light under everything drifts only while someone looks. In a window that lies behind others,
// it would be drawn again all day for nobody.
const looked = () => document.documentElement.toggleAttribute('data-behind', !document.hasFocus())
addEventListener('focus', looked)
addEventListener('blur', looked)
looked()

// A file that's dropped anywhere but on a chat would be opened in place of the app.
for (const kind of ['dragover', 'drop'] as const) {
  addEventListener(kind, (event) => {
    if (event.defaultPrevented || !event.dataTransfer?.types.includes('Files')) return
    event.preventDefault()
    event.dataTransfer.dropEffect = 'none'
  })
}

// In a window of its own, a key or the web view's menu for starting the page again would end a call and throw
// away what is being recorded. The rest of that menu is for words and boxes.
if (inApp && !PHONE) {
  // On a Mac, Ctrl and P go up a line.
  const mac = /Mac OS/.test(navigator.userAgent)
  addEventListener('keydown', (event) => {
    if (event.key === 'F5' || ((mac ? event.metaKey : event.ctrlKey) && !event.altKey && ['r', 'p'].includes(event.key.toLowerCase()))) event.preventDefault()
  })
  addEventListener('contextmenu', (event) => {
    const { target } = event
    if (!(target instanceof Element && target.closest('input, textarea')) && getSelection()?.isCollapsed !== false) event.preventDefault()
  })
}

listenForTaps()

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>,
)
