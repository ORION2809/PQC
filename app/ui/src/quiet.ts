/**
 * Encrypted sound still has a size and a rhythm. With the settings that browsers and LiveKit choose,
 * silence is a tenth as large as speech, and beside each packet its loudness is written in the open,
 * for the media server to show who speaks. That tells everyone on the way who speaks when, and the
 * sizes of a sentence can give away words. Here every packet is as large as the next, one goes out
 * every 20 ms whether someone speaks or not, and nobody writes down how loud it is.
 */
export function evenly(said: string) {
  // Lines can end in another way, and whoever reads them takes that too.
  const sdp = onlyOpus(said.replace(/\r\n|\r|\n/g, '\r\n'))
  const opus = new Set([...sdp.matchAll(/^a=rtpmap:(\d+) opus\//gim)].map(([, number]) => number))
  const lines = sdp.split('\r\n').filter((line) => !/^a=extmap:.*-audio-level\b/i.test(line))
  const settings = (line: string) => /^a=fmtp:(\d+) (.*)$/i.exec(line)
  const missing = new Set(opus)
  for (const line of lines) missing.delete(settings(line)?.[1] ?? '')
  return lines.flatMap((line) => {
    const [, number, all] = settings(line) ?? []
    if (number && opus.has(number)) {
      const kept = all.split(';').map((one) => one.trim()).filter((one) => one && !/^(usedtx|cbr)\s*=/i.test(one))
      return [`a=fmtp:${number} ${[...kept, 'cbr=1'].join(';')}`]
    }
    const bare = /^a=rtpmap:(\d+) opus\//i.exec(line)?.[1]
    return bare && missing.has(bare) ? [line, `a=fmtp:${bare} cbr=1`] : [line]
  }).join('\r\n')
}

/**
 * The other end chooses how sound is packed. The first byte of each packet stays readable, and in some of the old ways
 * that is a piece of the voice itself. Without a way that this app uses, no sound goes.
 */
function onlyOpus(sdp: string) {
  return sdp.split(/(?=^m=)/m).map((part) => {
    const [, port, how, all] = /^m=audio (\S+) (\S+) ([\d ]+)/.exec(part) ?? []
    if (!all) return part
    // A number that is named twice could mean either.
    const named = (of: RegExp) => new Set([...part.matchAll(of)].map(([, number]) => number))
    const others = named(/^a=rtpmap:(\d+) (?!(?:opus|red)\/48000)/gim)
    const fine = new Set([...named(/^a=rtpmap:(\d+) (?:opus|red)\/48000/gim)].filter((number) => !others.has(number)))
    const [kept, left] = [true, false].map((is) => all.split(' ').filter((number) => number && fine.has(number) === is))
    if (!left.length) return part
    const lines = part.split('\r\n').filter((line) => !left.includes(/^a=(?:rtpmap|fmtp|rtcp-fb):(\d+) /i.exec(line)?.[1] ?? ''))
    lines[0] = kept.length ? `m=audio ${port} ${how} ${kept.join(' ')}` : `m=audio 0 ${how} ${left[0]}`
    return lines.join('\r\n')
  }).join('')
}

/** What the other end says it wants decides how this one sends. So that is where it's written. */
export function sendEvenly(connection: typeof RTCPeerConnection | undefined = globalThis.RTCPeerConnection) {
  if (!connection) return
  const set: (this: RTCPeerConnection, said: RTCSessionDescriptionInit) => Promise<void> = connection.prototype.setRemoteDescription
  connection.prototype.setRemoteDescription = function (this: RTCPeerConnection, said: RTCSessionDescriptionInit) {
    return set.call(this, said?.sdp ? { type: said.type, sdp: evenly(said.sdp) } : said)
  }
}

/**
 * A STUN server tells a device which address it has from outside. The media server sees that by itself,
 * so nobody has to ask. But if its settings name none, LiveKit's server hands out those of Twilio and
 * Google, and then two companies would hear of each call. Only what passes a call on is used.
 */
export function withoutOthers(settings?: RTCConfiguration): RTCConfiguration | undefined {
  if (!settings?.iceServers) return settings
  const servers = settings.iceServers.map((one) => ({ ...one, urls: [one.urls].flat().filter((url) => /^turns?:/i.test(url)) }))
  return { ...settings, iceServers: servers.filter((one) => one.urls.length > 0) }
}

export function askNobodyElse(place: { RTCPeerConnection?: typeof RTCPeerConnection } = globalThis) {
  const known = place.RTCPeerConnection
  if (!known) return
  const set = known.prototype.setConfiguration
  known.prototype.setConfiguration = function (this: RTCPeerConnection, settings?: RTCConfiguration) {
    return set.call(this, withoutOthers(settings))
  }
  place.RTCPeerConnection = class extends known {
    constructor(settings?: RTCConfiguration) {
      super(withoutOthers(settings))
    }
  }
}

/** From here on it's a voice and not the noise of a room. */
const VOICE = 0.02
/** Between two words it's quiet for a moment. */
const PAUSE = 600

type Sound = { getStats(): Promise<RTCStatsReport> }

/** Who speaks: the server isn't told any more, so each device hears it for itself. */
export class Voices {
  private last = new Map<string, number>()
  private shown = ''
  /** Listens once. `true` if something changed. */
  async listen(all: Iterable<[identity: string, sound: Sound | undefined]>, now = performance.now()) {
    const heard = await Promise.all([...all].map(async ([identity, sound]) => {
      const stats = await sound?.getStats().catch(() => undefined)
      const loud = Math.max(0, ...[...(stats?.values() ?? [])].filter((one) => (one.type === 'inbound-rtp' || one.type === 'media-source') && one.kind === 'audio').map((one) => one.audioLevel ?? 0))
      return [identity, loud] as const
    }))
    for (const [identity, loud] of heard) if (loud > VOICE) this.last.set(identity, now)
    const speaking = [...this.last.keys()].filter((one) => this.speaks(one, now)).sort().join()
    const changed = speaking !== this.shown
    this.shown = speaking
    return changed
  }
  speaks(identity: string, now = performance.now()) {
    return now - (this.last.get(identity) ?? -PAUSE) < PAUSE
  }
}
