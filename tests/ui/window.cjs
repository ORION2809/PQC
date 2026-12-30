// A bare window for tests: full Chromium with a fake camera and microphone.
// One process is one person on one device.
const { app, BrowserWindow, session } = require('electron')
app.commandLine.appendSwitch('use-fake-device-for-media-stream')
app.commandLine.appendSwitch('use-fake-ui-for-media-stream')
// What the camera sees, see camera.mjs. Otherwise it's Chromium's own test picture.
if (process.env.NACRE_WINDOW_CAMERA) app.commandLine.appendSwitch('use-file-for-fake-video-capture', process.env.NACRE_WINDOW_CAMERA)
app.commandLine.appendSwitch('autoplay-policy', 'no-user-gesture-required')
app.commandLine.appendSwitch('disable-renderer-backgrounding')
app.commandLine.appendSwitch('disable-backgrounding-occluded-windows')
app.setPath('userData', process.env.NACRE_WINDOW_DATA)
if (process.argv.includes('--user-agent=iPhone')) app.userAgentFallback = 'iPhone'
app.whenReady().then(() => {
  session.defaultSession.setPermissionRequestHandler((_, __, done) => done(true))
  session.defaultSession.setPermissionCheckHandler(() => true)
  const [width, height] = process.env.NACRE_WINDOW_SIZE.split('x').map(Number)
  // On a Mac a window otherwise shrinks to the screen, and GitHub's Macs have small ones.
  const window = new BrowserWindow({ width, height, useContentSize: true, enableLargerThanScreen: true, frame: false, webPreferences: { backgroundThrottling: false } })
  window.webContents.session.setSpellCheckerEnabled(false)
  window.loadURL(process.env.NACRE_WINDOW_URL)
})
