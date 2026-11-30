// The page the extension shows instead of a distracting site: mindful pause (m=pause), daily
// limit reached (m=limit), focus time (m=focus) or a blocked site (m=block). `u` is the page the
// tab was opening; it is only ever used to go back there (http/https only).

const t = (k, subs) => chrome.i18n.getMessage(k, subs) || k;
const $ = (id) => document.getElementById(id);

document.documentElement.dir = chrome.i18n.getMessage('@@bidi_dir') || 'ltr';
document.documentElement.lang = chrome.i18n.getUILanguage();
for (const el of document.querySelectorAll('[data-i18n]')) el.textContent = t(el.dataset.i18n);

const q = new URLSearchParams(location.search);
const mode = ['pause', 'limit', 'focus', 'block'].includes(q.get('m')) ? q.get('m') : 'block';
const site = /^[a-z0-9.-]{1,253}$/.test(q.get('s') || '') ? q.get('s') : '';
const target = /^https?:\/\//i.test(q.get('u') || '') ? q.get('u') : '';

const send = (msg) => chrome.runtime.sendMessage(msg).catch(() => null);
const mmss = (ms) => {
  const s = Math.max(0, Math.ceil(ms / 1000));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const p = (n) => String(n).padStart(2, '0');
  return h ? `${h}:${p(m)}:${p(s % 60)}` : `${m}:${p(s % 60)}`;
};

$('close').onclick = () => send({ cmd: 'focusClose' });
$('settings').onclick = () => send({ cmd: 'openSettings' });
$('continue').onclick = () => send({ cmd: 'focusContinue', site, url: target, mode });
$('extend').onclick = async () => {
  $('extend').disabled = true;
  const r = await send({ cmd: 'focusExtend', site, url: target });
  if (!r || !r.ok) $('text').textContent = t('extendUsed');
};

async function start() {
  const info = (await send({ cmd: 'focusInfo', site })) || {};
  document.title = `Kinora · ${site}`;
  if (mode === 'pause') {
    $('title').textContent = t('pauseTitle');
    $('text').textContent = t('pauseText', [site]);
    $('continue').hidden = false;
    $('continue').disabled = true;
    let left = Math.max(3, Math.min(30, Number(info.pauseSeconds) || 5));
    const tick = () => {
      // 4 s in, 4 s out (the circle's rhythm)
      $('phase').textContent = Math.floor((Date.now() / 4000) % 2) === 0 ? t('breatheIn') : t('breatheOut');
      if (left > 0) {
        $('continue').textContent = t('pauseWait', [String(left)]);
        left--;
      } else {
        $('continue').textContent = t('btnContinue');
        $('continue').disabled = !target;
      }
    };
    tick();
    setInterval(tick, 1000);
  } else if (mode === 'limit') {
    $('breath').hidden = true;
    $('title').textContent = t('limitTitle', [site]);
    $('text').textContent = info.minutes ? t('limitText', [String(info.minutes)]) : '';
    if (!info.extraUsed && target) {
      $('extend').hidden = false;
      $('extend').textContent = t('btnExtend');
    }
  } else if (mode === 'focus') {
    $('title').textContent = t('focusTitle');
    $('text').textContent = t('focusText', [site]);
    const until = Number(info.focusUntil) || 0;
    const tick = () => {
      const left = until - Date.now();
      if (left > 0) {
        $('count').textContent = t('focusLeft', [mmss(left)]);
      } else {
        $('count').textContent = t('focusOver');
        $('breath').hidden = true;
        if (target) {
          $('continue').hidden = false;
          $('continue').textContent = t('btnOpenPage');
        }
      }
    };
    tick();
    setInterval(tick, 1000);
  } else {
    $('breath').hidden = true;
    $('title').textContent = t('blockTitle', [site]);
    $('text').textContent = t('blockText');
  }
}

start();
