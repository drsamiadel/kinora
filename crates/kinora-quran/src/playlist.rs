//! Pure playlist logic: which ayah plays next (repeat ayah N times, repeat range, basmala before
//! a surah, auto-continue to the next surah, stop at the end of the surah). No I/O; unit-tested.

use crate::cache::ayah_count;

/// A playable unit: one ayah, or the basmala recited before ayah 1 (it is ayah 1:1's audio).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Item {
    /// Surah being played.
    pub surah: u16,
    /// Ayah within the surah (1 for the basmala item).
    pub ayah: u16,
    /// This is the basmala before ayah 1 (audio = 1:1 of the same reciter).
    pub basmala: bool,
}

impl Item {
    /// `(surah, ayah)` whose audio file plays for this item.
    pub fn audio_ref(&self) -> (u16, u16) {
        if self.basmala {
            (1, 1)
        } else {
            (self.surah, self.ayah)
        }
    }
}

/// Result of moving on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Play this item.
    Play(Item),
    /// The surah is over and auto-continue is on: load surah `n` and start it.
    NextSurah(u16),
    /// Nothing more to play.
    End,
}

/// Repeat choices of the `quran.repeatAyah` setting (index → times each ayah plays; 0 = forever).
pub const REPEAT_CHOICES: [u32; 6] = [1, 2, 3, 5, 10, 0];

/// Playback speeds of the `quran.speed` setting (index → factor).
pub const SPEED_CHOICES: [f32; 6] = [0.75, 0.9, 1.0, 1.1, 1.25, 1.5];

/// Does this surah get a basmala before ayah 1? (Not Al-Fatiha, where it is ayah 1, and not
/// At-Tawba, which has none.)
pub fn has_basmala(surah: u16) -> bool {
    surah != 1 && surah != 9
}

/// The play queue of one surah range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Playlist {
    /// Surah.
    pub surah: u16,
    /// First ayah of the range.
    pub from: u16,
    /// Last ayah of the range (inclusive).
    pub to: u16,
    /// Current item.
    pub cur: Item,
    /// Times each ayah plays (1 = no repeat, 0 = forever).
    pub repeat_ayah: u32,
    /// Plays of the current ayah already finished.
    pub plays_done: u32,
    /// Loop the range.
    pub repeat_range: bool,
    /// Continue with the next surah after the last ayah of this one.
    pub auto_next: bool,
    /// Recite the basmala before ayah 1.
    pub basmala: bool,
    /// Stop at the end of the range whatever the repeat / auto-continue settings (sleep timer
    /// "end of surah").
    pub stop_at_end: bool,
}

impl Playlist {
    /// Play `surah` from `from` to `to` (clamped to the surah; `to == 0` = last ayah).
    pub fn new(surah: u16, from: u16, to: u16) -> Playlist {
        let n = ayah_count(surah).max(1);
        let from = from.clamp(1, n);
        let to = if to == 0 { n } else { to.clamp(from, n) };
        let mut p = Playlist {
            surah,
            from,
            to,
            cur: Item { surah, ayah: from, basmala: false },
            repeat_ayah: 1,
            plays_done: 0,
            repeat_range: false,
            auto_next: true,
            basmala: true,
            stop_at_end: false,
        };
        p.cur = p.first_item();
        p
    }

    /// Builder: settings.
    pub fn with(mut self, repeat_ayah: u32, repeat_range: bool, auto_next: bool, basmala: bool) -> Playlist {
        self.repeat_ayah = repeat_ayah;
        self.repeat_range = repeat_range;
        self.auto_next = auto_next;
        self.basmala = basmala;
        self.cur = self.first_item_at(self.cur.ayah);
        self
    }

    fn first_item_at(&self, ayah: u16) -> Item {
        let basmala = self.basmala && ayah == 1 && has_basmala(self.surah);
        Item { surah: self.surah, ayah, basmala }
    }

    fn first_item(&self) -> Item {
        self.first_item_at(self.from)
    }

    /// Ayah count of the surah.
    pub fn count(&self) -> u16 {
        ayah_count(self.surah)
    }

