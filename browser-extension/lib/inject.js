// Functions run inside the page with chrome.scripting.executeScript({func, args}).
// Each one is serialized on its own: no references to anything outside its body.
// Page content is only ever read as text / attributes and shown with textContent.

/** Small panel in the page (bottom corner): busy text, result with Copy, or a short toast. */
export function showPanel(o) {
  const HOST_ID = 'kinora-panel-host';
  let host = document.getElementById(HOST_ID);
  if (!host) {
    host = document.createElement('div');
    host.id = HOST_ID;
    host.style.cssText = 'all:initial;position:fixed;z-index:2147483647;bottom:16px;' + (o.dir === 'rtl' ? 'left:16px;' : 'right:16px;');
    (document.body || document.documentElement).appendChild(host);
    host.attachShadow({ mode: 'open' });
  }
  const root = host.shadowRoot;
  root.textContent = '';
  const style = document.createElement('style');
  style.textContent = `
    .p{box-sizing:border-box;width:min(420px,calc(100vw - 32px));max-height:60vh;display:flex;flex-direction:column;gap:8px;
       padding:12px 14px;border-radius:12px;background:#1f1f24;color:#f2f2f5;font:14px/1.5 system-ui,"Segoe UI",Tahoma,sans-serif;
       box-shadow:0 8px 28px rgba(0,0,0,.35);border:1px solid rgba(255,255,255,.08)}
    .h{display:flex;align-items:center;gap:8px;font-weight:600}
    .h span{flex:1}
    .t{white-space:pre-wrap;overflow:auto;user-select:text;unicode-bidi:plaintext}
    .b{display:flex;gap:8px;justify-content:flex-end}
    button{font:inherit;border:0;border-radius:8px;padding:5px 12px;cursor:pointer;background:#3b3b44;color:#fff}
    button.primary{background:#6c5ce7}
    .x{background:transparent;padding:2px 8px;font-size:16px;line-height:1}
    .spin{width:14px;height:14px;border:2px solid #888;border-top-color:#fff;border-radius:50%;animation:r .8s linear infinite}
    @keyframes r{to{transform:rotate(360deg)}}`;
  root.appendChild(style);
  const p = document.createElement('div');
  p.className = 'p';
  p.dir = o.dir || 'ltr';
  const h = document.createElement('div');
  h.className = 'h';
  if (o.busy) {
    const s = document.createElement('div');
    s.className = 'spin';
    h.appendChild(s);
  }
  const title = document.createElement('span');
  title.textContent = o.title || 'Kinora';
  h.appendChild(title);
  const x = document.createElement('button');
  x.className = 'x';
  x.textContent = '×';
  x.title = o.closeLabel || 'Close';
  x.onclick = () => host.remove();
  h.appendChild(x);
  p.appendChild(h);
  if (o.text) {
    const t = document.createElement('div');
    t.className = 't';
    t.textContent = o.text;
    p.appendChild(t);
  }
  if (o.copyText) {
    const b = document.createElement('div');
    b.className = 'b';
    const c = document.createElement('button');
    c.className = 'primary';
    c.textContent = o.copyLabel || 'Copy';
    c.onclick = async () => {
      let ok = false;
      try {
        await navigator.clipboard.writeText(o.copyText);
        ok = true;
      } catch {
        const ta = document.createElement('textarea');
        ta.value = o.copyText;
        ta.style.cssText = 'position:fixed;opacity:0';
        root.appendChild(ta);
        ta.select();
        try {
          ok = document.execCommand('copy');
        } catch {}
        ta.remove();
      }
      if (ok) c.textContent = o.copiedLabel || 'Copied';
    };
    b.appendChild(c);
    p.appendChild(b);
  }
  root.appendChild(p);
  clearTimeout(host._kinoraTimer);
  if (o.autoHideMs) host._kinoraTimer = setTimeout(() => host.remove(), o.autoHideMs);
  return true;
}

/** The selected text (also inside inputs / text areas). */
export function getSelectionText() {
  const a = document.activeElement;
  let s = '';
  if (a && (a.tagName === 'TEXTAREA' || (a.tagName === 'INPUT' && /^(text|search|url)$/i.test(a.type))) && a.selectionStart !== a.selectionEnd) {
    s = a.value.slice(a.selectionStart, a.selectionEnd);
  } else {
    s = String(window.getSelection ? window.getSelection() : '');
  }
  return s.slice(0, 100000);
}

/** Readable text of the page (main / article first), at most `max` characters. */
export function getPageText(max) {
  const pick = document.querySelector('article') || document.querySelector('main') || document.querySelector('[role=main]') || document.body;
  const text = (pick ? pick.innerText : '') || '';
  return { title: document.title || '', text: text.replace(/\n{3,}/g, '\n\n').trim().slice(0, max || 60000) };
}

