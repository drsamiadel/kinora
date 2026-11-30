//! The extension's settings, kept in Kinora (`browser.*` keys, Settings → Browser) and handed to
//! the extension as one JSON object (`get_config` / `wait_config`).
//!
//! The extension caches the last config (`chrome.storage.local`) and keeps working with it while
//! Kinora is closed. Kinora pushes changes through a long poll: the extension keeps a
//! `chrome.runtime.connectNative` port open and sends `wait_config {rev}`; the running Kinora
//! answers as soon as [`rev`] differs (a `browser.*` setting or the focus state changed) or after
//! [`crate::message::WAIT_MAX_SECS`].
//!
//! Config JSON (`schema` 1; unknown fields are ignored by the extension, new fields are additive):
//!
//! ```json
//! {
//!   "schema": 1,
//!   "downloads":   { "to_kinora": false, "min_mb": 2 },
//!   "screenshots": { "open_editor": false },
//!   "youtube":     { "audio_only": false, "hide_shorts": false, "hide_recommendations": false,
//!                    "no_autoplay": false, "hide_comments": false },
//!   "feeds":       { "instagram_reels": false, "instagram_feed": false, "facebook_reels": false,
//!                    "facebook_feed": false, "tiktok_block": false, "x_following": false,
//!                    "hide_counts": false },
//!   "scroll_brake": { "on": false, "screens": 20 },
//!   "pause":       { "on": false, "seconds": 5 },
//!   "distracting": ["youtube.com", "instagram.com", …],
//!   "grayscale":   false,
//!   "limits":      { "on": false, "sites": { "youtube.com": 60 } },
//!   "focus":       { "pomodoro": false, "active": false, "until": 0,
//!                    "schedule": { "on": false, "days": [1,2,3,4,5], "ranges": [[540, 1020]] } }
//! }
//! ```
//!
//! `focus.active` / `focus.until` (unix ms) describe Kinora's running Pomodoro focus phase
//! (reported by the notch timer with the [`FOCUS_EVENT`] shell event); the extension blocks the
//! distracting sites while `pomodoro && active && until > now`, or while the schedule is on and
//! the local time is inside one of `ranges` (minutes of the day; `[1320, 360]` wraps midnight)
//! on one of `days` (0 = Sunday, like `Date.getDay()`).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use serde_json::{json, Value};

use kinora_shell_core::settings::{self, value_bool, value_int, value_num, value_str};

/// Config schema version.
pub const SCHEMA: u64 = 1;
/// Shell event of the notch timer: payload = unix ms when the running Pomodoro focus phase ends,
/// `""` when no focus phase runs (paused, break, stopped).
pub const FOCUS_EVENT: &str = "focus.state";

/// Settings keys (all off / default unless the user changes them in Settings → Browser).
pub mod keys {
    /// Send downloads to Kinora.
    pub const TO_KINORA: &str = "browser.toKinora";
    /// … only files larger than (MB).
    pub const TO_KINORA_MIN_MB: &str = "browser.toKinoraMinMB";
    /// Open screenshots in Kinora's editor.
    pub const SHOT_EDITOR: &str = "browser.shotEditor";
    /// Audio only on YouTube.
    pub const AUDIO_ONLY: &str = "browser.audioOnly";
    /// Hide YouTube Shorts.
    pub const YT_SHORTS: &str = "browser.yt.hideShorts";
    /// Hide YouTube recommendations.
    pub const YT_RECS: &str = "browser.yt.hideRecs";
    /// YouTube autoplay off.
    pub const YT_AUTOPLAY: &str = "browser.yt.noAutoplay";
    /// Hide YouTube comments.
    pub const YT_COMMENTS: &str = "browser.yt.hideComments";
    /// Hide Instagram Reels and Explore.
    pub const IG_REELS: &str = "browser.ig.hideReels";
    /// Hide the Instagram home feed.
    pub const IG_FEED: &str = "browser.ig.hideFeed";
    /// Hide Facebook Reels and Watch.
    pub const FB_REELS: &str = "browser.fb.hideReels";
    /// Hide the Facebook home feed.
    pub const FB_FEED: &str = "browser.fb.hideFeed";
    /// Block TikTok.
    pub const TIKTOK: &str = "browser.tiktok.block";
    /// X: Following instead of "For you".
    pub const X_FOLLOWING: &str = "browser.x.following";
    /// Hide like / view counts (YouTube, Instagram).
    pub const HIDE_COUNTS: &str = "browser.hideCounts";
    /// Infinite scroll brake.
    pub const SCROLL_BRAKE: &str = "browser.scrollBrake";
    /// … after this many screens.
    pub const SCROLL_SCREENS: &str = "browser.scrollBrake.screens";
    /// Mindful pause on distracting sites.
    pub const PAUSE: &str = "browser.pause";
    /// … seconds.
    pub const PAUSE_SECONDS: &str = "browser.pause.seconds";
    /// Distracting sites (comma separated).
    pub const SITES: &str = "browser.sites";
    /// Grayscale on distracting sites.
    pub const GRAYSCALE: &str = "browser.grayscale";
    /// Daily time limits.
    pub const LIMITS: &str = "browser.limits";
    /// … `site=minutes, …`.
    pub const LIMIT_LIST: &str = "browser.limits.list";
    /// Block distracting sites during Kinora's Pomodoro focus.
    pub const FOCUS_POMODORO: &str = "browser.focus.pomodoro";
    /// Block distracting sites on a schedule.
    pub const FOCUS_SCHEDULE: &str = "browser.focus.schedule";
    /// … hours `09:00-12:00, 14:00-17:00`.
    pub const FOCUS_HOURS: &str = "browser.focus.hours";
    /// … days (index into [`super::DAY_CHOICES`]).
    pub const FOCUS_DAYS: &str = "browser.focus.days";
}

