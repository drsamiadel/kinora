//! The rolling buffer of typed characters and trigger matching (pure logic, unit-tested).

use crate::store::Snippet;

/// Characters kept (longer than any trigger).
pub const CAPACITY: usize = 48;

/// What was typed since the last reset (focus change, click, navigation key, expansion).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Buffer {
    chars: Vec<char>,
}

impl Buffer {
    /// Add a typed character (control characters are ignored).
    pub fn push(&mut self, c: char) {
        if c.is_control() {
            return;
        }
        self.chars.push(c);
        if self.chars.len() > CAPACITY {
            let cut = self.chars.len() - CAPACITY;
            self.chars.drain(..cut);
        }
    }
    /// Backspace.
    pub fn backspace(&mut self) {
        self.chars.pop();
    }
    /// Forget everything.
    pub fn clear(&mut self) {
        self.chars.clear();
    }
    /// Nothing typed?
    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }
    /// Contents.
    pub fn chars(&self) -> &[char] {
        &self.chars
    }
    /// Contents as text.
    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }
}

/// The snippet whose trigger the buffer ends with, if any: enabled snippets only, the longest
/// trigger wins, and a trigger starting with a letter or digit must start a word (so `;` style
/// prefixes are not needed but `xbtw` does not fire `btw`).
pub fn find<'a>(buf: &[char], snippets: &'a [Snippet]) -> Option<&'a Snippet> {
    let mut best: Option<(&Snippet, usize)> = None;
    for s in snippets.iter().filter(|s| s.enabled) {
        let t: Vec<char> = s.trigger.chars().collect();
        if t.is_empty() || t.len() > buf.len() || buf[buf.len() - t.len()..] != t[..] {
            continue;
        }
        if t[0].is_alphanumeric() {
            if let Some(prev) = buf.len().checked_sub(t.len() + 1).map(|i| buf[i]) {
                if prev.is_alphanumeric() {
                    continue;
                }
            }
        }
        if best.is_none_or(|(_, n)| t.len() > n) {
            best = Some((s, t.len()));
        }
    }
    best.map(|(s, _)| s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(s: &str) -> Buffer {
        let mut b = Buffer::default();
        for c in s.chars() {
            b.push(c);
        }
        b
    }

    #[test]
    fn buffer_rolls_and_edits() {
        let mut b = typed("hello");
        b.backspace();
        assert_eq!(b.text(), "hell");
        b.push('\u{8}');
        assert_eq!(b.text(), "hell");
        let long: String = std::iter::repeat_n('x', 100).collect();
        let b = typed(&long);
        assert_eq!(b.chars().len(), CAPACITY);
        let mut b = typed("abc");
        b.clear();
        assert!(b.is_empty());
    }

    #[test]
    fn matching() {
        let s = vec![Snippet::new(";sig", "S"), Snippet::new(";si", "short"), Snippet::new("btw", "by the way"), Snippet::new(";سلام", "السلام عليكم")];
        assert_eq!(find(typed("hi ;sig").chars(), &s).unwrap().text, "S");
        assert_eq!(find(typed(";si").chars(), &s).unwrap().text, "short");
        assert!(find(typed(";s").chars(), &s).is_none());
        assert_eq!(find(typed("ok btw").chars(), &s).unwrap().text, "by the way");
        assert_eq!(find(typed("btw").chars(), &s).unwrap().text, "by the way");
        assert!(find(typed("xbtw").chars(), &s).is_none());
        assert_eq!(find(typed("مرحبا ;سلام").chars(), &s).unwrap().text, "السلام عليكم");
        let mut off = s.clone();
        off[0].enabled = false;
        assert_eq!(find(typed(";sig").chars(), &off), None);
    }

    #[test]
    fn typing_with_corrections() {
        let s = vec![Snippet::new(";addr", "A")];
        let mut b = typed(";adx");
        assert!(find(b.chars(), &s).is_none());
        b.backspace();
        b.push('d');
        b.push('r');
        assert_eq!(find(b.chars(), &s).unwrap().text, "A");
    }
}