/** Images of the page: <img>/<picture> (largest srcset candidate), CSS backgrounds, image links, og:image. */
export function collectImages() {
  const out = new Map();
  const add = (url, w, h, alt) => {
    if (!url || typeof url !== 'string') return;
    let abs;
    try {
      abs = new URL(url, document.baseURI).href;
    } catch {
      return;
    }
    if (!/^(https?:|data:image\/)/i.test(abs) || abs.length > 8192 + 2_000_000) return;
    const prev = out.get(abs);
    if (!prev || (w || 0) * (h || 0) > (prev.w || 0) * (prev.h || 0)) out.set(abs, { url: abs, w: w || 0, h: h || 0, alt: (alt || '').slice(0, 200) });
  };
  const best = (srcset) => {
    let top = null;
    let score = -1;
    for (const part of (srcset || '').split(/,\s+/)) {
      const [u, d] = part.trim().split(/\s+/);
      if (!u) continue;
      const n = d ? parseFloat(d) || 1 : 1;
      if (n > score) {
        score = n;
        top = u;
      }
    }
    return top;
  };
  for (const img of document.images) {
    add(img.currentSrc || img.src, img.naturalWidth, img.naturalHeight, img.alt);
    const b = best(img.srcset);
    if (b) add(b, 0, 0, img.alt);
  }
  for (const s of document.querySelectorAll('picture source[srcset]')) {
    const b = best(s.srcset);
    if (b) add(b, 0, 0, '');
  }
  for (const a of document.querySelectorAll('a[href]')) {
    if (/\.(jpe?g|png|webp|gif|bmp|avif|svg)(\?|#|$)/i.test(a.getAttribute('href') || '')) add(a.href, 0, 0, a.textContent);
  }
  for (const m of document.querySelectorAll('meta[property="og:image"],meta[name="twitter:image"]')) add(m.content, 0, 0, 'og:image');
  let n = 0;
  for (const el of document.querySelectorAll('body *')) {
    if (++n > 4000) break;
    const bg = getComputedStyle(el).backgroundImage;
    if (bg && bg !== 'none') {
      for (const m of bg.matchAll(/url\(["']?([^"')]+)["']?\)/g)) add(m[1], 0, 0, '');
    }
  }
  return { title: document.title || '', url: location.href, images: [...out.values()].slice(0, 2000) };
}

/** <video> sources on the page: [{src, kind:'direct'|'stream'}]. */
export function findVideos() {
  const list = [];
  for (const v of document.querySelectorAll('video')) {
    const srcs = [v.currentSrc, v.src, ...[...v.querySelectorAll('source')].map((s) => s.src)];
    for (const s of srcs) {
      if (!s) continue;
      list.push({ src: s, kind: /^https?:/i.test(s) ? 'direct' : 'stream', w: v.videoWidth || 0, h: v.videoHeight || 0 });
    }
  }
  return list;
}

/** Scroll metrics for the full-page capture. */
export function pageMetrics() {
  const se = document.scrollingElement || document.documentElement;
  return {
    x: window.scrollX,
    y: window.scrollY,
    vw: window.innerWidth,
    vh: window.innerHeight,
    fullH: Math.max(se.scrollHeight, document.body ? document.body.scrollHeight : 0),
    dpr: window.devicePixelRatio || 1,
    title: document.title || '',
  };
}

/** Scroll to `y` for one capture frame; after the first frame hide fixed / sticky elements so headers are not repeated. Returns the real scrollY. */
export function captureScroll(y, hideFixed) {
  const KEY = 'data-kinora-hidden';
  if (hideFixed && !document.documentElement.hasAttribute('data-kinora-capture')) {
    document.documentElement.setAttribute('data-kinora-capture', '1');
    let n = 0;
    for (const el of document.querySelectorAll('body *')) {
      if (++n > 6000) break;
      const pos = getComputedStyle(el).position;
      if (pos === 'fixed' || pos === 'sticky') {
        el.setAttribute(KEY, el.style.visibility || '-');
        el.style.setProperty('visibility', 'hidden', 'important');
      }
    }
  }
  const html = document.documentElement;
  if (!html.hasAttribute('data-kinora-sb')) {
    html.setAttribute('data-kinora-sb', html.style.scrollBehavior || '-');
    html.style.scrollBehavior = 'auto';
  }
  window.scrollTo(0, y);
  return window.scrollY;
}

/** Undo captureScroll: show hidden elements, scroll back. */
export function captureRestore(x, y) {
  const KEY = 'data-kinora-hidden';
  for (const el of document.querySelectorAll('[' + KEY + ']')) {
    const v = el.getAttribute(KEY);
    el.style.removeProperty('visibility');
    if (v && v !== '-') el.style.visibility = v;
    el.removeAttribute(KEY);
  }
  document.documentElement.removeAttribute('data-kinora-capture');
  const html = document.documentElement;
  const sb = html.getAttribute('data-kinora-sb');
  if (sb !== null) {
    html.style.scrollBehavior = sb === '-' ? '' : sb;
    html.removeAttribute('data-kinora-sb');
  }
  window.scrollTo(x, y);
  return true;
}