/// Default distracting sites.
pub const DEFAULT_SITES: &str = "youtube.com, instagram.com, facebook.com, tiktok.com, x.com, reddit.com";
/// Default daily limits.
pub const DEFAULT_LIMITS: &str = "youtube.com=60, instagram.com=30";
/// Default focus hours.
pub const DEFAULT_HOURS: &str = "09:00-17:00";
/// Choices of [`keys::FOCUS_DAYS`] (English labels).
pub const DAY_CHOICES: [&str; 3] = ["Every day", "Monday to Friday", "Sunday to Thursday"];
/// Most sites in a list.
pub const MAX_SITES: usize = 100;

/// `Date.getDay()` numbers of a [`DAY_CHOICES`] index.
pub fn days_of(choice: i32) -> Vec<u8> {
    match choice {
        1 => vec![1, 2, 3, 4, 5],
        2 => vec![0, 1, 2, 3, 4],
        _ => vec![0, 1, 2, 3, 4, 5, 6],
    }
}

/// Normalize one site entry: `https://www.YouTube.com/feed` → `youtube.com`. `None` when it is
/// not a host name.
pub fn site_of(entry: &str) -> Option<String> {
    let mut s = entry.trim().to_ascii_lowercase();
    if let Some(i) = s.find("://") {
        s = s[i + 3..].to_owned();
    }
    let s = s.split(['/', '?', '#']).next().unwrap_or("");
    let s = s.rsplit('@').next().unwrap_or("");
    let s = s.split(':').next().unwrap_or("");
    let s = s.strip_prefix("www.").unwrap_or(s).trim_end_matches('.');
    crate::message::valid_host(s).then(|| s.to_owned())
}

/// Comma / space / newline separated sites, normalized, without duplicates (at most [`MAX_SITES`]).
pub fn parse_sites(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in text.split([',', ';', ' ', '\n', '\r', '\t']) {
        if let Some(s) = site_of(part) {
            if !out.contains(&s) && out.len() < MAX_SITES {
                out.push(s);
            }
        }
    }
    out
}

/// `youtube.com=60, tiktok.com: 15, instagram.com 30` → `[(site, minutes)]` (1–1440 minutes;
/// a later entry for the same site wins).
pub fn parse_limits(text: &str) -> Vec<(String, u32)> {
    let mut out: Vec<(String, u32)> = Vec::new();
    for part in text.split([',', ';', '\n']) {
        let part = part.trim();
        let Some(cut) = part.rfind(['=', ':', ' ']) else { continue };
        let (site, mins) = (part[..cut].trim(), part[cut + 1..].trim());
        let (Some(site), Ok(m)) = (site_of(site), mins.trim_end_matches("min").trim().parse::<u32>()) else { continue };
        if !(1..=1440).contains(&m) {
            continue;
        }
        out.retain(|(s, _)| *s != site);
        if out.len() < MAX_SITES {
            out.push((site, m));
        }
    }
    out
}

