// The extension's settings live in Kinora (Settings → Browser) and arrive as one JSON object
// (bridge `get_config` / `wait_config`, see crates/kinora-bridge/src/config.rs). Pure helpers
// only: normalizing that object, matching sites, which browser permissions the enabled features
// need, focus schedules. Nothing here talks to Kinora or the browser.

/** Optional host access per known site (manifest optional_host_permissions). */
export const KNOWN_SITES = {
  'youtube.com': ['*://*.youtube.com/*'],
  'instagram.com': ['*://*.instagram.com/*'],
  'facebook.com': ['*://*.facebook.com/*'],
  'tiktok.com': ['*://*.tiktok.com/*'],
  'x.com': ['*://*.x.com/*', '*://*.twitter.com/*'],
  'twitter.com': ['*://*.twitter.com/*', '*://*.x.com/*'],
  'reddit.com': ['*://*.reddit.com/*'],
};
export const AUDIO_ORIGINS = ['*://*.youtube.com/*', '*://*.googlevideo.com/*'];
/** Sites with endless feeds (scroll brake). */
export const FEED_SITES = ['youtube.com', 'instagram.com', 'facebook.com', 'tiktok.com', 'x.com', 'reddit.com'];

export const DEFAULT_CONFIG = Object.freeze({
  schema: 1,
  downloads: { to_kinora: false, min_mb: 2 },
  screenshots: { open_editor: false },
  youtube: { audio_only: false, hide_shorts: false, hide_recommendations: false, no_autoplay: false, hide_comments: false },
  feeds: { instagram_reels: false, instagram_feed: false, facebook_reels: false, facebook_feed: false, tiktok_block: false, x_following: false, hide_counts: false },
  scroll_brake: { on: false, screens: 20 },
  pause: { on: false, seconds: 5 },
  distracting: [],
  grayscale: false,
  limits: { on: false, sites: {} },
  focus: { pomodoro: false, active: false, until: 0, schedule: { on: false, days: [], ranges: [] } },
});

