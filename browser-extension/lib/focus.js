// Focus features enforced in the background (configured in Kinora → Settings → Browser):
// time on the user's distracting / limited sites, daily limits (badge + cover page, "+5 minutes"
// once a day), the mindful pause, blocking during Kinora's Pomodoro focus or a schedule, and
// TikTok blocking. Only the sites the user listed are counted; the numbers go only to Kinora on
// this PC (report_usage).

import { hostOf, siteMatch, trackedSites, limitFor, focusState, dayKey } from './config.js';

const PAGE = 'focus.html';
/** After "Continue" on the pause, the site is not paused again for this long. */
const ALLOW_MS = 10 * 60000;
/** Longest time added by one checkpoint (the minute alarm wakes the worker; anything longer was a gap). */
const MAX_STEP_MS = 75000;
const EXTRA_SECS = 300;
const REPORT_EVERY_MS = 5 * 60000;

let getConfig = () => null;
let reportUsage = async () => ({ ok: false });
let canReport = () => true;
/** Resolves once the cached config is loaded (an event can wake the worker before that). */
let whenReady = async () => {};
let cur = null; // {tabId, site, since, counting}
let winFocused = true;
let idle = 'active';
let timer = 0;
const tabSite = new Map(); // tabId -> site the tab showed (pause on entering a site only)
const badge = new Map(); // tabId -> minutes-left text

export function init(opts) {
  getConfig = opts.getConfig;
  reportUsage = opts.reportUsage;
  if (opts.canReport) canReport = opts.canReport;
  if (opts.ready) whenReady = opts.ready;
  chrome.idle.setDetectionInterval(120);
  chrome.idle.queryState(120).then((s) => (idle = s)).catch(() => {});
  chrome.idle.onStateChanged.addListener((s) => {
    idle = s;
    checkpoint();
  });
  chrome.windows.onFocusChanged.addListener((w) => {
    winFocused = w !== chrome.windows.WINDOW_ID_NONE;
    checkpoint();
  });
  chrome.tabs.onActivated.addListener(() => checkpoint());
  chrome.tabs.onUpdated.addListener((tabId, info, tab) => {
    if (info.url) onNavigate(tab);
    if (info.url || 'audible' in info) checkpoint();
  });
  chrome.tabs.onRemoved.addListener((tabId) => {
    tabSite.delete(tabId);
    badge.delete(tabId);
    if (cur && cur.tabId === tabId) checkpoint();
  });
  chrome.storage.session.get({ focusCur: null }).then(({ focusCur }) => {
    if (!cur && focusCur) cur = focusCur;
  });
}

// ---- storage ------------------------------------------------------------------------------------

async function loadUsage() {
  const today = dayKey(new Date());
  const { usage } = await chrome.storage.local.get({ usage: null });
  if (usage && usage.day === today && usage.sites) return usage;
  const fresh = { day: today, sites: {}, extra: {} };
  if (usage && usage.day && usage.sites && Object.keys(usage.sites).length) {
    // A new day: keep yesterday's totals until Kinora has them.
    await chrome.storage.local.set({ usagePending: { day: usage.day, sites: usage.sites } });
  }
  await chrome.storage.local.set({ usage: fresh });
  return fresh;
}

/** Seconds used today on `site` and whether "+5 minutes" was used. */
export async function usedToday(site) {
  const u = await loadUsage();
  return { secs: u.sites[site] || 0, extra: !!u.extra[site] };
}

async function allowed(site) {
  const { focusAllow } = await chrome.storage.session.get({ focusAllow: {} });
  return (focusAllow[site] || 0) > Date.now();
}

export async function allow(site) {
  const { focusAllow } = await chrome.storage.session.get({ focusAllow: {} });
  focusAllow[site] = Date.now() + ALLOW_MS;
  await chrome.storage.session.set({ focusAllow });
}

/** "+5 minutes" (once per site and day). */
export async function extend(site) {
  const u = await loadUsage();
  if (u.extra[site]) return false;
  u.extra[site] = true;
  await chrome.storage.local.set({ usage: u });
  return true;
}

// ---- counting -----------------------------------------------------------------------------------

async function activeTab() {
  try {
    const [tab] = await chrome.tabs.query({ active: true, lastFocusedWindow: true });
    return tab || null;
  } catch {
    return null;
  }
}

let chain = Promise.resolve();
/** Add the time since the last checkpoint, then look at the active tab again (one at a time). */
export function checkpoint() {
  chain = chain.then(step, step);
  return chain;
}

async function step() {
  await whenReady();
  const cfg = getConfig();
  const now = Date.now();
  if (cur && cur.counting && cur.site) {
    const step = Math.min(Math.max(0, now - cur.since), MAX_STEP_MS);
    if (step >= 500) {
      const u = await loadUsage();
      u.sites[cur.site] = Math.min(86400, (u.sites[cur.site] || 0) + step / 1000);
      await chrome.storage.local.set({ usage: u });
    }
  }
  const sites = trackedSites(cfg);
  const tab = sites.length ? await activeTab() : null;
  const host = tab ? hostOf(tab.url) : null;
  const site = siteMatch(host, sites);
  const counting = !!site && idle !== 'locked' && ((winFocused && idle === 'active') || !!tab.audible);
  cur = { tabId: tab ? tab.id : -1, site, since: now, counting };
  chrome.storage.session.set({ focusCur: cur }).catch(() => {});
  clearTimeout(timer);
  if (tab && host) {
    await enforce(tab, false);
    await updateBadge(tab, host);
  }
}

