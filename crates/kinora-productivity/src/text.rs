//! Small text helpers shared by clipboard and search (pure, unit-tested).

/// Lower-case char by char, keeping one char per input char (so indexes line up).
pub fn lower_chars(s: &str) -> Vec<char> {
    s.chars().map(lower_char).collect()
}

/// Lower-case one char (first char of its lower-case mapping).
pub fn lower_char(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// Lower-case a string, one char per input char.
pub fn lower(s: &str) -> String {
    s.chars().map(lower_char).collect()
}

/// `application/x-www-form-urlencoded` style encoding (space → `+`).
pub fn url_encode(s: &str) -> String {
    let mut r = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => r.push(b as char),
            b' ' => r.push('+'),
            _ => r.push_str(&format!("%{b:02X}")),
        }
    }
    r
}

/// File name without folder and extension.
pub fn file_stem(path: &str) -> &str {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    match name.rfind('.') {
        Some(d) if d > 0 => &name[..d],
        _ => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode() {
        assert_eq!(url_encode("a b&c"), "a+b%26c");
        assert_eq!(url_encode("مرحبا"), "%D9%85%D8%B1%D8%AD%D8%A8%D8%A7");
    }

    #[test]
    fn stems() {
        assert_eq!(file_stem(r"C:\a\b\notepad.exe"), "notepad");
        assert_eq!(file_stem("x"), "x");
        assert_eq!(file_stem(".hidden"), ".hidden");
    }
}
