// Kinora ↔ extension settings sync.
// - The config comes from Kinora (`get_config`) on startup, every minute (alarm) and when the
//   popup opens, and is cached in chrome.storage.local (`kinoraConfig`) for when Kinora is closed.
// - Push: while Kinora runs, a chrome.runtime.connectNative port stays open and sends
//   `wait_config {rev}` long polls; Kinora answers as soon as a setting changes (≤ 25 s each).
//   An open native port also keeps the service worker alive.
// - Reports back (`report_state`: which permissions are missing; `report_usage`: time on the
//   user's distracting sites). These go only to Kinora on this PC.

import { HOST, callKinora } from './bridge.js';
import { normalizeConfig, DEFAULT_CONFIG } from './config.js';

let config = null;
let rev = 0;
const listeners = [];

/** Current config (normalized; defaults until the cache or Kinora answered). */
export function getConfig() {
  return config || normalizeConfig(DEFAULT_CONFIG);
}

/** Call `f(config)` whenever the config changes. */
export function onConfig(f) {
  listeners.push(f);
}

/** Load the cached config (service worker start). */
export async function loadCached() {
  const { kinoraConfig, kinoraRev } = await chrome.storage.local.get({ kinoraConfig: null, kinoraRev: 0 });
  config = normalizeConfig(kinoraConfig || DEFAULT_CONFIG);
  rev = Number(kinoraRev) || 0;
  return config;
}

async function apply(raw, newRev) {
  const c = normalizeConfig(raw);
  const changed = JSON.stringify(c) !== JSON.stringify(config);
  config = c;
  rev = Number(newRev) || 0;
  await chrome.storage.local.set({ kinoraConfig: c, kinoraRev: rev, kinoraSeen: Date.now() });
  if (changed) for (const f of listeners) await Promise.resolve(f(c)).catch(() => {});
}

let failedAt = 0;

/** Ask Kinora for the config now. True when Kinora answered. */
export async function refresh() {
  const r = await callKinora({ type: 'get_config' });
  if (!r.ok || !r.config || typeof r.config !== 'object') {
    failedAt = Date.now();
    return false;
  }
  failedAt = 0;
  await apply(r.config, r.rev);
  ensurePort();
  return true;
}

/** Did Kinora answer lately? (Reports wait while it is away.) */
export function kinoraUp() {
  return !!port || !failedAt;
}

/** Minute alarm: nothing to do while the push channel is open; while Kinora is away, ask only every 5 minutes (each ask starts the small native host). */
export async function poll() {
  if (port) return true;
  if (failedAt && Date.now() - failedAt < 5 * 60000) return false;
  return refresh();
}

// ---- push channel -------------------------------------------------------------------------------

let port = null;
let retryAt = 0;
let quickFails = 0;
let seq = 0;

function closePort() {
  if (!port) return;
  try {
    port.disconnect();
  } catch {}
  port = null;
}

/** Open the push channel unless it is open (or failed recently). */
export function ensurePort() {
  if (port || Date.now() < retryAt) return;
  let p;
  try {
    p = chrome.runtime.connectNative(HOST);
  } catch {
    retryAt = Date.now() + 10 * 60000;
    return;
  }
  port = p;
  const opened = Date.now();
  const send = () => {
    if (port !== p) return;
    try {
      p.postMessage({ v: 1, id: `w-${Date.now().toString(36)}-${(++seq).toString(36)}`, type: 'wait_config', rev });
    } catch {
      closePort();
    }
  };
  p.onMessage.addListener(async (m) => {
    if (port !== p || !m || typeof m !== 'object') return;
    if (m.ok && m.config && typeof m.config === 'object') {
      quickFails = 0;
      if (m.changed || Number(m.rev) !== rev) await apply(m.config, m.rev);
      send();
    } else {
      // Kinora stopped (or is too old for the push channel): the minute alarm tries again.
      closePort();
      retryAt = Date.now() + (m.error === 'bad_request' ? 30 * 60000 : 55000);
    }
  });
  p.onDisconnect.addListener(() => {
    void chrome.runtime.lastError;
    if (port === p) port = null;
    if (Date.now() - opened < 5000) {
      quickFails = Math.min(quickFails + 1, 6);
      retryAt = Date.now() + Math.min(30, 2 ** quickFails) * 60000;
    }
  });
  send();
}

// ---- reports ------------------------------------------------------------------------------------

/** Random id of this install (one per browser profile), never tied to the user. */
export async function clientId() {
  let { clientId: id } = await chrome.storage.local.get({ clientId: '' });
  if (!/^[A-Za-z0-9_-]{8,40}$/.test(id)) {
    id = crypto.randomUUID().replace(/-/g, '');
    await chrome.storage.local.set({ clientId: id });
  }
  return id;
}

export function browserName() {
  const brands = (navigator.userAgentData && navigator.userAgentData.brands) || [];
  if (brands.some((b) => /edge/i.test(b.brand)) || /\bEdg\//.test(navigator.userAgent)) return 'edge';
  return 'chrome';
}

/** Tell Kinora which permissions the enabled features still need in this browser. */
export async function reportState(missing) {
  const list = [...(missing.permissions || []), ...(missing.origins || [])].slice(0, 64);
  return callKinora({ type: 'report_state', client: await clientId(), browser: browserName(), version: chrome.runtime.getManifest().version, missing: list });
}

/** Send one day's running totals ({site: seconds}). */
export async function reportUsage(day, sites) {
  const clean = {};
  for (const [k, v] of Object.entries(sites || {}).slice(0, 300)) clean[k] = Math.max(0, Math.min(86400, Math.round(v)));
  return callKinora({ type: 'report_usage', client: await clientId(), day, sites: clean });
}