const HOST_RE = /^(?=.{1,253}$)(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/;

export function validHost(s) {
  return typeof s === 'string' && HOST_RE.test(s);
}

const bool = (v) => v === true;
function num(v, def, min, max) {
  const n = Number(v);
  return Number.isFinite(n) ? Math.min(max, Math.max(min, Math.round(n))) : def;
}

/** A safe, complete config from whatever Kinora (or the cache) gave: unknown fields dropped, every value checked. */
export function normalizeConfig(raw) {
  const r = raw && typeof raw === 'object' ? raw : {};
  const g = (o, k) => (o && typeof o === 'object' && o[k] && typeof o[k] === 'object' ? o[k] : {});
  const yt = g(r, 'youtube');
  const fd = g(r, 'feeds');
  const lim = g(r, 'limits');
  const fo = g(r, 'focus');
  const sc = g(fo, 'schedule');
  const sites = {};
  for (const [k, v] of Object.entries(g(lim, 'sites')).slice(0, 100)) {
    const m = num(v, 0, 0, 1440);
    if (validHost(k) && m > 0) sites[k] = m;
  }
  const ranges = (Array.isArray(sc.ranges) ? sc.ranges : [])
    .filter((p) => Array.isArray(p) && p.length === 2 && p.every((x) => Number.isInteger(x) && x >= 0 && x <= 1440) && p[0] !== p[1])
    .slice(0, 12)
    .map((p) => [p[0], p[1]]);
  return {
    schema: 1,
    downloads: { to_kinora: bool(g(r, 'downloads').to_kinora), min_mb: num(g(r, 'downloads').min_mb, 2, 0, 10000) },
    screenshots: { open_editor: bool(g(r, 'screenshots').open_editor) },
    youtube: {
      audio_only: bool(yt.audio_only),
      hide_shorts: bool(yt.hide_shorts),
      hide_recommendations: bool(yt.hide_recommendations),
      no_autoplay: bool(yt.no_autoplay),
      hide_comments: bool(yt.hide_comments),
    },
    feeds: {
      instagram_reels: bool(fd.instagram_reels),
      instagram_feed: bool(fd.instagram_feed),
      facebook_reels: bool(fd.facebook_reels),
      facebook_feed: bool(fd.facebook_feed),
      tiktok_block: bool(fd.tiktok_block),
      x_following: bool(fd.x_following),
      hide_counts: bool(fd.hide_counts),
    },
    scroll_brake: { on: bool(g(r, 'scroll_brake').on), screens: num(g(r, 'scroll_brake').screens, 20, 5, 100) },
    pause: { on: bool(g(r, 'pause').on), seconds: num(g(r, 'pause').seconds, 5, 3, 30) },
    distracting: [...new Set((Array.isArray(r.distracting) ? r.distracting : []).filter(validHost))].slice(0, 100),
    grayscale: bool(r.grayscale),
    limits: { on: bool(lim.on), sites },
    focus: {
      pomodoro: bool(fo.pomodoro),
      active: bool(fo.active),
      until: num(fo.until, 0, 0, 8.64e15),
      schedule: {
        on: bool(sc.on),
        days: [...new Set((Array.isArray(sc.days) ? sc.days : []).filter((d) => Number.isInteger(d) && d >= 0 && d <= 6))],
        ranges,
      },
    },
  };
}

/** `www.youtube.com` of an http(s) URL (lowercase, no `www.`), else null. */
export function hostOf(url) {
  try {
    const u = new URL(url);
    if (u.protocol !== 'http:' && u.protocol !== 'https:') return null;
    return u.hostname.toLowerCase().replace(/^www\./, '').replace(/\.$/, '');
  } catch {
    return null;
  }
}

/** The entry of `sites` that `host` belongs to (`m.youtube.com` → `youtube.com`), else null. */
export function siteMatch(host, sites) {
  if (!host) return null;
  for (const s of sites) if (host === s || host.endsWith('.' + s)) return s;
  return null;
}

/** Host-permission patterns that cover `site`, or null when it is not a known site. */
export function knownOrigins(site) {
  for (const [k, o] of Object.entries(KNOWN_SITES)) if (site === k || site.endsWith('.' + k)) return o;
  return null;
}

/** Sites whose time is counted: only the user's distracting / limited sites, and only while a focus feature is on. */
export function trackedSites(cfg) {
  const any = cfg.pause.on || cfg.limits.on || cfg.focus.pomodoro || cfg.focus.schedule.on || cfg.grayscale;
  if (!any) return [];
  const s = new Set(cfg.distracting);
  if (cfg.limits.on) for (const k of Object.keys(cfg.limits.sites)) s.add(k);
  return [...s];
}

/** The daily limit that applies to `host`: {site, minutes} or null. */
export function limitFor(cfg, host) {
  if (!cfg.limits.on) return null;
  const site = siteMatch(host, Object.keys(cfg.limits.sites));
  return site ? { site, minutes: cfg.limits.sites[site] } : null;
}

/** Origins the page script (focus_sites.js) must run on for the enabled features. */
export function siteScriptOrigins(cfg) {
  const o = new Set();
  const add = (site) => (knownOrigins(site) || []).forEach((p) => o.add(p));
  const yt = cfg.youtube;
  if (yt.hide_shorts || yt.hide_recommendations || yt.no_autoplay || yt.hide_comments) add('youtube.com');
  if (cfg.feeds.instagram_reels || cfg.feeds.instagram_feed) add('instagram.com');
  if (cfg.feeds.facebook_reels || cfg.feeds.facebook_feed) add('facebook.com');
  if (cfg.feeds.x_following) add('x.com');
  if (cfg.feeds.hide_counts) {
    add('youtube.com');
    add('instagram.com');
  }
  if (cfg.scroll_brake.on) FEED_SITES.forEach(add);
  if (cfg.grayscale) cfg.distracting.forEach(add);
  return [...o].sort();
}

/** What the enabled features need from the browser: {permissions, origins} (sorted, no duplicates). */
export function neededAccess(cfg) {
  const perms = new Set();
  const origins = new Set(siteScriptOrigins(cfg));
  if (cfg.youtube.audio_only) {
    perms.add('webRequest');
    AUDIO_ORIGINS.forEach((x) => origins.add(x));
  }
  if (cfg.feeds.tiktok_block) KNOWN_SITES['tiktok.com'].forEach((x) => origins.add(x));
  // Pause, limits, focus blocking and counting need to see which site a tab shows: the known
  // sites through their host access, any other site through "tabs".
  for (const site of trackedSites(cfg)) {
    const k = knownOrigins(site);
    if (k) k.forEach((x) => origins.add(x));
    else perms.add('tabs');
  }
  return { permissions: [...perms].sort(), origins: [...origins].sort() };
}

/** Is `date` inside the focus schedule? Returns the end (ms) of the current range, or 0. */
export function scheduleEnd(schedule, date) {
  if (!schedule.on) return 0;
  const day = date.getDay();
  const prev = (day + 6) % 7;
  const min = date.getHours() * 60 + date.getMinutes();
  const at = (m, plusDays) => {
    const d = new Date(date.getFullYear(), date.getMonth(), date.getDate() + plusDays, 0, 0, 0, 0);
    return d.getTime() + m * 60000;
  };
  let end = 0;
  for (const [a, b] of schedule.ranges) {
    if (a < b) {
      if (schedule.days.includes(day) && min >= a && min < b) end = Math.max(end, at(b, 0));
    } else {
      // over midnight: starts on a listed day, ends the next morning
      if (schedule.days.includes(day) && min >= a) end = Math.max(end, at(b, 1));
      if (schedule.days.includes(prev) && min < b) end = Math.max(end, at(b, 0));
    }
  }
  return end;
}

/** Focus blocking now: {active, until (ms), kind: 'pomodoro' | 'schedule' | ''}. */
export function focusState(cfg, now) {
  const pom = cfg.focus.pomodoro && cfg.focus.active && cfg.focus.until > now ? cfg.focus.until : 0;
  const sch = scheduleEnd(cfg.focus.schedule, new Date(now));
  const until = Math.max(pom, sch);
  return { active: until > now, until, kind: pom >= sch && pom ? 'pomodoro' : sch ? 'schedule' : '' };
}

/** Local day `YYYY-MM-DD`. */
export function dayKey(date) {
  const p = (n) => String(n).padStart(2, '0');
  return `${date.getFullYear()}-${p(date.getMonth() + 1)}-${p(date.getDate())}`;
}
