// Focus features inside feed sites (registered only on the sites whose optional access the user
// granted, and only while a feature needs it): hides short-video shelves, feeds,
// recommendations, comments and counts with CSS, opens YouTube Shorts as normal videos, turns
// YouTube autoplay off, switches X to "Following", grays distracting sites and brakes endless
// scrolling. Settings come from Kinora through the extension (chrome.storage.local
// "kinoraConfig"); nothing is read from or sent about the page.
(() => {
  if (window.__kinoraFocus) return;
  window.__kinoraFocus = true;

  const t = (k, subs) => chrome.i18n.getMessage(k, subs) || k;
  const host = location.hostname.toLowerCase().replace(/^www\./, '');
  const on = (s) => host === s || host.endsWith('.' + s);
  const SITE = on('youtube.com') ? 'yt' : on('instagram.com') ? 'ig' : on('facebook.com') ? 'fb' : on('tiktok.com') ? 'tt' : on('x.com') || on('twitter.com') ? 'x' : on('reddit.com') ? 'rd' : '';
  const FEEDS = ['youtube.com', 'instagram.com', 'facebook.com', 'tiktok.com', 'x.com', 'twitter.com', 'reddit.com'];
  const HIDE = '{display:none!important}';

  let cfg = null;
  const style = document.createElement('style');
  style.id = 'kinora-focus-style';

  // ---- CSS ----------------------------------------------------------------------------------------

  function css(c) {
    const out = [];
    const yt = c.youtube;
    const fd = c.feeds;
    if (SITE === 'yt') {
      if (yt.hide_shorts) {
        out.push(
          [
            'ytd-reel-shelf-renderer',
            'ytd-rich-shelf-renderer[is-shorts]',
            'ytd-rich-section-renderer:has(ytd-rich-shelf-renderer[is-shorts])',
            'ytd-guide-entry-renderer:has(a[title="Shorts"])',
            'ytd-mini-guide-entry-renderer[aria-label="Shorts"]',
            'ytd-guide-entry-renderer:has(a[href^="/shorts"])',
            'ytd-mini-guide-entry-renderer:has(a[href^="/shorts"])',
            'ytd-video-renderer:has(a[href^="/shorts/"])',
            'ytd-grid-video-renderer:has(a[href^="/shorts/"])',
            'ytd-rich-item-renderer:has(a[href^="/shorts/"])',
            'ytm-shorts-lockup-view-model',
            'ytm-shorts-lockup-view-model-v2',
            'grid-shelf-view-model:has(ytm-shorts-lockup-view-model)',
            'ytd-rich-section-renderer:has(ytm-shorts-lockup-view-model)',
            'yt-tab-shape[tab-title="Shorts"]',
            'ytm-reel-shelf-renderer',
            'ytm-pivot-bar-item-renderer:has(.pivot-shorts)',
          ].join(',') + HIDE,
        );
      }
      if (yt.hide_recommendations) {
        out.push(
          [
            'ytd-browse[page-subtype="home"] ytd-rich-grid-renderer',
            'ytd-browse[page-subtype="home"] #contents',
            '#secondary #related',
            'ytd-watch-next-secondary-results-renderer',
            '.ytp-endscreen-content',
            '.ytp-ce-element',
            '.videowall-endscreen',
            '.ytp-fullscreen-grid',
            'ytm-item-section-renderer[section-identifier="related-items"]',
            'html.kinora-home ytm-rich-grid-renderer',
          ].join(',') + HIDE,
        );
      }
      if (yt.no_autoplay) out.push('.ytp-autonav-endscreen-countdown-overlay,.ytp-autonav-endscreen-upnext-container' + HIDE);
      if (yt.hide_comments) {
        out.push(['ytd-comments#comments', '#comments.ytd-watch-flexy', 'ytm-comment-section-renderer', 'ytd-engagement-panel-section-list-renderer[target-id="engagement-panel-comments-section"]', 'ytd-engagement-panel-section-list-renderer[target-id="engagement-panel-comments-section-shorts"]'].join(',') + HIDE);
      }
      if (fd.hide_counts) {
        out.push(['ytd-watch-info-text #info > span:first-child', 'ytd-video-view-count-renderer', '#metadata-line > span.inline-metadata-item:first-of-type', 'like-button-view-model .yt-spec-button-shape-next__button-text-content', '#owner-sub-count'].join(',') + HIDE);
      }
    }
    if (SITE === 'ig') {
      if (fd.instagram_reels) out.push('a[href="/reels/"],a[href^="/reels/"],a[href="/explore/"],a[href^="/explore/"]' + HIDE);
      if (fd.instagram_feed) out.push('html.kinora-home main article,html.kinora-home main [role="main"] article' + HIDE);
      if (fd.hide_counts) out.push('a[href$="/liked_by/"],span:has(> a[href$="/liked_by/"])' + HIDE);
    }
    if (SITE === 'fb') {
      if (fd.facebook_reels) out.push('a[href^="/reel/"],a[href^="/reels"],a[href*="facebook.com/reel"],a[href^="/watch"],a[href*="facebook.com/watch"]' + HIDE);
      if (fd.facebook_feed) out.push('html.kinora-home [role="feed"],html.kinora-home [data-pagelet^="FeedUnit"]' + HIDE);
    }
    if (c.grayscale && c.distracting.some(on)) out.push('html{filter:grayscale(1)!important}');
    return out.join('\n');
  }

  // ---- overlays (shadow DOM, our text only) -----------------------------------------------------

  function overlay(id, o) {
    let el = document.getElementById(id);
    if (!o) {
      if (el) el.remove();
      return;
    }
    if (el) return;
    el = document.createElement('div');
    el.id = id;
    el.style.cssText = 'all:initial;position:fixed;inset:0;z-index:2147483647;';
    const root = el.attachShadow({ mode: 'open' });
    const st = document.createElement('style');
    st.textContent = `
      .bg{position:fixed;inset:0;display:flex;align-items:center;justify-content:center;background:${o.solid ? '#16161b' : 'rgba(10,10,14,.72)'};backdrop-filter:blur(3px)}
      .c{box-sizing:border-box;width:min(420px,calc(100vw - 32px));padding:22px 24px;border-radius:16px;background:#1f1f24;color:#f2f2f5;
         font:15px/1.55 system-ui,"Segoe UI",Tahoma,sans-serif;box-shadow:0 12px 40px rgba(0,0,0,.4);border:1px solid rgba(255,255,255,.08)}
      h2{margin:0 0 6px;font-size:18px}
      p{margin:0 0 16px;color:#c9c9d2}
      .b{display:flex;gap:8px;justify-content:flex-end;flex-wrap:wrap}
      button{font:inherit;border:0;border-radius:10px;padding:8px 14px;cursor:pointer;background:#3b3b44;color:#fff}
      button.p{background:#6c5ce7}`;
    root.appendChild(st);
    const bg = document.createElement('div');
    bg.className = 'bg';
    const c = document.createElement('div');
    c.className = 'c';
    c.dir = chrome.i18n.getMessage('@@bidi_dir') || 'ltr';
    const h = document.createElement('h2');
    h.textContent = o.title;
    const p = document.createElement('p');
    p.textContent = o.text;
    const b = document.createElement('div');
    b.className = 'b';
    for (const [label, primary, fn] of o.buttons) {
      const x = document.createElement('button');
      x.textContent = label;
      if (primary) x.className = 'p';
      x.onclick = fn;
      b.appendChild(x);
    }
    c.append(h, p, b);
    bg.appendChild(c);
    root.appendChild(bg);
    (document.body || document.documentElement).appendChild(el);
  }

  const closeTab = () => chrome.runtime.sendMessage({ type: 'kinora-close-tab' }).catch(() => {});

  // ---- routes (single-page apps) -----------------------------------------------------------------

  let lastHref = '';
  let pokes = 0;

  function route() {
    if (!cfg) return;
    const path = location.pathname;
    document.documentElement.classList.toggle('kinora-home', path === '/' || path === '/home');
    if (!style.isConnected) document.documentElement.appendChild(style);
    const fd = cfg.feeds;
    if (SITE === 'yt' && cfg.youtube.hide_shorts) {
      const m = path.match(/^\/shorts\/([\w-]{6,20})/);
      if (m) {
        location.replace(`/watch?v=${m[1]}`);
        return;
      }
    }
    let cover = null;
    if (SITE === 'ig' && fd.instagram_reels && /^\/(reels|explore)(\/|$)/.test(path)) cover = 'coverReels';
    if (SITE === 'fb' && fd.facebook_reels && /^\/(reels?|watch)(\/|$)/.test(path)) cover = 'coverWatch';
    overlay(
      'kinora-focus-cover',
      cover && {
        solid: true,
        title: t('coverTitle'),
        text: t(cover),
        buttons: [
          [t('btnGoHome'), true, () => location.assign('/')],
          [t('btnCloseTab'), false, closeTab],
        ],
      },
    );
  }

  /** Things that need the page's own controls: YouTube autoplay, X "Following". Tried a few times after each navigation. */
  function poke() {
    if (!cfg || pokes <= 0) return;
    pokes--;
    if (SITE === 'yt' && cfg.youtube.no_autoplay) {
      const b = document.querySelector('.ytp-autonav-toggle-button[aria-checked="true"]');
      if (b) b.click();
      const m = document.querySelector('ytm-autonav-toggle-button-container [aria-pressed="true"]');
      if (m) m.click();
    }
    if (SITE === 'x' && cfg.feeds.x_following && location.pathname === '/home') {
      const tabs = document.querySelectorAll('[role="tablist"] [role="tab"]');
      if (tabs.length >= 2 && tabs[0].getAttribute('aria-selected') === 'true') tabs[1].click();
    }
  }

  setInterval(() => {
    if (location.href !== lastHref) {
      lastHref = location.href;
      pokes = 12;
      route();
      brakeReset();
    }
    poke();
  }, 700);

  // ---- infinite scroll brake ---------------------------------------------------------------------

  let scrolled = 0;
  let nextAsk = 0;
  const lastTop = new WeakMap();

  function brakeReset() {
    scrolled = 0;
    nextAsk = 0;
  }

  function onScroll(e) {
    if (!cfg || !cfg.scroll_brake.on || !FEEDS.some(on)) return;
    const el = e.target === document || e.target === window ? document.scrollingElement || document.documentElement : e.target;
    if (!(el instanceof Element)) return;
    const top = el.scrollTop;
    const prev = lastTop.has(el) ? lastTop.get(el) : top;
    lastTop.set(el, top);
    const d = top - prev;
    if (d <= 0 || d > window.innerHeight * 3) return;
    scrolled += d;
    const screens = cfg.scroll_brake.screens;
    if (!nextAsk) nextAsk = screens;
    const n = Math.floor(scrolled / Math.max(200, window.innerHeight));
    if (n >= nextAsk && !document.getElementById('kinora-focus-brake')) {
      overlay('kinora-focus-brake', {
        title: t('brakeTitle'),
        text: t('brakeText', [String(n)]),
        buttons: [
          [t('btnStopHere'), true, closeTab],
          [
            t('btnKeepGoing'),
            false,
            () => {
              nextAsk = n + screens;
              overlay('kinora-focus-brake', null);
            },
          ],
        ],
      });
    }
  }
  document.addEventListener('scroll', onScroll, { capture: true, passive: true });

  // ---- config -------------------------------------------------------------------------------------

  function setConfig(c) {
    if (!c || typeof c !== 'object' || !c.youtube || !c.feeds) return;
    cfg = c;
    style.textContent = css(c);
    if (!style.isConnected) document.documentElement.appendChild(style);
    lastHref = '';
  }

  chrome.storage.local.get({ kinoraConfig: null }).then(({ kinoraConfig }) => setConfig(kinoraConfig));
  chrome.storage.onChanged.addListener((changes, area) => {
    if (area === 'local' && changes.kinoraConfig) setConfig(changes.kinoraConfig.newValue);
  });
})();
