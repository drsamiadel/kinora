// Audio-only mode, YouTube content script (registered only while the mode is on and its
// optional permissions are granted). The background worker sends the audio stream's URL; this
// puts it on the page's <video> so the player keeps working (play, pause, seek, next) while only
// audio is downloaded, and shows the video's thumbnail instead of a black frame.
// Same idea as the MIT-licensed "Audio Only YouTube" extension; written from scratch.
(() => {
  if (window.__kinoraAudioOnly) return;
  window.__kinoraAudioOnly = true;

  let off = false;
  let pending = null; // audio URL for the current video
  let applied = null; // URL we put on the element

  const player = () => document.querySelector('video.html5-main-video') || document.querySelector('#movie_player video') || document.querySelector('video');

  function videoId() {
    try {
      const u = new URL(location.href);
      const id = u.searchParams.get('v') || (u.pathname.match(/^\/(?:shorts|embed|live)\/([\w-]+)/) || [])[1];
      return id && /^[\w-]{6,20}$/.test(id) ? id : null;
    } catch {
      return null;
    }
  }

  function poster(v) {
    const id = videoId();
    if (!id) return;
    const img = `https://i.ytimg.com/vi/${id}/hqdefault.jpg`;
    v.poster = img;
    v.style.background = `#000 url("${img}") center / contain no-repeat`;
  }

  function apply() {
    if (off || !pending) return;
    const v = player();
    if (!v) return;
    // Only replace YouTube's own stream (a blob: MediaSource) or our previous URL.
    if (v.src === pending) return;
    if (v.src && !v.src.startsWith('blob:') && v.src !== applied) return;
    const t = v.currentTime || 0;
    const wasPlaying = !v.paused;
    applied = pending;
    v.src = pending;
    poster(v);
    const resume = () => {
      try {
        if (t > 0) v.currentTime = t;
      } catch {}
      if (wasPlaying) v.play().catch(() => {});
    };
    v.addEventListener('loadedmetadata', resume, { once: true });
    chrome.runtime.sendMessage({ type: 'kinora-audio-active' }).catch(() => {});
  }

  chrome.runtime.onMessage.addListener((msg) => {
    if (!msg || typeof msg !== 'object') return;
    if (msg.type === 'kinora-audio-src' && typeof msg.url === 'string' && /^https:\/\/[\w.-]+\.googlevideo\.com\/videoplayback\?/.test(msg.url)) {
      pending = msg.url;
      apply();
    } else if (msg.type === 'kinora-audio-off') {
      off = true;
      pending = null;
    }
  });

  // YouTube is a single-page app: a new video starts a new stream. Re-arm for it.
  const rearm = () => {
    pending = null;
    applied = null;
    chrome.runtime.sendMessage({ type: 'kinora-audio-reset' }).catch(() => {});
  };
  document.addEventListener('yt-navigate-start', rearm);
  document.addEventListener('yt-navigate-finish', () => setTimeout(apply, 300));
  // The player may replace the element's source after we set ours (ads, quality change).
  document.addEventListener(
    'emptied',
    (e) => {
      if (e.target instanceof HTMLVideoElement && pending && !off) setTimeout(apply, 200);
    },
    true,
  );
})();
