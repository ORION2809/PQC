import '@fontsource-variable/schibsted-grotesk'
import '@fontsource/instrument-serif'
import '@fontsource/instrument-serif/400-italic.css'
import './app.css'
import './phone'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { App } from './App'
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

listenForTaps()

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>,
)