    /// Is the range the whole tail of the surah (so the surah really ended)?
    fn reaches_surah_end(&self) -> bool {
        self.to >= self.count()
    }

    fn end_of_range(&mut self) -> Step {
        if self.stop_at_end {
            return Step::End;
        }
        if self.repeat_range {
            self.plays_done = 0;
            self.cur = self.first_item();
            return Step::Play(self.cur);
        }
        if self.auto_next && self.reaches_surah_end() && self.surah < 114 {
            return Step::NextSurah(self.surah + 1);
        }
        Step::End
    }

    /// The current item finished playing naturally.
    pub fn advance(&mut self) -> Step {
        if self.cur.basmala {
            self.cur = Item { surah: self.surah, ayah: self.cur.ayah, basmala: false };
            return Step::Play(self.cur);
        }
        self.plays_done += 1;
        if self.repeat_ayah == 0 || self.plays_done < self.repeat_ayah {
            return Step::Play(self.cur);
        }
        self.plays_done = 0;
        if self.cur.ayah < self.to {
            self.cur = Item { surah: self.surah, ayah: self.cur.ayah + 1, basmala: false };
            return Step::Play(self.cur);
        }
        self.end_of_range()
    }

    /// User skip forward (repeats of the current ayah are dropped).
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Step {
        self.plays_done = 0;
        if self.cur.basmala || self.cur.ayah < self.to {
            let ayah = if self.cur.basmala { self.cur.ayah } else { self.cur.ayah + 1 };
            self.cur = Item { surah: self.surah, ayah, basmala: false };
            return Step::Play(self.cur);
        }
        if self.stop_at_end {
            return Step::End;
        }
        if self.repeat_range {
            self.cur = self.first_item();
            return Step::Play(self.cur);
        }
        if self.auto_next && self.surah < 114 {
            return Step::NextSurah(self.surah + 1);
        }
        Step::End
    }

    /// User skip back: previous ayah (the basmala counts as before ayah 1); at the start of
    /// the range the current item restarts.
    pub fn prev(&mut self) -> Item {
        self.plays_done = 0;
        if !self.cur.basmala && self.cur.ayah > self.from {
            self.cur = self.first_item_at(self.cur.ayah - 1);
        } else if !self.cur.basmala && self.cur.ayah == 1 && self.basmala && has_basmala(self.surah) {
            self.cur = self.first_item_at(1);
        }
        self.cur
    }

    /// Jump to `ayah` (clamped). Outside the range the range becomes the whole surah.
    pub fn seek(&mut self, ayah: u16) -> Item {
        let n = self.count().max(1);
        let ayah = ayah.clamp(1, n);
        if ayah < self.from || ayah > self.to {
            self.from = 1;
            self.to = n;
        }
        self.plays_done = 0;
        self.cur = Item { surah: self.surah, ayah, basmala: false };
        self.cur
    }

