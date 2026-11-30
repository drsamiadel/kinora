//! The activity clock: pure state machine (no Win32) that turns focus changes, idle checks,
//! session lock/unlock and pause into closed time [`Span`]s.
//!
//! * **present** = not locked and not idle (used by eye care);
//! * **recording** = present and not paused (used by screen time).
//!
//! The owner feeds it events: [`Clock::focus`] on every foreground change, [`Clock::tick`] from
//! a timer (60 s while present, ~20 s while idle) with the seconds since the last input,
//! [`Clock::set_locked`] / [`Clock::set_paused`]. Idle ends the open span at the **last input**
//! (not at the check), and a timer that fired far too late (sleep / hibernate) never counts the
//! gap. While present, every tick checkpoints the open span up to the last input so the store
//! stays current.

/// What the user is looking at: an app id, plus the site for browsers.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    /// App id (AUMID or lower-case exe path).
    pub app: String,
    /// Site name in a browser (best effort).
    pub site: Option<String>,
}

impl Key {
    /// Key for an app without a site.
    pub fn app(app: &str) -> Key {
        Key { app: app.to_owned(), site: None }
    }
}

/// A closed stretch of time on one key, unix seconds `[start, end)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    /// What was used.
    pub key: Key,
    /// Start (unix s).
    pub start: i64,
    /// End (unix s), > start.
    pub end: i64,
}

/// See the module docs.
#[derive(Clone, Debug)]
pub struct Clock {
    focus: Option<Key>,
    open: Option<(Key, i64)>,
    paused: bool,
    locked: bool,
    idle: bool,
    last_tick: i64,
    away_since: Option<i64>,
    returned: Option<i64>,
    /// Seconds without input after which the user counts as away.
    pub idle_after: i64,
    /// Nominal tick interval while present (gap detection uses 3×).
    pub tick_secs: i64,
}

impl Clock {
    /// A clock at `now`, present and recording (nothing focused yet).
    pub fn new(now: i64, idle_after: i64, tick_secs: i64) -> Clock {
        Clock { focus: None, open: None, paused: false, locked: false, idle: false, last_tick: now, away_since: None, returned: None, idle_after, tick_secs }
    }

    /// Not locked and not idle.
    pub fn present(&self) -> bool {
        !self.locked && !self.idle
    }

    /// Present and not paused: time is being counted.
    pub fn recording(&self) -> bool {
        self.present() && !self.paused
    }

    /// Is the clock paused (screen time off)?
    pub fn paused(&self) -> bool {
        self.paused
    }

    /// Is the user idle (away from the keyboard and mouse)?
    pub fn idle(&self) -> bool {
        self.idle
    }

    /// Is the session locked?
    pub fn locked(&self) -> bool {
        self.locked
    }

    /// The focused key.
    pub fn focused(&self) -> Option<&Key> {
        self.focus.as_ref()
    }

    /// Start of the open span.
    pub fn open_since(&self) -> Option<i64> {
        self.open.as_ref().map(|(_, s)| *s)
    }

    /// When the user came back after being away (idle or locked): how long they were away (s).
    /// Taken once.
    pub fn take_returned(&mut self) -> Option<i64> {
        self.returned.take()
    }

    fn close(&mut self, at: i64, out: &mut Vec<Span>) {
        if let Some((key, start)) = self.open.take() {
            let end = at.max(start);
            if end > start {
                out.push(Span { key, start, end });
            }
        }
    }

    fn reopen(&mut self, at: i64) {
        if self.recording() && self.open.is_none() {
            if let Some(k) = self.focus.clone() {
                self.open = Some((k, at));
            }
        }
    }

    fn go_away(&mut self, at: i64) {
        if self.away_since.is_none() {
            self.away_since = Some(at);
        }
    }

    fn come_back(&mut self, at: i64) {
        if let Some(s) = self.away_since.take() {
            self.returned = Some((at - s).max(0));
        }
    }

