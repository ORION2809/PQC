/** What goes through the system in the app, and through the page in a browser. */
import { inApp } from './engine'
import { fileName } from './names'

/** Save bytes where the person says. False when they changed their mind. */
export async function saveFile(name: string, bytes: Blob): Promise<boolean> {
  if (inApp) {
    const [{ save }, { writeFile }] = await Promise.all([import('@tauri-apps/plugin-dialog'), import('@tauri-apps/plugin-fs')])
    const place = await save({ defaultPath: fileName(name) })
    if (!place) return false
    await writeFile(place, new Uint8Array(await bytes.arrayBuffer()))
    return true
  }
  const link = document.createElement('a')
  link.href = URL.createObjectURL(bytes)
  link.download = fileName(name)
  link.click()
  setTimeout(() => URL.revokeObjectURL(link.href), 1000)
  return true
}

/** In the app a link would do nothing by itself. It opens in the browser. */
if (inApp) {
  addEventListener('click', (event) => {
    const link = (event.target as HTMLElement).closest?.('a[href^="http"]') as HTMLAnchorElement | null
    if (!link) return
    event.preventDefault()
    void import('@tauri-apps/plugin-opener').then(({ openUrl }) => openUrl(link.href))
  })
}

export const PHONE = /Android|iPhone|iPad/.test(navigator.userAgent)
/** Whether someone looks at the app. A web view on a phone can be in front without having the focus. */
export const inView = () => (PHONE ? document.visibilityState === 'visible' : document.hasFocus())