fn minute_of(t: &str) -> Option<u32> {
    let t = t.trim();
    let (h, m) = match t.split_once(':') {
        Some((h, m)) => (h.trim().parse::<u32>().ok()?, m.trim().parse::<u32>().ok()?),
        None => (t.parse::<u32>().ok()?, 0),
    };
    (h <= 24 && m < 60 && h * 60 + m <= 1440).then_some(h * 60 + m)
}

/// `09:00-12:00, 14:00-17:00` (also `9-17`, `22:00-06:00` over midnight) → minute ranges
/// `[from, to)`; empty ranges are dropped.
pub fn parse_hours(text: &str) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    for part in text.split([',', ';', '\n']) {
        let Some((a, b)) = part.split_once(['-', '–']) else { continue };
        if let (Some(a), Some(b)) = (minute_of(a), minute_of(b)) {
            if a != b && out.len() < 12 {
                out.push((a, b));
            }
        }
    }
    out
}

/// Settings accessor over a snapshot (so [`build`] is a pure function).
struct S<'a>(&'a BTreeMap<String, Value>);

impl S<'_> {
    fn b(&self, k: &str) -> bool {
        self.0.get(k).and_then(value_bool).unwrap_or(false)
    }
    fn n(&self, k: &str, def: f64, min: f64, max: f64) -> f64 {
        self.0.get(k).and_then(value_num).filter(|v| v.is_finite()).unwrap_or(def).clamp(min, max).round()
    }
    fn s(&self, k: &str, def: &str) -> String {
        self.0.get(k).and_then(value_str).unwrap_or_else(|| def.to_owned())
    }
    fn i(&self, k: &str) -> i32 {
        self.0.get(k).and_then(value_int).unwrap_or(0)
    }
}

/// The config JSON from a settings snapshot, the focus end (unix ms, 0 = none) and now (unix ms).
pub fn build(values: &BTreeMap<String, Value>, focus_until_ms: i64, now_ms: i64) -> Value {
    use keys::*;
    let s = S(values);
    let limits: serde_json::Map<String, Value> = parse_limits(&s.s(LIMIT_LIST, DEFAULT_LIMITS)).into_iter().map(|(k, m)| (k, Value::from(m))).collect();
    let active = focus_until_ms > now_ms;
    json!({
        "schema": SCHEMA,
        "downloads": { "to_kinora": s.b(TO_KINORA), "min_mb": s.n(TO_KINORA_MIN_MB, 2.0, 0.0, 10000.0) as u64 },
        "screenshots": { "open_editor": s.b(SHOT_EDITOR) },
        "youtube": {
            "audio_only": s.b(AUDIO_ONLY),
            "hide_shorts": s.b(YT_SHORTS),
            "hide_recommendations": s.b(YT_RECS),
            "no_autoplay": s.b(YT_AUTOPLAY),
            "hide_comments": s.b(YT_COMMENTS),
        },
        "feeds": {
            "instagram_reels": s.b(IG_REELS),
            "instagram_feed": s.b(IG_FEED),
            "facebook_reels": s.b(FB_REELS),
            "facebook_feed": s.b(FB_FEED),
            "tiktok_block": s.b(TIKTOK),
            "x_following": s.b(X_FOLLOWING),
            "hide_counts": s.b(HIDE_COUNTS),
        },
        "scroll_brake": { "on": s.b(SCROLL_BRAKE), "screens": s.n(SCROLL_SCREENS, 20.0, 5.0, 100.0) as u64 },
        "pause": { "on": s.b(PAUSE), "seconds": s.n(PAUSE_SECONDS, 5.0, 3.0, 30.0) as u64 },
        "distracting": parse_sites(&s.s(SITES, DEFAULT_SITES)),
        "grayscale": s.b(GRAYSCALE),
        "limits": { "on": s.b(LIMITS), "sites": limits },
        "focus": {
            "pomodoro": s.b(FOCUS_POMODORO),
            "active": active,
            "until": if active { focus_until_ms } else { 0 },
            "schedule": {
                "on": s.b(FOCUS_SCHEDULE),
                "days": days_of(s.i(FOCUS_DAYS)),
                "ranges": parse_hours(&s.s(FOCUS_HOURS, DEFAULT_HOURS)).into_iter().map(|(a, b)| json!([a, b])).collect::<Vec<_>>(),
            },
        },
    })
}

