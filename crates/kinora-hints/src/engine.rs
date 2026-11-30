//! The pure decision logic of the hint engine: per-item cooldowns, a global hourly cap, held
//! back ("deferred") hints while the user is busy, priority order. No Windows, no settings —
//! the caller passes the current time and a [`Gate`] built from settings and system state.

use std::collections::{HashMap, VecDeque};

/// Limits of the engine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    /// Default cooldown of the same kind + item (seconds).
    pub cooldown: f64,
    /// At most this many hints per [`Limits::window`].
    pub global_max: usize,
    /// Window of the global cap (seconds).
    pub window: f64,
    /// At most this many hints wait while the user is busy.
    pub defer_max: usize,
    /// A waiting hint expires after this long (seconds).
    pub defer_ttl: f64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { cooldown: 3600.0, global_max: 6, window: 3600.0, defer_max: 4, defer_ttl: 20.0 * 60.0 }
    }
}

/// What the engine needs to know about a hint.
#[derive(Clone, Debug, PartialEq)]
pub struct Meta {
    /// Kind id.
    pub kind: String,
    /// The item it is about.
    pub item: String,
    /// Higher first.
    pub priority: i32,
    /// Cooldown of kind + item in seconds (0 = [`Limits::cooldown`]).
    pub cooldown: f64,
}

impl Meta {
    /// Cooldown key `kind|item`.
    pub fn key(&self) -> String {
        format!("{}|{}", self.kind, self.item)
    }
}

/// Settings and system state at decision time.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Gate {
    /// Master switch and the kind's own toggle are on.
    pub enabled: bool,
    /// The user chose "Don't show again" for this kind.
    pub never: bool,
    /// A game, a full-screen app, a recording or Do Not Disturb: hold the hint back.
    pub busy: bool,
}

/// The engine's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Show it now (then call [`Engine::record`]).
    Show,
    /// Turned off in Settings.
    Disabled,
    /// "Don't show again".
    Never,
    /// Shown for this item recently.
    Cooldown,
    /// Too many hints in the last hour.
    RateLimited,
    /// The user is busy: keep it for later ([`Engine::defer`]).
    Defer,
}

struct Pending<T> {
    meta: Meta,
    at: f64,
    value: T,
}

/// Cooldowns, global cap and the waiting list. `T` is the hint payload.
pub struct Engine<T> {
    limits: Limits,
    shown: VecDeque<f64>,
    last: HashMap<String, f64>,
    waiting: Vec<Pending<T>>,
}

impl<T> Default for Engine<T> {
    fn default() -> Engine<T> {
        Engine::new(Limits::default())
    }
}

impl<T> Engine<T> {
    /// An empty engine.
    pub fn new(limits: Limits) -> Engine<T> {
        Engine { limits, shown: VecDeque::new(), last: HashMap::new(), waiting: Vec::new() }
    }

    /// The limits in use.
    pub fn limits(&self) -> Limits {
        self.limits
    }

    fn cooldown_of(&self, m: &Meta) -> f64 {
        if m.cooldown > 0.0 {
            m.cooldown
        } else {
            self.limits.cooldown
        }
    }

    /// Hints shown in the last [`Limits::window`] seconds.
    pub fn shown_recently(&self, now: f64) -> usize {
        self.shown.iter().filter(|t| now - **t < self.limits.window).count()
    }

    /// Decide what to do with a hint now.
    pub fn decide(&self, m: &Meta, gate: Gate, now: f64) -> Verdict {
        if !gate.enabled {
            return Verdict::Disabled;
        }
        if gate.never {
            return Verdict::Never;
        }
        if let Some(t) = self.last.get(&m.key()) {
            if now - *t < self.cooldown_of(m) && now >= *t {
                return Verdict::Cooldown;
            }
        }
        if gate.busy {
            return Verdict::Defer;
        }
        if self.shown_recently(now) >= self.limits.global_max {
            return Verdict::RateLimited;
        }
        Verdict::Show
    }

    /// A hint was shown.
    pub fn record(&mut self, m: &Meta, now: f64) {
        self.shown.push_back(now);
        while self.shown.front().is_some_and(|t| now - *t >= self.limits.window) {
            self.shown.pop_front();
        }
        self.last.insert(m.key(), now);
        // keep the map small: drop entries far past any cooldown
        if self.last.len() > 512 {
            let keep = self.limits.cooldown.max(86_400.0);
            self.last.retain(|_, t| now - *t < keep);
        }
    }

    /// Remember when `key` (`kind|item`) was last shown (restored from disk).
    pub fn seed(&mut self, key: &str, at: f64) {
        self.last.insert(key.to_owned(), at);
    }

    /// When was `kind|item` last shown?
    pub fn last_shown(&self, key: &str) -> Option<f64> {
        self.last.get(key).copied()
    }

    /// Keep a hint until the user is free again. The same kind + item replaces the older one;
    /// when the list is full the lowest priority (then the oldest) goes.
    pub fn defer(&mut self, meta: Meta, value: T, now: f64) {
        let key = meta.key();
        self.waiting.retain(|p| p.meta.key() != key);
        self.waiting.push(Pending { meta, at: now, value });
        self.sort_waiting();
        self.waiting.truncate(self.limits.defer_max);
    }

    fn sort_waiting(&mut self) {
        // priority desc, then newest first (stable)
        self.waiting.sort_by(|a, b| b.meta.priority.cmp(&a.meta.priority).then(b.at.total_cmp(&a.at)));
    }

