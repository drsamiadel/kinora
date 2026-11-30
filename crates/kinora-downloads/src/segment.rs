//! Byte ranges of a multi-connection download and how they are shared between connections.
//!
//! A download of `size` bytes is cut into [`Segment`]s `[start, end)`; each has a write
//! position `pos` (`start <= pos <= end`). One connection works on one segment at a time.
//! When a connection finishes early it takes an unowned unfinished segment, or splits the
//! busy segment with the most bytes left in half ([`next_work`]): the owner of that segment
//! stops at the new `end`, the free connection starts at the split point. Split points keep at
//! least `min_piece` bytes on both sides, so a chunk that a connection is writing (≤ `CHUNK`
//! bytes, always much smaller than `min_piece`) never crosses a split point.

use serde::{Deserialize, Serialize};

/// Smallest piece worth its own connection (1 MiB).
pub const MIN_PIECE: u64 = 1 << 20;
/// Split points are rounded down to this alignment (64 KiB).
pub const ALIGN: u64 = 64 * 1024;

/// One byte range `[start, end)` and how far it is written (`pos`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    /// First byte.
    pub start: u64,
    /// One past the last byte.
    pub end: u64,
    /// Next byte to write (`start..=end`).
    pub pos: u64,
}

impl Segment {
    /// A new, empty segment.
    pub fn new(start: u64, end: u64) -> Segment {
        Segment { start, end, pos: start }
    }
    /// Bytes in the range.
    pub fn len(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }
    /// Is the range empty?
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Bytes already written.
    pub fn done(&self) -> u64 {
        self.pos.min(self.end).saturating_sub(self.start)
    }
    /// Bytes still to download.
    pub fn remaining(&self) -> u64 {
        self.end.saturating_sub(self.pos)
    }
    /// Everything written?
    pub fn is_complete(&self) -> bool {
        self.pos >= self.end
    }
}

/// Cut `size` bytes into at most `connections` (1–16) equal segments of at least `min_piece`
/// bytes each (one segment for small files). Empty for `size == 0`.
pub fn plan(size: u64, connections: usize, min_piece: u64) -> Vec<Segment> {
    if size == 0 {
        return Vec::new();
    }
    let by_size = (size / min_piece.max(1)).max(1);
    let n = (connections.clamp(1, 16) as u64).min(by_size);
    (0..n)
        .map(|i| {
            let a = (size as u128 * i as u128 / n as u128) as u64;
            let b = (size as u128 * (i + 1) as u128 / n as u128) as u64;
            Segment::new(a, b)
        })
        .collect()
}

/// Bytes written over all segments.
pub fn downloaded(segs: &[Segment]) -> u64 {
    segs.iter().map(Segment::done).sum()
}

/// Are all segments complete (and is there at least one)?
pub fn all_complete(segs: &[Segment]) -> bool {
    !segs.is_empty() && segs.iter().all(Segment::is_complete)
}

/// Do the segments cover `[0, size)` exactly, without gaps or overlaps?
pub fn covers(segs: &[Segment], size: u64) -> bool {
    let mut v: Vec<&Segment> = segs.iter().collect();
    v.sort_by_key(|s| s.start);
    let mut at = 0;
    for s in v {
        if s.start != at || s.end < s.start || s.pos < s.start || s.pos > s.end {
            return false;
        }
        at = s.end;
    }
    at == size
}

/// Where to split `seg` (between `pos` and `end`), keeping ≥ `min_piece` bytes on both sides.
pub fn split_point(seg: &Segment, min_piece: u64) -> Option<u64> {
    let min_piece = min_piece.max(1);
    let rem = seg.remaining();
    if rem < 2 * min_piece {
        return None;
    }
    let mid = seg.pos + rem / 2;
    let aligned = mid / ALIGN * ALIGN;
    let at = if aligned >= seg.pos + min_piece { aligned } else { mid };
    (at >= seg.pos + min_piece && seg.end >= at + min_piece).then_some(at)
}

/// What a free connection should do next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Work {
    /// Take this unowned unfinished segment.
    Take(usize),
    /// Split the busy segment `from` at byte `at` and take the upper half.
    Split {
        /// Segment to shorten.
        from: usize,
        /// New end of `from` = start of the new segment.
        at: u64,
    },
}

/// Next work for a free connection: the unowned unfinished segment that starts first, else a
/// split of the busy segment with the most bytes left. `busy[i]` = segment `i` has an owner.
pub fn next_work(segs: &[Segment], busy: &[bool], min_piece: u64) -> Option<Work> {
    let free = segs.iter().enumerate().filter(|(i, s)| !s.is_complete() && !busy.get(*i).copied().unwrap_or(false)).min_by_key(|(_, s)| s.start);
    if let Some((i, _)) = free {
        return Some(Work::Take(i));
    }
    let (from, seg) = segs.iter().enumerate().filter(|(i, s)| busy.get(*i).copied().unwrap_or(false) && !s.is_complete()).max_by_key(|(_, s)| s.remaining())?;
    split_point(seg, min_piece).map(|at| Work::Split { from, at })
}

