// Kinora companion: context menus, long-running page actions, "Send downloads to Kinora", the
// YouTube audio-only mode and the focus features. Every option is set in Kinora (Settings →
// Browser) and arrives through lib/sync.js; the popup is only a launcher. All page content is
// treated as data; page text only goes to Kinora's AI after the user chose an AI action.

import { callKinora, errorText } from './lib/bridge.js';
import { audioOnlyUrl } from './lib/audio_url.js';
import { showPanel, getSelectionText, getPageText, findVideos } from './lib/inject.js';
import { captureFullPage, captureVisible, blobToDataUrl } from './lib/capture.js';
import { AUDIO_ORIGINS, neededAccess, siteScriptOrigins } from './lib/config.js';
import * as sync from './lib/sync.js';
import * as focus from './lib/focus.js';

const t = (k, subs) => chrome.i18n.getMessage(k, subs) || k;
const DIR = chrome.i18n.getMessage('@@bidi_dir') || 'ltr';

const AUDIO_SCRIPT_ID = 'kinora-youtube-audio';
const FOCUS_SCRIPT_ID = 'kinora-focus-sites';
const TICK = 'kinora-tick';
const STATE_EVERY_MS = 5 * 60000;
const OCR_TYPES = ['image/png', 'image/jpeg', 'image/webp', 'image/gif', 'image/bmp'];

// ---- page helpers -----------------------------------------------------------------------------

async function inTab(tabId, func, args = [], frameId) {
  const target = { tabId };
  if (frameId) target.frameIds = [frameId];
  const [r] = await chrome.scripting.executeScript({ target, func, args });
  return r ? r.result : undefined;
}

/** Show the in-page panel in the top frame (a cross-origin frame may not be scriptable); pages that cannot be scripted (store, chrome://) get a badge instead. */
async function panel(tabId, o) {
  try {
    await inTab(tabId, showPanel, [{ dir: DIR, closeLabel: t('close'), copyLabel: t('copy'), copiedLabel: t('copied'), ...o }]);
  } catch {
    if (!o.busy) flashBadge(tabId, o.error ? '!' : '✓');
  }
}

function flashBadge(tabId, text) {
  chrome.action.setBadgeText({ tabId, text }).catch(() => {});
  setTimeout(() => refreshBadge(tabId), 4000);
}

function webUrl(u) {
  return typeof u === 'string' && /^https?:\/\//i.test(u) && u.length <= 8192;
}

