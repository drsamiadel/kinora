import { callKinora, kinoraStatus, errorText } from './lib/bridge.js';
import { collectImages, getSelectionText } from './lib/inject.js';

const t = (k, subs) => chrome.i18n.getMessage(k, subs) || k;
const $ = (id) => document.getElementById(id);

document.documentElement.dir = chrome.i18n.getMessage('@@bidi_dir') || 'ltr';
document.documentElement.lang = chrome.i18n.getUILanguage();
for (const el of document.querySelectorAll('[data-i18n]')) el.textContent = t(el.dataset.i18n);

let tab = null;

function say(text, error = false) {
  const f = $('msg');
  f.textContent = text || '';
  f.className = error ? 'error' : '';
}

function webUrl(u) {
  return typeof u === 'string' && /^https?:\/\//i.test(u);
}

async function busy(btn, work) {
  btn.disabled = true;
  try {
    await work();
  } catch (e) {
    say(t('errFailed') + ` (${String(e && e.message ? e.message : e).slice(0, 200)})`, true);
  } finally {
    btn.disabled = false;
  }
}

async function showStatus() {
  const s = await kinoraStatus();
  const pill = $('status');
  if (s.state === 'connected') {
    pill.textContent = t('statusConnected');
    pill.className = 'pill ok';
  } else if (s.state === 'stopped') {
    pill.textContent = t('statusStopped');
    pill.className = 'pill warn';
  } else {
    pill.textContent = t('statusMissing');
    pill.className = 'pill bad';
    $('setup').hidden = false;
  }
}

// ---- page actions -----------------------------------------------------------------------------

$('images').onclick = () =>
  busy($('images'), async () => {
    const [r] = await chrome.scripting.executeScript({ target: { tabId: tab.id }, func: collectImages });
    const data = r && r.result;
    if (!data || !data.images.length) return say(t('imagesNone'));
    await chrome.storage.session.set({ [`gallery_${tab.id}`]: data });
    await chrome.tabs.create({ url: `gallery.html?tab=${tab.id}`, index: tab.index + 1, openerTabId: tab.id });
    window.close();
  });

for (const id of ['fullShot', 'visibleShot']) {
  $(id).onclick = () =>
    busy($(id), async () => {
      say(t(id === 'fullShot' ? 'shotFullBusy' : 'shotBusy'));
      const r = await chrome.runtime.sendMessage({ cmd: id, tabId: tab.id });
      say(r && r.text, !(r && r.ok));
    });
}

$('video').onclick = () =>
  busy($('video'), async () => {
    const r = await chrome.runtime.sendMessage({ cmd: 'video', tabId: tab.id });
    say(r && r.text, !(r && r.ok));
  });

$('listen').onclick = () =>
  busy($('listen'), async () => {
    if (!webUrl(tab.url)) return say(t('errNotWebPage'), true);
    const r = await callKinora({ type: 'play_audio', page_url: tab.url });
    say(r.ok ? t('listenSent') : errorText(r), !r.ok);
  });

$('phone').onclick = () =>
  busy($('phone'), async () => {
    if (!webUrl(tab.url)) return say(t('errNotWebPage'), true);
    const r = await callKinora({ type: 'send_to_phone', url: tab.url });
    say(r.ok ? t('phoneSent') : errorText(r), !r.ok);
  });

$('note').onclick = () =>
  busy($('note'), async () => {
    let sel = '';
    try {
      const [r] = await chrome.scripting.executeScript({ target: { tabId: tab.id }, func: getSelectionText });
      sel = (r && r.result) || '';
    } catch {}
    const r = await callKinora({
      type: 'save_note',
      title: (tab.title || '').slice(0, 300).replace(/[\u0000-\u001f\u007f]/g, ' '),
      text: sel.slice(0, 200000),
      url: webUrl(tab.url) ? tab.url : undefined,
    });
    say(r.ok ? t('noteSaved') : errorText(r), !r.ok);
  });

// ---- AI ---------------------------------------------------------------------------------------

const AI = { aiSummarize: ['summarize', 'page'], aiTranslate: ['translate', 'selection'], aiExplain: ['explain', 'selection'] };
for (const [id, [action, source]] of Object.entries(AI)) {
  $(id).onclick = async () => {
    // Explicit user action: only now is page text read and sent to Kinora's AI.
    await chrome.runtime.sendMessage({ cmd: 'ai', tabId: tab.id, action, source });
  };
}

