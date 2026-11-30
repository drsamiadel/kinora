//! "Smart content" of a copied text: URL, colour, e-mail, phone number or file path, with the
//! action target (port of the C++ `detect`).

use crate::text::lower;

/// What a copied text is.
#[derive(Clone, Debug, PartialEq)]
pub enum Smart {
    /// Nothing special.
    None,
    /// Web address; the URL to open (`www.` gets `https://`).
    Url(String),
    /// Colour `#rgb[a]` / `#rrggbb[aa]` / `rgb()` / `rgba()`: 0xRRGGBB and alpha 0..1.
    Color(u32, f32),
    /// E-mail address; `mailto:` target.
    Email(String),
    /// Phone number; `tel:` target.
    Phone(String),
    /// Local or UNC path; the path.
    Path(String),
}

impl Smart {
    /// URL / `mailto:` / `tel:` / path to open, if any.
    pub fn target(&self) -> Option<&str> {
        match self {
            Smart::Url(t) | Smart::Email(t) | Smart::Phone(t) | Smart::Path(t) => Some(t),
            _ => None,
        }
    }
}

fn parse_hex(s: &str) -> Option<(u32, f32)> {
    let h = s.strip_prefix('#')?;
    if h.len() < 3 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let h: String = if h.len() == 3 || h.len() == 4 { h.chars().flat_map(|c| [c, c]).collect() } else { h.to_owned() };
    if h.len() != 6 && h.len() != 8 {
        return None;
    }
    let v = u32::from_str_radix(&h[..6], 16).ok()?;
    let a = if h.len() == 8 { u32::from_str_radix(&h[6..8], 16).ok()? as f32 / 255.0 } else { 1.0 };
    Some((v, a))
}

fn parse_rgb(s: &str) -> Option<(u32, f32)> {
    let l = lower(s);
    if !l.starts_with("rgb") {
        return None;
    }
    let (a, b) = (l.find('(')?, l.find(')')?);
    if b < a {
        return None;
    }
    let nums: Vec<f32> = l[a + 1..b].split([' ', ',', '/']).filter(|x| !x.is_empty()).map_while(|x| x.parse().ok()).collect();
    if nums.len() < 3 {
        return None;
    }
    let c = |v: f32| v.clamp(0.0, 255.0).round() as u32;
    let alpha = nums.get(3).copied().unwrap_or(1.0).clamp(0.0, 1.0);
    Some(((c(nums[0]) << 16) | (c(nums[1]) << 8) | c(nums[2]), alpha))
}

/// Detect smart content in a single-line text (≤ 2048 chars after trimming).
pub fn detect(text: &str) -> Smart {
    let s = text.trim();
    if s.is_empty() || s.chars().count() > 2048 || s.contains('\n') {
        return Smart::None;
    }
    let l = lower(s);
    let spaces = s.contains([' ', '\t']);
    if !spaces && (l.starts_with("http://") || l.starts_with("https://") || l.starts_with("www.")) {
        return Smart::Url(if l.starts_with("www.") { format!("https://{s}") } else { s.to_owned() });
    }
    if let Some((rgb, a)) = parse_hex(s).or_else(|| parse_rgb(s)) {
        return Smart::Color(rgb, a);
    }
    if let Some(at) = s.find('@') {
        if !spaces && at > 0 && !s[at + 1..].contains('@') && s[at..].contains('.') && !s.ends_with('.') && s.len() < 254 {
            return Smart::Email(format!("mailto:{s}"));
        }
    }
    let c: Vec<char> = s.chars().collect();
    if (c.len() >= 3 && c[0].is_ascii_alphabetic() && c[1] == ':' && c[2] == '\\') || (c.len() > 3 && c[0] == '\\' && c[1] == '\\') {
        return Smart::Path(s.to_owned());
    }
    if c.len() <= 24 {
        let mut digits = 0;
        let phone = c.iter().all(|&ch| {
            if ch.is_ascii_digit() {
                digits += 1;
                true
            } else {
                "+ -().".contains(ch)
            }
        });
        if phone && (7..=15).contains(&digits) && (c[0] == '+' || c[0] == '(' || c[0].is_ascii_digit()) {
            let t: String = c.iter().filter(|ch| ch.is_ascii_digit() || **ch == '+').collect();
            return Smart::Phone(format!("tel:{t}"));
        }
    }
    Smart::None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(detect("  https://example.com/a?b=1 "), Smart::Url("https://example.com/a?b=1".into()));
        assert_eq!(detect("www.kinora.app"), Smart::Url("https://www.kinora.app".into()));
        assert_eq!(detect("https://a b"), Smart::None);
    }

    #[test]
    fn colors() {
        assert_eq!(detect("#ff8800"), Smart::Color(0xff8800, 1.0));
        assert_eq!(detect("#f80"), Smart::Color(0xff8800, 1.0));
        assert_eq!(detect("#ff880080"), Smart::Color(0xff8800, 128.0 / 255.0));
        assert_eq!(detect("rgb(255, 0, 10)"), Smart::Color(0xff000a, 1.0));
        assert_eq!(detect("RGBA(0 0 255 / 0.5)"), Smart::Color(0x0000ff, 0.5));
        assert_eq!(detect("#ggg"), Smart::None);
        assert_eq!(detect("#12345"), Smart::None);
        assert_eq!(detect("rgb(1,2)"), Smart::None);
    }

    #[test]
    fn emails_paths_phones() {
        assert_eq!(detect("sami@example.com"), Smart::Email("mailto:sami@example.com".into()));
        assert_eq!(detect("a@b@c.com"), Smart::None);
        assert_eq!(detect("user@host."), Smart::None);
        assert_eq!(detect(r"C:\Users\Public"), Smart::Path(r"C:\Users\Public".into()));
        assert_eq!(detect(r"\\server\share"), Smart::Path(r"\\server\share".into()));
        assert_eq!(detect("+90 (532) 123-45-67"), Smart::Phone("tel:+905321234567".into()));
        assert_eq!(detect("123456"), Smart::None); // too few digits
        assert_eq!(detect("2024-11-26"), Smart::Phone("tel:20241126".into())); // like the C++ heuristic
        assert_eq!(detect("hello world"), Smart::None);
        assert_eq!(detect("line1\nline2"), Smart::None);
    }
}