// ---- live state -------------------------------------------------------------------------------

static FOCUS_UNTIL: AtomicI64 = AtomicI64::new(0);
static REV: Mutex<u64> = Mutex::new(0);
static REV_CV: Condvar = Condvar::new();

/// Unix time in milliseconds.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Current revision. Starts at the time Kinora started (ms), so an extension holding a revision
/// from an earlier run always sees a change.
pub fn rev() -> u64 {
    let mut r = REV.lock();
    if *r == 0 {
        *r = now_ms().max(1) as u64;
    }
    *r
}

/// Something in the config changed: wake every `wait_config`.
pub fn bump() {
    let mut r = REV.lock();
    *r = (*r).max(now_ms().max(1) as u64) + 1;
    REV_CV.notify_all();
}

/// The notch timer's focus phase ends at `until_ms` (0 = no focus phase).
pub fn set_focus(until_ms: i64) {
    let new = until_ms.max(0);
    let old = FOCUS_UNTIL.swap(new, Ordering::SeqCst);
    // Small clock jitter (< 2 s) is not a change.
    if (old == 0) != (new == 0) || (old - new).abs() > 2000 {
        bump();
    }
}

/// End of the running focus phase (unix ms), 0 when none.
pub fn focus_until() -> i64 {
    FOCUS_UNTIL.load(Ordering::SeqCst)
}

/// Parse the [`FOCUS_EVENT`] payload.
pub fn focus_payload(p: &str) -> i64 {
    p.trim().parse::<i64>().ok().filter(|v| *v > 0).unwrap_or(0)
}

/// The effective config now.
pub fn effective() -> Value {
    build(&settings::snapshot(), focus_until(), now_ms())
}

