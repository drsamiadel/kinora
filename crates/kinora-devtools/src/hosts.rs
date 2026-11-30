//! The hosts file (`%SystemRoot%\System32\drivers\etc\hosts`): a line-preserving parser, so a
//! save rewrites only the lines the user touched (comments, spacing and line endings of every
//! other line stay byte-for-byte the same).
//!
//! An *entry* is `IP host [host…] [# comment]`; a *disabled* entry is the same line commented
//! out (`# 127.0.0.1 test.local`). Every other line (comments, blank lines) is kept as text.

use std::net::IpAddr;
use std::path::PathBuf;

/// One `IP names…` line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Not commented out.
    pub enabled: bool,
    /// Address (as written).
    pub ip: String,
    /// Host names.
    pub names: Vec<String>,
    /// Trailing comment without the `#` (trimmed), may be empty.
    pub comment: String,
}

impl Entry {
    /// New enabled entry.
    pub fn new(ip: &str, names: &[&str]) -> Entry {
        Entry { enabled: true, ip: ip.trim().to_owned(), names: names.iter().map(|n| n.trim().to_owned()).collect(), comment: String::new() }
    }

    /// The line as written by Kinora.
    pub fn format(&self) -> String {
        let mut s = String::new();
        if !self.enabled {
            s.push_str("# ");
        }
        s.push_str(&self.ip);
        s.push('\t');
        s.push_str(&self.names.join(" "));
        if !self.comment.is_empty() {
            s.push_str("\t# ");
            s.push_str(&self.comment);
        }
        s
    }
}

/// One line of the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// Original text (without the line break).
    pub raw: String,
    /// Parsed entry, if the line is one.
    pub entry: Option<Entry>,
    /// Changed by the user: written from `entry` instead of `raw`.
    pub dirty: bool,
}

/// A parsed hosts file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hosts {
    /// Lines in file order.
    pub lines: Vec<Line>,
    /// Line break used by the file (`"\r\n"` normally).
    pub newline: String,
    /// The file ended with a line break.
    pub trailing_newline: bool,
    /// The file started with a UTF-8 byte order mark.
    pub bom: bool,
}

impl Default for Hosts {
    fn default() -> Self {
        Hosts { lines: Vec::new(), newline: "\r\n".into(), trailing_newline: true, bom: false }
    }
}

/// Is this a usable IP address (IPv6 zone ids like `fe80::1%4` allowed)?
pub fn valid_ip(s: &str) -> bool {
    let s = s.split('%').next().unwrap_or("");
    s.parse::<IpAddr>().is_ok()
}

/// Is this a usable host name (letters, digits, `-`, `_`, `.`, `*`; no spaces)?
pub fn valid_host(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && s.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '*'))
        && !s.starts_with('.')
        && s.chars().any(|c| c.is_alphanumeric())
}

/// Parse one line as an entry (enabled or commented out).
pub fn parse_entry(line: &str) -> Option<Entry> {
    let t = line.trim();
    let (enabled, body) = match t.strip_prefix('#') {
        Some(rest) => (false, rest.trim_start_matches('#').trim()),
        None => (true, t),
    };
    let (main, comment) = match body.split_once('#') {
        Some((m, c)) => (m, c.trim()),
        None => (body, ""),
    };
    let mut tok = main.split_whitespace();
    let ip = tok.next()?;
    let names: Vec<String> = tok.map(str::to_owned).collect();
    if !valid_ip(ip) || names.is_empty() || !names.iter().all(|n| valid_host(n)) {
        return None;
    }
    Some(Entry { enabled, ip: ip.to_owned(), names, comment: comment.to_owned() })
}

impl Hosts {
    /// Parse file text (any line endings; a BOM is remembered).
    pub fn parse(text: &str) -> Hosts {
        let bom = text.starts_with('\u{feff}');
        let text = text.trim_start_matches('\u{feff}');
        let newline = if text.contains("\r\n") || !text.contains('\n') { "\r\n" } else { "\n" };
        let trailing_newline = text.is_empty() || text.ends_with('\n');
        let body = text.strip_suffix('\n').map(|t| t.strip_suffix('\r').unwrap_or(t)).unwrap_or(text);
        let lines = if text.is_empty() {
            Vec::new()
        } else {
            body.split('\n')
                .map(|l| {
                    let raw = l.strip_suffix('\r').unwrap_or(l).to_owned();
                    Line { entry: parse_entry(&raw), raw, dirty: false }
                })
                .collect()
        };
        Hosts { lines, newline: newline.into(), trailing_newline, bom }
    }

    /// Back to file text (untouched lines exactly as read).
    pub fn serialize(&self) -> String {
        let mut out = String::new();
        if self.bom {
            out.push('\u{feff}');
        }
        for (i, l) in self.lines.iter().enumerate() {
            if i > 0 {
                out.push_str(&self.newline);
            }
            match (&l.entry, l.dirty) {
                (Some(e), true) => out.push_str(&e.format()),
                _ => out.push_str(&l.raw),
            }
        }
        if self.trailing_newline && !self.lines.is_empty() {
            out.push_str(&self.newline);
        }
        out
    }

    /// Indexes of the lines that are entries.
    pub fn entries(&self) -> Vec<usize> {
        self.lines.iter().enumerate().filter(|(_, l)| l.entry.is_some()).map(|(i, _)| i).collect()
    }

