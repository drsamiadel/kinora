//! Fuzzy matching for quick search (port of `launcher::match` / `normalise`).

use crate::text::{lower_char, lower_chars};

fn is_sep(c: char) -> bool {
    matches!(c, ' ' | '-' | '_' | '.' | '(' | ')' | '/' | '\\' | ':')
}

/// Lower-cased first letters of words, plus camel-case humps: `"Visual Studio Code"` → `"vsc"`,
/// `"OneDrive"` → `"od"`.
pub fn initials(text: &str) -> String {
    let t: Vec<char> = text.chars().collect();
    let mut r = String::new();
    let mut start = true;
    for (i, &c) in t.iter().enumerate() {
        if is_sep(c) {
            start = true;
            continue;
        }
        let camel = i > 0 && c.is_uppercase() && t[i - 1].is_lowercase();
        if start || camel {
            r.push(lower_char(c));
        }
        start = false;
    }
    r
}

/// Arabic-Indic / Persian digits → ASCII, Arabic decimal separator → `.`, Arabic percent →
/// `%`, no-break space → space; trims spaces and tabs.
pub fn normalise(s: &str) -> String {
    let out: String = s
        .chars()
        .map(|c| match c {
            '\u{0660}'..='\u{0669}' => char::from(b'0' + (c as u32 - 0x0660) as u8),
            '\u{06F0}'..='\u{06F9}' => char::from(b'0' + (c as u32 - 0x06F0) as u8),
            '\u{066B}' => '.',
            '\u{066A}' => '%',
            '\u{00A0}' => ' ',
            _ => c,
        })
        .collect();
    out.trim_matches([' ', '\t']).to_owned()
}

fn starts_at(t: &[char], i: usize, q: &[char]) -> bool {
    i + q.len() <= t.len() && t[i..i + q.len()] == *q
}

fn find_from(t: &[char], q: &[char], from: usize) -> Option<usize> {
    if q.is_empty() {
        return Some(from);
    }
    (from..t.len().saturating_sub(q.len() - 1)).find(|&i| starts_at(t, i, q))
}

/// Fuzzy score of `query` against `text`: exact 100, prefix ~90, word start ~76, initials 72,
/// substring ~56, subsequence 18..48; `< 0` means no match. Empty query scores 0.
pub fn score(query: &str, text: &str) -> f64 {
    if query.is_empty() {
        return 0.0;
    }
    if text.is_empty() {
        return -1.0;
    }
    let q = lower_chars(query);
    let t = lower_chars(text);
    if t == q {
        return 100.0;
    }
    if starts_at(&t, 0, &q) {
        return 90.0 - (10.0f64).min((t.len() - q.len()) as f64 * 0.2);
    }
    for i in 1..t.len() {
        if is_sep(t[i - 1]) && !is_sep(t[i]) && starts_at(&t, i, &q) {
            return 76.0 - (6.0f64).min(i as f64 * 0.1);
        }
    }
    if q.len() >= 2 {
        let ini: Vec<char> = initials(text).chars().collect();
        if starts_at(&ini, 0, &q) {
            return 72.0;
        }
    }
    if let Some(pos) = find_from(&t, &q, 0) {
        return 56.0 - (10.0f64).min(pos as f64 * 0.5);
    }
    // Subsequence with bonuses for runs and word starts.
    let mut sc = 0.0;
    let (mut ti, mut run) = (0usize, 0usize);
    for &c in &q {
        if c == ' ' {
            continue;
        }
        let Some(f) = (ti..t.len()).find(|&i| t[i] == c) else { return -1.0 };
        let ws = f == 0 || is_sep(t[f - 1]);
        run = if f == ti && ti > 0 { run + 1 } else { 0 };
        sc += 1.0 + if ws { 2.0 } else { 0.0 } + run as f64 * 1.5 - (2.0f64).min((f - ti) as f64 * 0.15);
        ti = f + 1;
    }
    let norm = sc / (q.len() as f64 * 4.5);
    if norm < 0.25 {
        return -1.0;
    }
    18.0 + 30.0 * norm.min(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_of_match_kinds() {
        assert_eq!(score("notepad", "Notepad"), 100.0);
        let prefix = score("note", "Notepad");
        let word = score("studio", "Visual Studio Code");
        let ini = score("vsc", "Visual Studio Code");
        let sub = score("pad", "Notepad");
        let seq = score("ntpd", "Notepad");
        assert!(prefix > word && word > ini && ini > sub && sub > seq && seq > 0.0, "{prefix} {word} {ini} {sub} {seq}");
        assert!(score("xyz", "Notepad") < 0.0);
        assert!(score("zz", "") < 0.0);
        assert_eq!(score("", "anything"), 0.0);
    }

    #[test]
    fn initials_and_camel() {
        assert_eq!(initials("Visual Studio Code"), "vsc");
        assert_eq!(initials("OneDrive"), "od");
        assert_eq!(initials("my-cool_app.exe"), "mcae");
        assert!(score("od", "OneDrive") >= 72.0 - 1e-9);
    }

    #[test]
    fn shorter_prefix_wins() {
        assert!(score("cal", "Calculator") > score("cal", "Calendar and contacts manager"));
    }

    #[test]
    fn arabic_text() {
        assert_eq!(score("الحاسبة", "الحاسبة"), 100.0);
        assert!(score("حاس", "الحاسبة") > 0.0);
    }

    #[test]
    fn normalise_digits() {
        assert_eq!(normalise("  ١٢٣٫٥ + ۴ "), "123.5 + 4");
        assert_eq!(normalise("٥٠٪"), "50%");
        assert_eq!(normalise("\u{00A0}a\u{00A0}"), "a");
    }
}