    /// The foreground changed to `key` (`None`: nothing worth counting, e.g. the lock screen).
    pub fn focus(&mut self, now: i64, key: Option<Key>) -> Vec<Span> {
        let mut out = Vec::new();
        if self.focus == key {
            return out;
        }
        self.close(now, &mut out);
        self.focus = key;
        self.reopen(now);
        out
    }

    /// Activity seen while idle (a focus change, or input found by a check): back at `at`.
    pub fn wake(&mut self, at: i64) {
        if self.idle && !self.locked {
            self.idle = false;
            self.come_back(at);
            self.reopen(at);
        }
    }

    /// Pause / resume counting screen time.
    pub fn set_paused(&mut self, now: i64, paused: bool) -> Vec<Span> {
        let mut out = Vec::new();
        if self.paused == paused {
            return out;
        }
        self.close(now, &mut out);
        self.paused = paused;
        self.reopen(now);
        out
    }

    /// Session locked / unlocked (or switched away / back).
    pub fn set_locked(&mut self, now: i64, locked: bool) -> Vec<Span> {
        let mut out = Vec::new();
        if self.locked == locked {
            return out;
        }
        if locked {
            self.close(now, &mut out);
            self.locked = true;
            self.go_away(now);
        } else {
            self.locked = false;
            self.idle = false;
            self.last_tick = now;
            self.come_back(now);
            self.reopen(now);
        }
        out
    }

    /// Periodic check: `idle_secs` since the last keyboard / mouse input; `hold` keeps the user
    /// present without input (a game or a full-screen video is running).
    pub fn tick(&mut self, now: i64, idle_secs: i64, hold: bool) -> Vec<Span> {
        let mut out = Vec::new();
        let idle_secs = idle_secs.max(0);
        let last_input = now - idle_secs;
        let gap = now - self.last_tick;
        let prev = self.last_tick;
        self.last_tick = now;
        if self.locked {
            return out;
        }
        if gap > self.tick_secs * 3 {
            // The timer starved: the PC slept. Nothing after the previous tick is known to be use.
            let was_present = !self.idle;
            self.close(prev, &mut out);
            if was_present {
                self.go_away(prev);
            }
            if idle_secs < self.idle_after && last_input > prev {
                self.idle = true;
                self.wake(last_input);
            } else {
                self.idle = true;
            }
            return out;
        }
        if self.idle {
            if idle_secs < self.idle_after || hold {
                let at = if hold { now } else { last_input.clamp(prev, now) };
                self.wake(at);
            }
        } else if idle_secs >= self.idle_after && !hold {
            self.close(last_input, &mut out);
            self.idle = true;
            self.go_away(last_input.max(0));
        } else if let Some((k, s)) = self.open.clone() {
            // Checkpoint up to the last input: the quiet time after it is only counted once
            // input proves the user was there (so an idle stretch is never counted).
            let upto = if hold { now } else { last_input.clamp(s, now) };
            if upto > s {
                out.push(Span { key: k.clone(), start: s, end: upto });
                self.open = Some((k, upto));
            }
        }
        out
    }

    /// Close the open span now and reopen it (persist progress, e.g. before quitting).
    pub fn checkpoint(&mut self, now: i64) -> Vec<Span> {
        let mut out = Vec::new();
        self.close(now, &mut out);
        self.reopen(now);
        out
    }