function renderAi(r) {
  const box = $('aiBox');
  if (!r) {
    box.hidden = true;
    return;
  }
  box.hidden = false;
  $('aiTitle').textContent = r.status === 'busy' ? t('aiBusy') : t('aiTitle_' + r.action);
  $('aiModel').textContent = r.model || '';
  $('aiText').textContent = r.status === 'busy' ? '' : r.text || '';
  $('aiText').style.color = r.status === 'error' ? 'var(--bad)' : '';
  $('aiCopy').hidden = r.status !== 'done';
  for (const id of Object.keys(AI)) $(id).disabled = r.status === 'busy';
}

$('aiCopy').onclick = async () => {
  await navigator.clipboard.writeText($('aiText').textContent);
  $('aiCopy').textContent = t('copied');
  setTimeout(() => ($('aiCopy').textContent = t('copy')), 1500);
};
$('aiClose').onclick = async () => {
  await chrome.storage.session.remove(`ai_${tab.id}`);
  renderAi(null);
};

chrome.storage.onChanged.addListener((changes, area) => {
  if (area === 'session' && tab && changes[`ai_${tab.id}`]) renderAi(changes[`ai_${tab.id}`].newValue);
});

// ---- settings live in Kinora ----------------------------------------------------------------------

$('openSettings').onclick = () =>
  busy($('openSettings'), async () => {
    const r = await callKinora({ type: 'open_settings' });
    if (r.ok) window.close();
    else say(errorText(r), true);
  });

// Features turned on in Kinora that still need access in this browser (computed by the
// background from Kinora's config). The request must run inside the click: no await before it.
let missing = { permissions: [], origins: [] };

function permName(p) {
  if (p === 'tabs') return t('permTabs');
  if (p === 'webRequest') return t('permAudio');
  return p.replace(/^\*:\/\/(\*\.)?/, '').replace(/\/\*$/, '');
}

function renderMissing(m) {
  missing = m && (m.permissions || m.origins) ? { permissions: m.permissions || [], origins: m.origins || [] } : { permissions: [], origins: [] };
  const names = [...missing.permissions, ...missing.origins].map(permName);
  $('perm').hidden = names.length === 0;
  $('permList').textContent = [...new Set(names)].join(', ');
}

$('permGrant').onclick = () => {
  chrome.permissions.request(missing).then(
    (granted) => {
      say(granted ? t('permGranted') : t('permDenied'), !granted);
      if (granted) $('perm').hidden = true;
    },
    (e) => say(t('errFailed') + ` (${String(e && e.message ? e.message : e).slice(0, 200)})`, true),
  );
};

chrome.storage.onChanged.addListener((changes, area) => {
  if (area === 'local' && changes.kinoraMissing) renderMissing(changes.kinoraMissing.newValue);
});

async function showFocus() {
  const r = await chrome.runtime.sendMessage({ cmd: 'popupInfo', tabId: tab ? tab.id : -1 }).catch(() => null);
  if (!r) return;
  const time = (ms) => new Date(ms).toLocaleTimeString(chrome.i18n.getUILanguage(), { hour: '2-digit', minute: '2-digit' });
  $('focusLine').textContent = r.focusUntil ? t('focusActiveUntil', [time(r.focusUntil)]) : '';
  $('limitLine').textContent = r.limit ? t('limitLeft', [r.limit.site, String(Math.ceil(r.limit.left / 60))]) : '';
  $('focusBox').hidden = !r.focusUntil && !r.limit;
}

// ---- start ------------------------------------------------------------------------------------

(async () => {
  [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  const scriptable = tab && /^(https?|file):/i.test(tab.url || '');
  for (const id of ['images', 'fullShot', 'visibleShot', 'video', 'note', 'aiSummarize', 'aiTranslate', 'aiExplain']) $(id).disabled = !scriptable;
  for (const id of ['listen', 'phone']) $(id).disabled = !(tab && webUrl(tab.url));
  if (!scriptable) say(t('errNotWebPage'));
  renderMissing((await chrome.storage.local.get({ kinoraMissing: null })).kinoraMissing);
  if (tab) {
    const key = `ai_${tab.id}`;
    renderAi((await chrome.storage.session.get(key))[key]);
  }
  showFocus();
  showStatus();
  // Opening the popup also fetches Kinora's latest settings.
  chrome.runtime
    .sendMessage({ cmd: 'refreshConfig' })
    .then(showFocus)
    .catch(() => {});
})();