async function updateBadge(tab, host) {
  const cfg = getConfig();
  const lim = limitFor(cfg, host);
  if (!lim) {
    if (badge.delete(tab.id)) onBadge(tab.id);
    return;
  }
  const { secs, extra } = await usedToday(lim.site);
  const left = lim.minutes * 60 + (extra ? EXTRA_SECS : 0) - secs;
  badge.set(tab.id, `${Math.max(0, Math.ceil(left / 60))}m`);
  onBadge(tab.id);
  // Close to the limit: check again exactly when it is reached.
  if (cur && cur.counting && left > 0 && left < 90) timer = setTimeout(checkpoint, left * 1000 + 300);
}

let onBadge = () => {};
/** Called when the minutes-left text of a tab changes. */
export function setBadgeListener(f) {
  onBadge = f;
}
/** Minutes-left text for a tab ('' when none). */
export function badgeText(tabId) {
  return badge.get(tabId) || '';
}

// ---- rules --------------------------------------------------------------------------------------

function cover(tab, mode, site) {
  const q = new URLSearchParams({ m: mode, s: site });
  if (tab.url && tab.url.length <= 4000) q.set('u', tab.url);
  return chrome.tabs.update(tab.id, { url: chrome.runtime.getURL(`${PAGE}?${q}`) }).catch(() => {});
}

/** Hard rules for a tab: focus time, TikTok block, daily limit. Returns true when covered. */
async function enforce(tab, entering) {
  const cfg = getConfig();
  const host = hostOf(tab.url);
  if (!host) return false;
  const now = Date.now();
  const distracting = siteMatch(host, cfg.distracting);
  if (distracting && focusState(cfg, now).active) {
    await cover(tab, 'focus', distracting);
    return true;
  }
  if (cfg.feeds.tiktok_block && siteMatch(host, ['tiktok.com'])) {
    await cover(tab, 'block', 'tiktok.com');
    return true;
  }
  const lim = limitFor(cfg, host);
  if (lim) {
    const { secs, extra } = await usedToday(lim.site);
    if (secs >= lim.minutes * 60 + (extra ? EXTRA_SECS : 0)) {
      await cover(tab, 'limit', lim.site);
      return true;
    }
  }
  if (entering && cfg.pause.on && distracting && !(await allowed(distracting))) {
    await cover(tab, 'pause', distracting);
    return true;
  }
  return false;
}

async function onNavigate(tab) {
  await whenReady();
  const host = hostOf(tab.url);
  const cfg = getConfig();
  const site = host ? siteMatch(host, cfg.distracting) : null;
  const before = tabSite.get(tab.id) || null;
  if (host) tabSite.set(tab.id, site);
  else if (!tab.url || !tab.url.startsWith(chrome.runtime.getURL(''))) tabSite.delete(tab.id);
  // The pause shows when a tab enters a distracting site, not on every page inside it.
  await enforce(tab, !!site && site !== before);
}

/** Config changed or a minute passed: cover open tabs that a rule now applies to. */
export async function enforceAll() {
  const cfg = getConfig();
  const blocking = focusState(cfg, Date.now()).active || cfg.feeds.tiktok_block;
  if (!blocking) return;
  const tabs = await chrome.tabs.query({}).catch(() => []);
  for (const tab of tabs) if (tab.url) await enforce(tab, false);
}

/** Minute alarm: count, enforce, send the totals to Kinora every few minutes. */
export async function tick() {
  await checkpoint();
  await enforceAll();
  if (!canReport()) return;
  const { usageReportedAt, usagePending } = await chrome.storage.local.get({ usageReportedAt: 0, usagePending: null });
  if (usagePending) {
    const r = await reportUsage(usagePending.day, usagePending.sites);
    if (r.ok || r.error === 'bad_request') await chrome.storage.local.remove('usagePending');
  }
  if (Date.now() - usageReportedAt >= REPORT_EVERY_MS) {
    const u = await loadUsage();
    if (Object.keys(u.sites).length) {
      const r = await reportUsage(u.day, u.sites);
      if (r.ok) await chrome.storage.local.set({ usageReportedAt: Date.now() });
    }
  }
}

/** For the popup: focus state and today's limit on a tab. */
export async function info(tab) {
  const cfg = getConfig();
  const f = focusState(cfg, Date.now());
  const host = tab ? hostOf(tab.url) : null;
  const lim = host ? limitFor(cfg, host) : null;
  let limit = null;
  if (lim) {
    const { secs, extra } = await usedToday(lim.site);
    limit = { site: lim.site, left: Math.max(0, lim.minutes * 60 + (extra ? EXTRA_SECS : 0) - secs) };
  }
  return { focusUntil: f.active ? f.until : 0, limit };
}

/** For the cover page. */
export async function pageInfo(site) {
  const cfg = getConfig();
  const f = focusState(cfg, Date.now());
  const minutes = (cfg.limits.on && cfg.limits.sites[site]) || 0;
  const { extra } = await usedToday(site);
  return { focusUntil: f.active ? f.until : 0, minutes, extraUsed: extra, pauseSeconds: cfg.pause.seconds };
}