    /// The next `n` distinct items natural playback would reach (for prefetching).
    pub fn upcoming(&self, n: usize) -> Vec<Item> {
        let mut p = self.clone();
        let mut out = Vec::new();
        let mut guard = 0;
        while out.len() < n && guard < n * 12 + 4 {
            guard += 1;
            match p.advance() {
                Step::Play(it) => {
                    if it != self.cur && !out.contains(&it) {
                        out.push(it);
                    }
                }
                _ => break,
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(p: &mut Playlist, n: usize) -> Vec<Step> {
        (0..n).map(|_| p.advance()).collect()
    }

    fn play(s: u16, a: u16) -> Step {
        Step::Play(Item { surah: s, ayah: a, basmala: false })
    }

    #[test]
    fn basmala_before_ayah_one_except_fatiha_and_tawba() {
        let p = Playlist::new(112, 1, 0);
        assert!(p.cur.basmala);
        assert_eq!(p.cur.audio_ref(), (1, 1));
        assert!(!Playlist::new(1, 1, 0).cur.basmala);
        assert!(!Playlist::new(9, 1, 0).cur.basmala);
        assert!(!Playlist::new(112, 2, 0).cur.basmala);
        assert!(!Playlist::new(112, 1, 0).with(1, false, true, false).cur.basmala);
    }

    #[test]
    fn plays_through_then_next_surah() {
        let mut p = Playlist::new(112, 1, 0);
        let steps = items(&mut p, 5);
        assert_eq!(steps, vec![play(112, 1), play(112, 2), play(112, 3), play(112, 4), Step::NextSurah(113)]);
    }

    #[test]
    fn last_surah_ends() {
        let mut p = Playlist::new(114, 6, 0);
        assert_eq!(p.advance(), Step::End);
    }

    #[test]
    fn partial_range_does_not_continue_to_next_surah() {
        let mut p = Playlist::new(2, 255, 257);
        assert_eq!(items(&mut p, 3), vec![play(2, 256), play(2, 257), Step::End]);
    }

    #[test]
    fn repeat_each_ayah() {
        let mut p = Playlist::new(1, 1, 2).with(3, false, false, true);
        let steps = items(&mut p, 6);
        assert_eq!(steps, vec![play(1, 1), play(1, 1), play(1, 2), play(1, 2), play(1, 2), Step::End]);
    }

    #[test]
    fn repeat_forever_never_moves() {
        let mut p = Playlist::new(1, 3, 0).with(0, false, true, true);
        assert!(items(&mut p, 20).iter().all(|s| *s == play(1, 3)));
        assert!(p.upcoming(2).is_empty());
    }

    #[test]
    fn repeat_range_loops_with_basmala() {
        let mut p = Playlist::new(112, 1, 2).with(1, true, true, true);
        let steps = items(&mut p, 4);
        let bas = Step::Play(Item { surah: 112, ayah: 1, basmala: true });
        assert_eq!(steps, vec![play(112, 1), play(112, 2), bas, play(112, 1)]);
    }

    #[test]
    fn stop_at_end_beats_repeat_and_auto_next() {
        let mut p = Playlist::new(1, 6, 0).with(1, true, true, true);
        p.stop_at_end = true;
        assert_eq!(items(&mut p, 2), vec![play(1, 7), Step::End]);
    }

    #[test]
    fn next_skips_repeats_and_prev_goes_back() {
        let mut p = Playlist::new(1, 1, 0).with(5, false, true, true);
        assert_eq!(p.advance(), play(1, 1));
        assert_eq!(p.next(), play(1, 2));
        assert_eq!(p.plays_done, 0);
        assert_eq!(p.prev(), Item { surah: 1, ayah: 1, basmala: false });
        assert_eq!(p.prev(), Item { surah: 1, ayah: 1, basmala: false }, "start of range restarts");
        let mut q = Playlist::new(112, 1, 0);
        assert_eq!(q.next(), play(112, 1));
        assert!(q.prev().basmala, "before ayah 1 comes the basmala");
        let mut r = Playlist::new(112, 4, 0);
        assert_eq!(r.next(), Step::NextSurah(113));
        r.auto_next = false;
        assert_eq!(r.next(), Step::End);
    }

    #[test]
    fn seek_outside_range_widens_it() {
        let mut p = Playlist::new(2, 10, 20);
        assert_eq!(p.seek(15).ayah, 15);
        assert_eq!((p.from, p.to), (10, 20));
        assert_eq!(p.seek(200).ayah, 200);
        assert_eq!((p.from, p.to), (1, 286));
        assert_eq!(p.seek(999).ayah, 286);
        assert_eq!(p.seek(0).ayah, 1);
    }

    #[test]
    fn upcoming_lists_next_two_for_prefetch() {
        let p = Playlist::new(112, 1, 0);
        let up: Vec<u16> = p.upcoming(2).iter().map(|i| i.ayah).collect();
        assert_eq!(up, vec![1, 2]);
        assert!(p.upcoming(2).iter().all(|i| !i.basmala));
        let p = Playlist::new(1, 6, 0);
        assert_eq!(p.upcoming(2).len(), 1, "stops at the surah end");
    }

    #[test]
    fn range_is_clamped() {
        let p = Playlist::new(1, 0, 99);
        assert_eq!((p.from, p.to), (1, 7));
        let p = Playlist::new(1, 5, 2);
        assert_eq!((p.from, p.to), (5, 5));
    }
}