    /// Anything waiting?
    pub fn has_waiting(&self) -> bool {
        !self.waiting.is_empty()
    }

    /// Take the waiting hints that have not expired, highest priority first (decide again for
    /// each; [`Engine::defer`] the ones that must still wait).
    pub fn take_waiting(&mut self, now: f64) -> Vec<(Meta, T)> {
        let ttl = self.limits.defer_ttl;
        self.waiting.retain(|p| now - p.at < ttl);
        self.sort_waiting();
        self.waiting.drain(..).map(|p| (p.meta, p.value)).collect()
    }
}

/// Order of cards waiting in the notch: higher priority first, then arrival (stable).
pub fn insert_pos(queue_priorities: &[i32], p: i32) -> usize {
    queue_priorities.iter().position(|q| *q < p).unwrap_or(queue_priorities.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(kind: &str, item: &str, prio: i32) -> Meta {
        Meta { kind: kind.into(), item: item.into(), priority: prio, cooldown: 0.0 }
    }
    const ON: Gate = Gate { enabled: true, never: false, busy: false };

    #[test]
    fn settings_and_never() {
        let e: Engine<()> = Engine::default();
        assert_eq!(e.decide(&m("a", "x", 0), Gate { enabled: false, ..ON }, 0.0), Verdict::Disabled);
        assert_eq!(e.decide(&m("a", "x", 0), Gate { never: true, ..ON }, 0.0), Verdict::Never);
        assert_eq!(e.decide(&m("a", "x", 0), ON, 0.0), Verdict::Show);
    }

    #[test]
    fn same_item_once_per_hour() {
        let mut e: Engine<()> = Engine::default();
        let h = m("link.file", "https://x/a.zip", 0);
        e.record(&h, 100.0);
        assert_eq!(e.decide(&h, ON, 200.0), Verdict::Cooldown);
        assert_eq!(e.decide(&h, ON, 100.0 + 3599.0), Verdict::Cooldown);
        assert_eq!(e.decide(&h, ON, 100.0 + 3600.0), Verdict::Show);
        // another item of the same kind is fine
        assert_eq!(e.decide(&m("link.file", "https://x/b.zip", 0), ON, 200.0), Verdict::Show);
        // a clock that went backwards never blocks forever
        assert_eq!(e.decide(&h, ON, 50.0), Verdict::Show);
    }

    #[test]
    fn custom_cooldown_daily() {
        let mut e: Engine<()> = Engine::default();
        let d = Meta { cooldown: 86_400.0, ..m("disk.low", "C:", 0) };
        e.record(&d, 0.0);
        assert_eq!(e.decide(&d, ON, 7200.0), Verdict::Cooldown);
        assert_eq!(e.decide(&d, ON, 86_400.0), Verdict::Show);
        e.seed("disk.low|C:", 90_000.0);
        assert_eq!(e.decide(&d, ON, 100_000.0), Verdict::Cooldown);
        assert_eq!(e.last_shown("disk.low|C:"), Some(90_000.0));
    }

    #[test]
    fn global_cap_six_per_hour() {
        let mut e: Engine<()> = Engine::default();
        for i in 0..6 {
            let h = m("k", &i.to_string(), 0);
            assert_eq!(e.decide(&h, ON, i as f64 * 60.0), Verdict::Show);
            e.record(&h, i as f64 * 60.0);
        }
        assert_eq!(e.decide(&m("k", "7", 5), ON, 400.0), Verdict::RateLimited);
        assert_eq!(e.shown_recently(400.0), 6);
        // the first one leaves the window after an hour
        assert_eq!(e.decide(&m("k", "7", 0), ON, 3600.0), Verdict::Show);
    }

    #[test]
    fn busy_defers_but_cooldown_still_wins() {
        let mut e: Engine<u8> = Engine::default();
        let busy = Gate { busy: true, ..ON };
        let h = m("file.archive", "a.zip", 0);
        assert_eq!(e.decide(&h, busy, 0.0), Verdict::Defer);
        e.record(&h, 0.0);
        assert_eq!(e.decide(&h, busy, 10.0), Verdict::Cooldown);
    }

    #[test]
    fn waiting_list() {
        let mut e: Engine<u8> = Engine::new(Limits { defer_max: 3, defer_ttl: 100.0, ..Limits::default() });
        e.defer(m("a", "1", 0), 1, 0.0);
        e.defer(m("a", "2", 5), 2, 1.0);
        e.defer(m("a", "3", 0), 3, 2.0);
        e.defer(m("a", "1", 0), 11, 3.0); // replaces the first
        e.defer(m("a", "4", -1), 4, 4.0); // list full: the lowest priority goes
        assert!(e.has_waiting());
        let got: Vec<u8> = e.take_waiting(10.0).into_iter().map(|(_, v)| v).collect();
        assert_eq!(got, vec![2, 11, 3]);
        assert!(!e.has_waiting());
        e.defer(m("a", "5", 0), 5, 0.0);
        assert!(e.take_waiting(100.0).is_empty()); // expired
    }

    #[test]
    fn card_order() {
        assert_eq!(insert_pos(&[], 0), 0);
        assert_eq!(insert_pos(&[5, 0, 0], 0), 3);
        assert_eq!(insert_pos(&[5, 0, 0], 1), 1);
        assert_eq!(insert_pos(&[5, 0], 9), 0);
    }
}