    /// Close everything (module stop).
    pub fn finish(&mut self, now: i64) -> Vec<Span> {
        let mut out = Vec::new();
        self.close(now, &mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn total(spans: &[Span]) -> i64 {
        spans.iter().map(|s| s.end - s.start).sum()
    }

    #[test]
    fn focus_switches_close_spans() {
        let mut c = Clock::new(0, 180, 60);
        assert!(c.focus(0, Some(Key::app("a"))).is_empty());
        let s = c.focus(30, Some(Key::app("b")));
        assert_eq!(s, vec![Span { key: Key::app("a"), start: 0, end: 30 }]);
        assert!(c.focus(40, Some(Key::app("b"))).is_empty(), "same key: no span");
        let s = c.focus(50, Some(Key { app: "b".into(), site: Some("YouTube".into()) }));
        assert_eq!(total(&s), 20);
        let s = c.finish(55);
        assert_eq!(s[0].key.site.as_deref(), Some("YouTube"));
    }

    #[test]
    fn ticks_checkpoint() {
        let mut c = Clock::new(0, 180, 60);
        c.focus(0, Some(Key::app("a")));
        let s = c.tick(60, 5, false);
        assert_eq!(s, vec![Span { key: Key::app("a"), start: 0, end: 55 }]);
        let s = c.tick(120, 5, false);
        assert_eq!((s[0].start, s[0].end), (55, 115));
        let s = c.finish(130);
        assert_eq!((s[0].start, s[0].end), (115, 130), "nothing lost between checkpoints");
    }

    #[test]
    fn idle_splits_at_last_input_and_resumes_at_input() {
        let mut c = Clock::new(0, 180, 60);
        c.focus(0, Some(Key::app("a")));
        let mut spans = c.tick(60, 0, false);
        spans.extend(c.tick(120, 30, false)); // last input at 90, still present
        assert!(c.present());
        spans.extend(c.tick(300, 210, false)); // last input at 90: away since 90
        assert!(c.idle() && !c.present());
        assert_eq!(total(&spans), 90, "only up to the last input counts");
        spans.extend(c.tick(320, 230, false)); // still idle
        assert!(c.idle());
        spans.extend(c.tick(340, 5, false)); // input at 335
        assert!(c.present());
        assert_eq!(c.take_returned(), Some(335 - 90));
        spans.extend(c.tick(400, 0, false));
        assert_eq!(total(&spans), 90 + (400 - 335));
    }

    #[test]
    fn hold_keeps_present_without_input() {
        let mut c = Clock::new(0, 180, 60);
        c.focus(0, Some(Key::app("game")));
        let mut spans = Vec::new();
        for i in 1..=10 {
            spans.extend(c.tick(i * 60, i * 60, true));
        }
        assert!(c.present());
        assert_eq!(total(&spans), 600);
    }

    #[test]
    fn wake_on_focus_change_while_idle() {
        let mut c = Clock::new(0, 180, 60);
        c.focus(0, Some(Key::app("a")));
        c.tick(200, 200, false);
        assert!(c.idle());
        c.wake(250);
        let s = c.focus(250, Some(Key::app("b")));
        assert!(s.is_empty(), "nothing was open while idle");
        let s = c.finish(260);
        assert_eq!(s, vec![Span { key: Key::app("b"), start: 250, end: 260 }]);
    }

    #[test]
    fn lock_unlock_and_pause() {
        let mut c = Clock::new(0, 180, 60);
        c.focus(0, Some(Key::app("a")));
        let s = c.set_locked(100, true);
        assert_eq!(total(&s), 100);
        assert!(c.tick(160, 0, false).is_empty(), "no counting while locked");
        c.set_locked(700, false);
        assert_eq!(c.take_returned(), Some(600));
        let s = c.set_paused(760, true);
        assert_eq!(total(&s), 60);
        assert!(c.present() && !c.recording());
        assert!(c.tick(820, 0, false).is_empty());
        assert!(c.focus(830, Some(Key::app("b"))).is_empty());
        c.set_paused(900, false);
        let s = c.finish(960);
        assert_eq!(s, vec![Span { key: Key::app("b"), start: 900, end: 960 }]);
    }

    #[test]
    fn sleep_gap_is_not_counted() {
        let mut c = Clock::new(0, 180, 60);
        c.focus(0, Some(Key::app("a")));
        c.tick(60, 0, false);
        // Slept from ~70 to 4000; a key press woke the PC at 3990.
        let s = c.tick(4000, 10, false);
        assert_eq!(total(&s), 0, "closed at the previous tick, nothing new");
        assert!(c.present());
        let s = c.tick(4060, 0, false);
        assert_eq!((s[0].start, s[0].end), (3990, 4060));
        // Slept again and nobody is there yet.
        let s = c.tick(9000, 4900, false);
        assert_eq!(total(&s), 0);
        assert!(c.idle());
    }
}
