/// <reference types="vite/client" />
declare module 'livekit-client/e2ee-worker?worker' {
  const worker: new () => Worker
  export default worker
}
declare module '@fontsource-variable/schibsted-grotesk'