    /// Add an entry at the end.
    pub fn add(&mut self, e: Entry) {
        self.lines.push(Line { raw: e.format(), entry: Some(e), dirty: true });
    }

    /// Switch an entry on / off.
    pub fn set_enabled(&mut self, line: usize, on: bool) {
        if let Some(l) = self.lines.get_mut(line) {
            if let Some(e) = l.entry.as_mut() {
                if e.enabled != on {
                    e.enabled = on;
                    l.dirty = true;
                }
            }
        }
    }

    /// Remove a line.
    pub fn remove(&mut self, line: usize) {
        if line < self.lines.len() {
            self.lines.remove(line);
        }
    }

    /// Is there already an enabled entry for this host name?
    pub fn has_host(&self, name: &str) -> bool {
        self.lines.iter().filter_map(|l| l.entry.as_ref()).any(|e| e.enabled && e.names.iter().any(|n| n.eq_ignore_ascii_case(name)))
    }
}

/// Path of the system hosts file.
pub fn path() -> PathBuf {
    let root = std::env::var_os("SystemRoot").or_else(|| std::env::var_os("WINDIR")).unwrap_or_else(|| "C:\\Windows".into());
    PathBuf::from(root).join("System32").join("drivers").join("etc").join("hosts")
}

/// Bytes → text (UTF-8; other bytes as Latin-1 so nothing is lost on a round trip of ASCII files).
pub fn decode(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => bytes.iter().map(|&b| b as char).collect(),
    }
}

/// Read the system hosts file (empty when missing).
pub fn read() -> std::io::Result<String> {
    match std::fs::read(path()) {
        Ok(b) => Ok(decode(&b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    }
}

/// Write the hosts file (needs administrator rights). Clears the read-only attribute first if set.
pub fn write(text: &str) -> std::io::Result<()> {
    let p = path();
    if let Ok(meta) = std::fs::metadata(&p) {
        let mut perm = meta.permissions();
        if perm.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            let _ = std::fs::set_permissions(&p, perm);
        }
    }
    std::fs::write(&p, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIN_DEFAULT: &str = "# Copyright (c) 1993-2009 Microsoft Corp.\r\n#\r\n# This is a sample HOSTS file used by Microsoft TCP/IP for Windows.\r\n#\r\n#      102.54.94.97     rhino.acme.com          # source server\r\n#       38.25.63.10     x.acme.com              # x client host\r\n\r\n# localhost name resolution is handled within DNS itself.\r\n#\t127.0.0.1       localhost\r\n#\t::1             localhost\r\n127.0.0.1   myapp.test  api.myapp.test # dev\r\n";

    #[test]
    fn round_trip_is_exact() {
        for text in [WIN_DEFAULT, "", "127.0.0.1 a.test", "127.0.0.1 a.test\n# hi\n\n", "\u{feff}::1 b.test\r\n"] {
            assert_eq!(Hosts::parse(text).serialize(), text, "{text:?}");
        }
    }

    #[test]
    fn entries_and_comments() {
        let h = Hosts::parse(WIN_DEFAULT);
        let e: Vec<&Entry> = h.entries().iter().map(|&i| h.lines[i].entry.as_ref().unwrap()).collect();
        assert_eq!(e.len(), 5);
        assert!(!e[0].enabled && e[0].ip == "102.54.94.97" && e[0].names == ["rhino.acme.com"] && e[0].comment == "source server");
        assert!(!e[3].enabled && e[3].ip == "::1");
        assert!(e[4].enabled && e[4].names == ["myapp.test", "api.myapp.test"] && e[4].comment == "dev");
        // prose comments are not entries
        assert!(parse_entry("# localhost name resolution is handled within DNS itself.").is_none());
        assert!(parse_entry("# This is a sample HOSTS file").is_none());
        assert!(parse_entry("not-an-ip host").is_none());
        assert!(parse_entry("127.0.0.1").is_none());
    }

    #[test]
    fn edits_touch_only_changed_lines() {
        let mut h = Hosts::parse(WIN_DEFAULT);
        let last = *h.entries().last().unwrap();
        h.set_enabled(last, false);
        h.add(Entry::new("127.0.0.1", &["new.test"]));
        let out = h.serialize();
        assert!(out.starts_with("# Copyright (c) 1993-2009 Microsoft Corp.\r\n#\r\n"));
        assert!(out.contains("#\t127.0.0.1       localhost\r\n"));
        assert!(out.contains("# 127.0.0.1\tmyapp.test api.myapp.test\t# dev\r\n"));
        assert!(out.ends_with("127.0.0.1\tnew.test\r\n"));
        let again = Hosts::parse(&out);
        assert_eq!(again.serialize(), out);
        assert!(again.has_host("new.test") && !again.has_host("myapp.test"));
        let mut r = again.clone();
        let idx = *r.entries().last().unwrap();
        r.remove(idx);
        assert!(!r.has_host("new.test"));
    }

    #[test]
    fn validation() {
        assert!(valid_ip("127.0.0.1") && valid_ip("::1") && valid_ip("fe80::1%12"));
        assert!(!valid_ip("300.1.1.1") && !valid_ip("localhost"));
        assert!(valid_host("my-app.local") && valid_host("a_b.test"));
        assert!(!valid_host("") && !valid_host("a b") && !valid_host(".x") && !valid_host("a/b"));
    }
}