/// Block until the revision differs from `since` (or `limit` passes). Returns the revision.
/// A change is followed by a short quiet time so a burst (typing a site list) is one answer.
pub fn wait_change(since: u64, limit: Duration) -> u64 {
    let end = Instant::now() + limit;
    {
        let mut r = REV.lock();
        if *r == 0 {
            *r = now_ms().max(1) as u64;
        }
        while *r == since {
            if REV_CV.wait_until(&mut r, end).timed_out() {
                return *r;
            }
        }
    }
    std::thread::sleep(Duration::from_millis(300).min(end.saturating_duration_since(Instant::now())));
    rev()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    #[test]
    fn defaults_are_off() {
        let c = build(&BTreeMap::new(), 0, 1000);
        assert_eq!(c["schema"], 1);
        for group in ["youtube", "feeds"] {
            for (k, v) in c[group].as_object().unwrap() {
                assert_eq!(v, false, "{group}.{k} is off by default");
            }
        }
        for k in ["scroll_brake", "pause", "limits"] {
            assert_eq!(c[k]["on"], false, "{k}");
        }
        assert_eq!(c["downloads"], json!({"to_kinora": false, "min_mb": 2}));
        assert_eq!(c["screenshots"]["open_editor"], false);
        assert_eq!(c["grayscale"], false);
        assert_eq!(c["focus"]["pomodoro"], false);
        assert_eq!(c["focus"]["active"], false);
        assert_eq!(c["focus"]["schedule"]["on"], false);
        assert_eq!(c["distracting"], json!(["youtube.com", "instagram.com", "facebook.com", "tiktok.com", "x.com", "reddit.com"]));
        assert_eq!(c["limits"]["sites"], json!({"youtube.com": 60, "instagram.com": 30}));
        assert_eq!(c["scroll_brake"]["screens"], 20);
        assert_eq!(c["pause"]["seconds"], 5);
        assert_eq!(c["focus"]["schedule"]["ranges"], json!([[540, 1020]]));
        assert_eq!(c["focus"]["schedule"]["days"], json!([0, 1, 2, 3, 4, 5, 6]));
    }

    #[test]
    fn shape_follows_settings() {
        use keys::*;
        let c = build(
            &snap(&[
                (TO_KINORA, json!(true)),
                (TO_KINORA_MIN_MB, json!(99999)),
                (AUDIO_ONLY, json!("1")),
                (YT_SHORTS, json!(true)),
                (TIKTOK, json!(1)),
                (SCROLL_SCREENS, json!(2)),
                (PAUSE_SECONDS, json!(12.4)),
                (SITES, json!("https://www.Reddit.com/r/all, twitch.tv twitch.tv, not a site!, ")),
                (LIMIT_LIST, json!("reddit.com=15, youtube.com: 0, twitch.tv 45, x.com=abc")),
                (FOCUS_POMODORO, json!(true)),
                (FOCUS_SCHEDULE, json!(true)),
                (FOCUS_DAYS, json!(2)),
                (FOCUS_HOURS, json!("9-12, 22:00-06:30, 10:00-10:00")),
            ]),
            5000,
            1000,
        );
        assert_eq!(c["downloads"], json!({"to_kinora": true, "min_mb": 10000}));
        assert_eq!(c["youtube"]["audio_only"], true);
        assert_eq!(c["youtube"]["hide_shorts"], true);
        assert_eq!(c["youtube"]["hide_comments"], false);
        assert_eq!(c["feeds"]["tiktok_block"], true);
        assert_eq!(c["scroll_brake"]["screens"], 5, "clamped");
        assert_eq!(c["pause"]["seconds"], 12);
        assert_eq!(c["distracting"], json!(["reddit.com", "twitch.tv"]));
        assert_eq!(c["limits"]["sites"], json!({"reddit.com": 15, "twitch.tv": 45}));
        assert_eq!(c["focus"], json!({"pomodoro": true, "active": true, "until": 5000, "schedule": {"on": true, "days": [0, 1, 2, 3, 4], "ranges": [[540, 720], [1320, 390]]}}));
        // a focus phase that already ended is not active
        let c = build(&BTreeMap::new(), 500, 1000);
        assert_eq!((c["focus"]["active"].clone(), c["focus"]["until"].clone()), (json!(false), json!(0)));
    }

    #[test]
    fn parsers() {
        assert_eq!(site_of(" HTTPS://user@www.YouTube.com:443/watch?v=1 ").as_deref(), Some("youtube.com"));
        assert_eq!(site_of("m.youtube.com").as_deref(), Some("m.youtube.com"));
        assert_eq!(site_of("localhost"), None);
        assert_eq!(site_of("javascript:alert(1)"), None);
        assert_eq!(parse_sites(&"a.com,".repeat(5)), vec!["a.com"]);
        assert_eq!(parse_sites(&(0..200).map(|i| format!("s{i}.com")).collect::<Vec<_>>().join(",")).len(), MAX_SITES);
        assert_eq!(parse_limits("youtube.com=60, youtube.com=20, tiktok.com 15min"), vec![("youtube.com".into(), 20), ("tiktok.com".into(), 15)]);
        assert_eq!(parse_limits("a.com=2000, =5, b.com="), vec![]);
        assert_eq!(parse_hours("09:00-17:00"), vec![(540, 1020)]);
        assert_eq!(parse_hours("8:30 – 24:00, 25:00-26:00, 7:61-8:00, nonsense"), vec![(510, 1440)]);
        assert_eq!(days_of(1), vec![1, 2, 3, 4, 5]);
        assert_eq!(days_of(9), days_of(0));
        assert_eq!(focus_payload("1764300000123"), 1764300000123);
        assert_eq!(focus_payload(""), 0);
        assert_eq!(focus_payload("-5"), 0);
    }

    #[test]
    fn revision_wakes_waiters() {
        let r0 = rev();
        assert!(r0 > 0);
        // nothing changes: the wait times out with the same revision
        assert_eq!(wait_change(r0, Duration::from_millis(30)), r0);
        let t = std::thread::spawn(move || wait_change(r0, Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(50));
        bump();
        let r1 = t.join().unwrap();
        assert!(r1 > r0);
        // an old revision answers at once
        let t0 = Instant::now();
        assert_eq!(wait_change(r0, Duration::from_secs(10)), rev());
        assert!(t0.elapsed() < Duration::from_secs(2));
        // focus changes bump the revision once
        let r2 = rev();
        set_focus(now_ms() + 60_000);
        assert!(rev() > r2);
        let r3 = rev();
        set_focus(focus_until());
        assert_eq!(rev(), r3, "same focus end: no change");
        set_focus(0);
    }
}
