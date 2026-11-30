// Audio-only mode for YouTube: turn a googlevideo.com "videoplayback" request for an audio
// stream into a URL that fetches the whole audio track (no byte ranges), so the page's <video>
// element can play it directly while no video is downloaded.
//
// Same idea as the MIT-licensed "Audio Only YouTube" extension; written from scratch.
// Pure function, no browser APIs: mirrored by a Rust test over tests/audio_url_cases.json.

/** Query parameters that make the server send one piece of the stream. */
export const STRIP_PARAMS = ['range', 'rn', 'rbuf', 'ump', 'srfvp'];

function decodePart(s) {
  try {
    return decodeURIComponent(s.replace(/\+/g, ' '));
  } catch {
    return s;
  }
}

/**
 * The audio-only URL for a googlevideo.com /videoplayback request, or null when `raw` is not
 * an audio stream (video stream, other host, unparsable). Other parameters keep their exact
 * original spelling and order.
 */
export function audioOnlyUrl(raw) {
  if (typeof raw !== 'string' || raw.length > 16384) return null;
  const m = /^(https?):\/\/([^/?#]+)(\/[^?#]*)\?([^#]*)$/i.exec(raw);
  if (!m) return null;
  const host = m[2].toLowerCase();
  if (host.includes('@') || !/(^|\.)googlevideo\.com(:\d+)?$/.test(host)) return null;
  if (m[3] !== '/videoplayback') return null;
  const parts = m[4].split('&').filter((p) => p.length > 0);
  let mime = '';
  const kept = [];
  for (const p of parts) {
    const eq = p.indexOf('=');
    const key = decodePart(eq < 0 ? p : p.slice(0, eq));
    const value = eq < 0 ? '' : decodePart(p.slice(eq + 1));
    if (key === 'mime') mime = value.toLowerCase();
    if (STRIP_PARAMS.includes(key)) continue;
    kept.push(p);
  }
  if (!mime.startsWith('audio/')) return null;
  return `${m[1].toLowerCase()}://${m[2]}${m[3]}?${kept.join('&')}`;
}

/** YouTube video id of a watch / shorts / embed URL, or null. */
export function youtubeVideoId(raw) {
  let u;
  try {
    u = new URL(raw);
  } catch {
    return null;
  }
  if (!/(^|\.)youtube\.com$/i.test(u.hostname) && !/(^|\.)youtube-nocookie\.com$/i.test(u.hostname)) return null;
  const v = u.searchParams.get('v');
  const id = v || (u.pathname.match(/^\/(?:shorts|embed|live)\/([\w-]+)/) || [])[1];
  return id && /^[\w-]{6,20}$/.test(id) ? id : null;
}