/// Apply a [`Work::Split`]: shorten `from` to `at`, append `[at, old end)`; returns its index.
pub fn apply_split(segs: &mut Vec<Segment>, from: usize, at: u64) -> usize {
    let end = segs[from].end;
    segs[from].end = at;
    segs.push(Segment::new(at, end));
    segs.len() - 1
}

/// First byte not yet written (lowest `pos` of an unfinished segment), `None` when complete.
pub fn first_missing(segs: &[Segment]) -> Option<u64> {
    segs.iter().filter(|s| !s.is_complete()).min_by_key(|s| s.start).map(|s| s.pos)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_splits_evenly_and_covers() {
        let s = plan(10_000_000, 8, MIN_PIECE);
        assert_eq!(s.len(), 8);
        assert!(covers(&s, 10_000_000));
        let lens: Vec<u64> = s.iter().map(Segment::len).collect();
        assert!(lens.iter().max().unwrap() - lens.iter().min().unwrap() <= 1);
        // small files get fewer segments
        assert_eq!(plan(3 * MIN_PIECE + 5, 8, MIN_PIECE).len(), 3);
        assert_eq!(plan(100, 8, MIN_PIECE).len(), 1);
        assert_eq!(plan(100, 8, MIN_PIECE)[0], Segment::new(0, 100));
        assert!(plan(0, 8, MIN_PIECE).is_empty());
        // connections clamped to 1..=16
        assert_eq!(plan(u64::MAX / 2, 99, MIN_PIECE).len(), 16);
        assert_eq!(plan(50 * MIN_PIECE, 0, MIN_PIECE).len(), 1);
        // huge sizes do not overflow
        assert!(covers(&plan(u64::MAX - 7, 16, MIN_PIECE), u64::MAX - 7));
    }

    #[test]
    fn progress_math() {
        let mut s = Segment::new(100, 200);
        assert_eq!((s.done(), s.remaining(), s.is_complete()), (0, 100, false));
        s.pos = 150;
        assert_eq!((s.done(), s.remaining()), (50, 50));
        s.pos = 200;
        assert!(s.is_complete());
        let segs = vec![Segment { start: 0, end: 100, pos: 100 }, Segment { start: 100, end: 200, pos: 130 }];
        assert_eq!(downloaded(&segs), 130);
        assert_eq!(first_missing(&segs), Some(130));
        assert!(!all_complete(&segs));
        assert!(!all_complete(&[]));
    }

    #[test]
    fn split_keeps_min_piece_on_both_sides() {
        let s = Segment { start: 0, end: 10 * MIN_PIECE, pos: MIN_PIECE };
        let at = split_point(&s, MIN_PIECE).unwrap();
        assert!(at >= s.pos + MIN_PIECE && s.end - at >= MIN_PIECE);
        assert_eq!(at % ALIGN, 0);
        // too little left
        let s = Segment { start: 0, end: 3 * MIN_PIECE, pos: MIN_PIECE + 1 };
        assert_eq!(split_point(&s, MIN_PIECE), None);
        // tiny pieces (tests) still work without alignment
        let s = Segment::new(0, 1000);
        let at = split_point(&s, 100).unwrap();
        assert!(at >= 100 && 1000 - at >= 100);
    }

    #[test]
    fn next_work_prefers_free_segments_then_splits_largest() {
        let mut segs = plan(8 * MIN_PIECE, 4, MIN_PIECE);
        let mut busy = vec![true, false, true, true];
        assert_eq!(next_work(&segs, &busy, MIN_PIECE), Some(Work::Take(1)));
        busy[1] = true;
        segs[0].pos = segs[0].end; // finished
        busy[0] = false;
        segs[2].pos += MIN_PIECE / 2; // less left than 1 and 3
        match next_work(&segs, &busy, MIN_PIECE) {
            Some(Work::Split { from, at }) => {
                assert!(from == 1 || from == 3);
                let old_end = segs[from].end;
                let j = apply_split(&mut segs, from, at);
                busy.push(true);
                assert_eq!(segs[from].end, at);
                assert_eq!(segs[j], Segment::new(at, old_end));
                assert!(covers(&segs, 8 * MIN_PIECE));
            }
            w => panic!("expected a split, got {w:?}"),
        }
        // nothing left to split
        let segs = vec![Segment { start: 0, end: MIN_PIECE, pos: 10 }];
        assert_eq!(next_work(&segs, &[true], MIN_PIECE), None);
        assert_eq!(next_work(&segs, &[false], MIN_PIECE), Some(Work::Take(0)));
    }

    #[test]
    fn covers_detects_gaps_and_overlaps() {
        assert!(covers(&[Segment::new(0, 5), Segment::new(5, 9)], 9));
        assert!(!covers(&[Segment::new(0, 5), Segment::new(6, 9)], 9));
        assert!(!covers(&[Segment::new(0, 6), Segment::new(5, 9)], 9));
        assert!(!covers(&[Segment::new(0, 5)], 9));
    }
}