/** Most likely full-size version of a thumbnail URL (a few well-known image hosts). */
export function originalImageUrl(src) {
  try {
    const u = new URL(src);
    if (u.hostname === 'pbs.twimg.com' && u.searchParams.has('name')) {
      u.searchParams.set('name', 'orig');
      return u.href;
    }
    if (/(^|\.)(googleusercontent|ggpht)\.com$/.test(u.hostname)) {
      return u.href.replace(/=(?:[swh]\d+[^/?#]*)$/, '=s0');
    }
    if (u.hostname === 'upload.wikimedia.org' && u.pathname.includes('/thumb/')) {
      const p = u.pathname.replace('/thumb/', '/').replace(/\/[^/]+$/, '');
      return `${u.origin}${p}`;
    }
  } catch {}
  return src;
}

function mostlyArabic(s) {
  const ar = (s.match(/[؀-ۿݐ-ݿﭐ-﷿ﹰ-﻿]/g) || []).length;
  const lat = (s.match(/[A-Za-z]/g) || []).length;
  return ar > lat;
}

/** Target language of "Translate": the setting, else the browser language; Arabic text in an Arabic browser goes to English and Latin text in an English browser to Arabic. */
async function translateTarget(text) {
  const { translateTo } = await chrome.storage.local.get({ translateTo: '' });
  let lang = (translateTo || chrome.i18n.getUILanguage() || 'en').split('_').join('-');
  const arabic = mostlyArabic(text);
  if (lang.startsWith('ar') && arabic) lang = 'en';
  else if (!translateTo && lang.startsWith('en') && !arabic) lang = 'ar';
  return lang;
}

// ---- actions shared by the popup and the context menu ------------------------------------------

/** AI on the selection or the page. Result kept in storage.session (popup) and shown in the page. */
async function runAi(tab, action, source, showInPage, presetText) {
  const key = `ai_${tab.id}`;
  let text = presetText || '';
  try {
    if (!text) {
      if (source === 'page') {
        const p = await inTab(tab.id, getPageText, [60000]);
        text = p && p.text ? `${p.title}\n\n${p.text}` : '';
      } else {
        text = (await inTab(tab.id, getSelectionText)) || '';
      }
    }
  } catch {
    text = '';
  }
  if (!text.trim()) {
    const msg = source === 'page' ? t('errNoPageText') : t('errNoSelection');
    await chrome.storage.session.set({ [key]: { status: 'error', action, text: msg } });
    if (showInPage) panel(tab.id, { title: t('aiTitle_' + action), text: msg, error: true, autoHideMs: 5000 });
    return;
  }
  const lang = action === 'translate' ? await translateTarget(text) : (chrome.i18n.getUILanguage() || '').split('_').join('-');
  await chrome.storage.session.set({ [key]: { status: 'busy', action } });
  if (showInPage) panel(tab.id, { title: t('aiBusy'), busy: true });
  const r = await callKinora({ type: 'ai', action, text: text.slice(0, 100000), lang: /^[A-Za-z0-9-]{0,35}$/.test(lang) ? lang : '' });
  const result = r.ok ? { status: 'done', action, text: r.text || '', model: r.model || '' } : { status: 'error', action, text: errorText(r) };
  await chrome.storage.session.set({ [key]: result });
  if (showInPage) panel(tab.id, { title: t('aiTitle_' + action), text: result.text, copyText: r.ok ? result.text : '', error: !r.ok });
}

async function sendScreenshot(tab, dataUrl) {
  await ready;
  const open = sync.getConfig().screenshots.open_editor;
  const r = await callKinora({ type: 'screenshot', png_data_url: dataUrl, title: (tab.title || '').slice(0, 300).replace(/[\u0000-\u001f\u007f]/g, ' '), open });
  if (r.ok) return { ok: true, text: t('shotSaved', [r.name || '']) };
  if (r.error === 'not_connected' || r.error === 'not_running') {
    // Kinora is not there: save it with the browser instead.
    const ext = dataUrl.startsWith('data:image/jpeg') ? 'jpg' : 'png';
    await chrome.downloads.download({ url: dataUrl, filename: `Kinora/${safeName(tab.title || 'Screenshot')}.${ext}`, conflictAction: 'uniquify' });
    return { ok: true, text: t('shotSavedBrowser') };
  }
  return { ok: false, text: errorText(r) };
}

export function safeName(s) {
  const n = String(s)
    .replace(/[\u0000-\u001f\u007f<>:"/\\|?*~]/g, ' ')
    .replace(/\s+/g, ' ')
    .trim()
    .replace(/^[.\s]+|[.\s]+$/g, '')
    .slice(0, 80);
  return n || 'Kinora';
}

async function videoAction(tab) {
  let videos = [];
  try {
    videos = (await inTab(tab.id, findVideos)) || [];
  } catch {}
  const direct = videos.filter((v) => v.kind === 'direct' && webUrl(v.src)).sort((a, b) => b.w * b.h - a.w * a.h)[0];
  if (direct) return callKinora({ type: 'download', url: direct.src, referrer: webUrl(tab.url) ? tab.url : undefined });
  if (!webUrl(tab.url)) return { ok: false, error: 'failed', message: 'not a web page' };
  return callKinora({ type: 'download_video', page_url: tab.url });
}

/** Image bytes for OCR: fetched by the extension when allowed (same origin / CORS / data:), converted to PNG when needed; else Kinora downloads the URL. */
async function ocrSource(src) {
  try {
    const resp = await fetch(src, { credentials: 'omit' });
    if (resp.ok) {
      let blob = await resp.blob();
      if (blob.size > 0 && blob.size <= 20 * 1024 * 1024) {
        if (!OCR_TYPES.includes(blob.type)) {
          const bmp = await createImageBitmap(blob);
          const c = new OffscreenCanvas(bmp.width, bmp.height);
          c.getContext('2d').drawImage(bmp, 0, 0);
          bmp.close();
          blob = await c.convertToBlob({ type: 'image/png' });
        }
        return { image_data_url: await blobToDataUrl(blob) };
      }
    }
  } catch {}
  return webUrl(src) ? { image_url: src } : null;
}

async function ocrImage(tab, src) {
  panel(tab.id, { title: t('ocrBusy'), busy: true });
  const source = await ocrSource(src);
  if (!source) return panel(tab.id, { title: t('ocrTitle'), text: t('errImageUnreadable'), error: true, autoHideMs: 6000 });
  const r = await callKinora({ type: 'ocr', copy: true, ...source });
  if (!r.ok) return panel(tab.id, { title: t('ocrTitle'), text: errorText(r), error: true });
  const text = (r.text || '').trim();
  let title = text ? (r.copied ? t('ocrCopied') : t('ocrTitle')) : t('ocrNothing');
  if (r.arabic_missing) title += ' — ' + t('ocrArabicMissing');
  panel(tab.id, { title, text, copyText: text });
}

// ---- context menus ------------------------------------------------------------------------------

const MENUS = [
  ['ocr', 'menuOcr', ['image']],
  ['saveImage', 'menuSaveImage', ['image']],
  ['downloadLink', 'menuDownloadLink', ['link']],
  ['translate', 'menuTranslate', ['selection']],
  ['explain', 'menuExplain', ['selection']],
  ['summarize', 'menuSummarize', ['selection']],
  ['noteSelection', 'menuSaveNote', ['selection']],
  ['downloadVideo', 'menuDownloadVideo', ['page', 'video']],
  ['listenAudio', 'menuListenAudio', ['page', 'video']],
];

function createMenus() {
  chrome.contextMenus.removeAll(() => {
    for (const [id, msg, contexts] of MENUS) chrome.contextMenus.create({ id, title: t(msg), contexts });
  });
}

chrome.runtime.onInstalled.addListener(() => {
  createMenus();
  syncNow();
});
chrome.runtime.onStartup.addListener(syncNow);

chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  if (!tab || tab.id < 0) return;
  const fid = info.frameId || undefined;
  switch (info.menuItemId) {
    case 'ocr':
      if (info.srcUrl) await ocrImage(tab, info.srcUrl);
      break;
    case 'saveImage':
      if (info.srcUrl && /^(https?:|data:image\/)/i.test(info.srcUrl)) {
        chrome.downloads.download({ url: originalImageUrl(info.srcUrl), conflictAction: 'uniquify' }).catch(() => flashBadge(tab.id, '!'));
      }
      break;
    case 'downloadLink': {
      if (!webUrl(info.linkUrl)) return panel(tab.id, { title: t('downloadTitle'), text: t('errNotWebLink'), error: true, autoHideMs: 5000 });
      const r = await callKinora({ type: 'download', url: info.linkUrl, referrer: webUrl(info.pageUrl) ? info.pageUrl : undefined });
      panel(tab.id, { title: r.ok ? t('downloadSent') : t('downloadTitle'), text: r.ok ? '' : errorText(r), error: !r.ok, autoHideMs: r.ok ? 3000 : 8000 });
      break;
    }
    case 'translate':
    case 'explain':
    case 'summarize': {
      let sel = '';
      try {
        sel = await inTab(tab.id, getSelectionText, [], fid);
      } catch {}
      await runAi(tab, info.menuItemId, 'selection', true, sel || info.selectionText || '');
      break;
    }
    case 'noteSelection': {
      let sel = '';
      try {
        sel = await inTab(tab.id, getSelectionText, [], fid);
      } catch {}
      const r = await callKinora({ type: 'save_note', title: (tab.title || '').slice(0, 300).replace(/[\u0000-\u001f\u007f]/g, ' '), text: (sel || info.selectionText || '').slice(0, 200000), url: webUrl(tab.url) ? tab.url : undefined });
      panel(tab.id, { title: r.ok ? t('noteSaved') : t('noteTitle'), text: r.ok ? '' : errorText(r), error: !r.ok, autoHideMs: r.ok ? 3000 : 8000 });
      break;
    }
    case 'downloadVideo': {
      const r = await videoAction(tab);
      panel(tab.id, { title: r.ok ? t('videoSent') : t('videoTitle'), text: r.ok ? '' : errorText(r), error: !r.ok, autoHideMs: r.ok ? 3000 : 8000 });
      break;
    }
    case 'listenAudio': {
      const r = webUrl(tab.url) ? await callKinora({ type: 'play_audio', page_url: tab.url }) : { ok: false, error: 'failed' };
      panel(tab.id, { title: r.ok ? t('listenSent') : t('listenTitle'), text: r.ok ? '' : errorText(r), error: !r.ok, autoHideMs: r.ok ? 3000 : 8000 });
      break;
    }
  }
});

// ---- messages from the popup / gallery (extension pages only) ----------------------------------

chrome.runtime.onMessage.addListener((msg, sender, reply) => {
  if (sender.id !== chrome.runtime.id || !msg || typeof msg !== 'object') return false;
  // Content script of the audio-only mode (YouTube tabs).
  if (sender.tab && !sender.url?.startsWith(`chrome-extension://${chrome.runtime.id}/`)) {
    if (msg.type === 'kinora-audio-active') {
      audioTabs.add(sender.tab.id);
      refreshBadge(sender.tab.id);
    } else if (msg.type === 'kinora-audio-reset') {
      lastAudio.delete(sender.tab.id);
      audioTabs.delete(sender.tab.id);
      refreshBadge(sender.tab.id);
    } else if (msg.type === 'kinora-close-tab') {
      // Scroll brake / hidden-section cover: "Close the tab".
      chrome.tabs.remove(sender.tab.id).catch(() => {});
    }
    return false;
  }
  handlePageCommand(msg, sender).then(reply, (e) => reply({ ok: false, text: String(e && e.message ? e.message : e) }));
  return true;
});

async function handlePageCommand(msg, sender) {
  await ready;
  // The focus page (focus.html) acts on the tab it is shown in.
  const ownTab = sender && sender.tab ? sender.tab.id : -1;
  const site = typeof msg.site === 'string' && /^[a-z0-9.-]{1,253}$/.test(msg.site) ? msg.site : '';
  const back = typeof msg.url === 'string' && webUrl(msg.url) ? msg.url : '';
  switch (msg.cmd) {
    case 'refreshConfig':
      return { ok: await sync.refresh() };
    case 'popupInfo': {
      const tab = msg.tabId > 0 ? await chrome.tabs.get(msg.tabId).catch(() => null) : null;
      return focus.info(tab);
    }
    case 'openSettings': {
      const r = await callKinora({ type: 'open_settings' });
      return { ok: r.ok, text: r.ok ? '' : errorText(r) };
    }
    case 'focusInfo':
      return focus.pageInfo(site);
    case 'focusContinue':
      if (ownTab < 0 || !back) return { ok: false };
      if (msg.mode === 'pause' && site) await focus.allow(site);
      await chrome.tabs.update(ownTab, { url: back });
      return { ok: true };
    case 'focusExtend': {
      if (ownTab < 0 || !site) return { ok: false };
      const ok = await focus.extend(site);
      if (ok && back) await chrome.tabs.update(ownTab, { url: back });
      return { ok };
    }
    case 'focusClose':
      if (ownTab >= 0) await chrome.tabs.remove(ownTab).catch(() => {});
      return { ok: true };
  }
  const tab = msg.tabId ? await chrome.tabs.get(msg.tabId) : null;
  switch (msg.cmd) {
    case 'fullShot':
    case 'visibleShot': {
      const data = msg.cmd === 'fullShot' ? await captureFullPage(tab) : await captureVisible(tab);
      return sendScreenshot(tab, data);
    }
    case 'ai':
      runAi(tab, msg.action, msg.source, false);
      return { ok: true };
    case 'video': {
      const r = await videoAction(tab);
      return { ok: r.ok, text: r.ok ? t('videoSent') : errorText(r) };
    }
    default:
      return { ok: false, text: 'unknown command' };
  }
}

// ---- "Send downloads to Kinora" (off by default; Kinora → Settings → Browser) -------------------

chrome.downloads.onCreated.addListener(async (item) => {
  await ready;
  const { to_kinora, min_mb } = sync.getConfig().downloads;
  if (!to_kinora || item.byExtensionId === chrome.runtime.id || item.incognito) return;
  // Only a download the user just started. Chrome also reports items of its download HISTORY
  // through onCreated when it loads them (browser start, extension reload): those must never be
  // downloaded again.
  if (item.state !== 'in_progress') return;
  const started = Date.parse(item.startTime || '');
  if (!Number.isFinite(started) || Date.now() - started > 15000) return;
  const url = item.finalUrl || item.url;
  if (!webUrl(url)) return; // blob:, data:, file: stay in the browser
  const min = Math.max(0, Number(min_mb) || 0) * 1024 * 1024;
  if (item.totalBytes > 0 && item.totalBytes < min) return;
  try {
    await chrome.downloads.pause(item.id);
  } catch {}
  const name = (item.filename || '').split(/[\\/]/).pop();
  const r = await callKinora({ type: 'download', url, referrer: webUrl(item.referrer) ? item.referrer : undefined, filename: name && !/[\\/:]/.test(name) ? name.slice(0, 255) : undefined });
  if (r.ok) {
    try {
      await chrome.downloads.cancel(item.id);
      await chrome.downloads.erase({ id: item.id });
    } catch {}
  } else {
    try {
      await chrome.downloads.resume(item.id);
    } catch {}
  }
});

// ---- Audio only on YouTube ---------------------------------------------------------------------
// Observe googlevideo.com/videoplayback requests (webRequest, non-blocking), take the audio
// stream's URL without its byte range and let the content script put it on the page's <video>.

const lastAudio = new Map(); // tabId -> audio URL sent
const audioTabs = new Set(); // tabs currently playing audio only
let audioOn = null; // cached setting
let webRequestArmed = false;

async function audioEnabled() {
  if (audioOn === null) audioOn = (await chrome.storage.local.get({ audioOnly: false })).audioOnly;
  return audioOn;
}

chrome.storage.onChanged.addListener((changes, area) => {
  if (area === 'local' && changes.audioOnly) audioOn = !!changes.audioOnly.newValue;
});

function onMediaRequest(d) {
  if (d.tabId < 0) return;
  const url = audioOnlyUrl(d.url);
  if (!url) return;
  audioEnabled().then((on) => {
    if (!on || lastAudio.get(d.tabId) === url) return;
    lastAudio.set(d.tabId, url);
    chrome.tabs.sendMessage(d.tabId, { type: 'kinora-audio-src', url }).catch(() => {});
  });
}

function armWebRequest() {
  if (webRequestArmed || !chrome.webRequest) return;
  chrome.webRequest.onBeforeRequest.addListener(onMediaRequest, { urls: ['*://*.googlevideo.com/videoplayback*'] });
  webRequestArmed = true;
}
// Top level: wakes the service worker for the requests once the permission is granted.
armWebRequest();

async function hasAudioPermissions() {
  return chrome.permissions.contains({ permissions: ['webRequest'], origins: AUDIO_ORIGINS });
}

/** `audioOnly` in storage is the mode as applied here (Kinora's setting + the browser permission). */
async function setAudioOnly(on) {
  if (on && !(await hasAudioPermissions())) on = false;
  await chrome.storage.local.set({ audioOnly: on });
  audioOn = on;
  const registered = (await chrome.scripting.getRegisteredContentScripts({ ids: [AUDIO_SCRIPT_ID] })).length > 0;
  const tabs = await chrome.tabs.query({ url: ['*://*.youtube.com/*'] }).catch(() => []);
  if (on) {
    armWebRequest();
    if (!registered) {
      await chrome.scripting.registerContentScripts([{ id: AUDIO_SCRIPT_ID, matches: ['*://*.youtube.com/*'], js: ['youtube_audio.js'], runAt: 'document_start', allFrames: false }]);
    }
    for (const tab of tabs) {
      chrome.scripting.executeScript({ target: { tabId: tab.id }, files: ['youtube_audio.js'] }).catch(() => {});
    }
  } else {
    if (registered) await chrome.scripting.unregisterContentScripts({ ids: [AUDIO_SCRIPT_ID] });
    for (const tab of tabs) chrome.tabs.sendMessage(tab.id, { type: 'kinora-audio-off' }).catch(() => {});
    lastAudio.clear();
    const was = [...audioTabs];
    audioTabs.clear();
    was.forEach(refreshBadge);
  }
}

async function applyAudio(cfg) {
  const want = cfg.youtube.audio_only && (await hasAudioPermissions());
  if (want !== (await audioEnabled())) await setAudioOnly(want);
  else if (want) armWebRequest();
}

// The permission prompt can close the popup: apply Kinora's settings again here.
chrome.permissions.onAdded.addListener(async () => {
  armWebRequest();
  await ready;
  await applyConfig(sync.getConfig(), true);
});
chrome.permissions.onRemoved.addListener(async () => {
  await ready;
  await applyConfig(sync.getConfig(), true);
});

// ---- badge ------------------------------------------------------------------------------------
// Per tab: AUDIO (audio only playing) or the minutes left of a daily limit. Global: "!" when a
// feature turned on in Kinora still needs access in this browser.

let globalBadge = '';

function refreshBadge(tabId) {
  const audio = audioTabs.has(tabId);
  const left = focus.badgeText(tabId);
  const text = audio ? t('badgeAudio') : left || globalBadge;
  chrome.action.setBadgeText({ tabId, text }).catch(() => {});
  const color = audio ? '#6c5ce7' : left ? (left === '0m' ? '#d64545' : '#1f9d55') : '#c27c0e';
  chrome.action.setBadgeBackgroundColor({ tabId, color }).catch(() => {});
}
focus.setBadgeListener(refreshBadge);

chrome.tabs.onRemoved.addListener((tabId) => {
  lastAudio.delete(tabId);
  audioTabs.delete(tabId);
  chrome.storage.session.remove(`ai_${tabId}`).catch(() => {});
});

// ---- Kinora's settings ------------------------------------------------------------------------

/** Run focus_sites.js on the feed sites the enabled features need (and the user allowed). */
async function syncFocusScript(cfg) {
  const granted = [];
  for (const o of siteScriptOrigins(cfg)) if (await chrome.permissions.contains({ origins: [o] })) granted.push(o);
  const [cur] = await chrome.scripting.getRegisteredContentScripts({ ids: [FOCUS_SCRIPT_ID] });
  if (cur && [...cur.matches].sort().join(' ') === granted.join(' ')) return;
  if (cur) await chrome.scripting.unregisterContentScripts({ ids: [FOCUS_SCRIPT_ID] });
  if (!granted.length) return;
  await chrome.scripting.registerContentScripts([{ id: FOCUS_SCRIPT_ID, matches: granted, js: ['focus_sites.js'], runAt: 'document_start', allFrames: false }]);
  // Tabs that are already open get it now (the script ignores a second start).
  const tabs = await chrome.tabs.query({ url: granted }).catch(() => []);
  for (const tab of tabs) chrome.scripting.executeScript({ target: { tabId: tab.id }, files: ['focus_sites.js'] }).catch(() => {});
}

let stateSentAt = 0;

/** What the enabled features still need from this browser: popup banner, "!" badge, Kinora's page. */
async function updateMissing(cfg, force) {
  const need = neededAccess(cfg);
  const missing = { permissions: [], origins: [] };
  for (const p of need.permissions) if (!(await chrome.permissions.contains({ permissions: [p] }))) missing.permissions.push(p);
  for (const o of need.origins) if (!(await chrome.permissions.contains({ origins: [o] }))) missing.origins.push(o);
  const { kinoraMissing } = await chrome.storage.local.get({ kinoraMissing: null });
  const changed = JSON.stringify(kinoraMissing) !== JSON.stringify(missing);
  if (changed) await chrome.storage.local.set({ kinoraMissing: missing });
  const bang = missing.permissions.length || missing.origins.length ? '!' : '';
  if (bang !== globalBadge || changed) {
    globalBadge = bang;
    chrome.action.setBadgeText({ text: bang }).catch(() => {});
    chrome.action.setBadgeBackgroundColor({ color: '#c27c0e' }).catch(() => {});
    const tabs = await chrome.tabs.query({ active: true }).catch(() => []);
    tabs.forEach((tb) => refreshBadge(tb.id));
  }
  if (sync.kinoraUp() && (changed || force || Date.now() - stateSentAt > STATE_EVERY_MS)) {
    const r = await sync.reportState(missing);
    if (r.ok) stateSentAt = Date.now();
  }
}

async function applyConfig(cfg, force = false) {
  await applyAudio(cfg).catch(() => {});
  await syncFocusScript(cfg).catch(() => {});
  await updateMissing(cfg, force).catch(() => {});
  await focus.enforceAll().catch(() => {});
  await focus.checkpoint().catch(() => {});
}

/** Ask Kinora for its settings (startup, popup, alarm); the push port follows. */
async function syncNow() {
  await ready;
  await sync.refresh();
}

focus.init({ getConfig: sync.getConfig, reportUsage: sync.reportUsage, canReport: sync.kinoraUp, ready: () => ready });
sync.onConfig((cfg) => applyConfig(cfg, true));

// Every minute: refresh the settings (when the push channel is closed), count time, enforce,
// report. Alarms wake the service worker; the open native port keeps it alive in between.
chrome.alarms.onAlarm.addListener(async (a) => {
  if (a.name !== TICK) return;
  await ready;
  await sync.poll();
  await focus.tick().catch(() => {});
  await updateMissing(sync.getConfig(), false).catch(() => {});
});
chrome.alarms.get(TICK).then((a) => {
  if (!a) chrome.alarms.create(TICK, { periodInMinutes: 1, delayInMinutes: 0.1 });
});

const ready = sync.loadCached().then(
  (cfg) => {
    applyConfig(cfg);
    sync.refresh();
  },
  () => {},
);
