//! Minimal HTTP/1.1 pieces for the share server (pure, tested): request-head parsing, `Range`
//! headers, percent encoding, content types and `Content-Disposition`.

use std::collections::HashMap;

/// Largest request head accepted (bytes).
pub const MAX_HEAD: usize = 16 * 1024;

/// A parsed request head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// `GET`, `HEAD`, `POST`, …
    pub method: String,
    /// Decoded path segments (`/a/b%20c` → `["a", "b c"]`).
    pub segments: Vec<String>,
    /// Raw path (without the query).
    pub path: String,
    /// Decoded query parameters.
    pub query: HashMap<String, String>,
    /// Header names lower-cased.
    pub headers: HashMap<String, String>,
}

impl Request {
    /// Header value by lower-case name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
    /// `Content-Length`, if valid.
    pub fn content_length(&self) -> Option<u64> {
        self.header("content-length")?.trim().parse().ok()
    }
}

/// Index of the end of the head (`\r\n\r\n` + 4) in `buf`, if complete.
pub fn head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
}

/// Parse a request head (`buf` up to and including the blank line).
pub fn parse_head(buf: &[u8]) -> Option<Request> {
    let text = std::str::from_utf8(buf).ok()?;
    let mut lines = text.split("\r\n");
    let first = lines.next()?;
    let mut parts = first.split(' ');
    let method = parts.next()?.to_ascii_uppercase();
    let target = parts.next()?;
    let version = parts.next()?;
    if !version.starts_with("HTTP/1.") || method.is_empty() || !target.starts_with('/') {
        return None;
    }
    let (path, q) = target.split_once('?').unwrap_or((target, ""));
    let mut headers = HashMap::new();
    for l in lines {
        if l.is_empty() {
            break;
        }
        let (k, v) = l.split_once(':')?;
        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
    }
    let segments = path.split('/').filter(|s| !s.is_empty()).map(percent_decode).collect::<Option<Vec<_>>>()?;
    let mut query = HashMap::new();
    for kv in q.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        query.insert(percent_decode(&k.replace('+', " "))?, percent_decode(&v.replace('+', " "))?);
    }
    Some(Request { method, segments, path: path.to_owned(), query, headers })
}

/// Decode `%XX` escapes (UTF-8). None for malformed escapes / invalid UTF-8.
pub fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(h, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Encode everything except unreserved characters (RFC 3986).
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for &c in s.as_bytes() {
        if c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'~') {
            out.push(c as char);
        } else {
            out.push_str(&format!("%{c:02X}"));
        }
    }
    out
}

/// Result of a `Range` header against a body of `len` bytes.
#[allow(missing_docs)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Range {
    /// No (usable) range: send everything with 200.
    Full,
    /// Send bytes `start..=end` with 206.
    Part { start: u64, end: u64 },
    /// 416 Range Not Satisfiable.
    Unsatisfiable,
}

/// Parse `Range: bytes=…` (single range; multiple ranges fall back to [`Range::Full`]).
pub fn parse_range(header: Option<&str>, len: u64) -> Range {
    let Some(h) = header else { return Range::Full };
    let Some(spec) = h.trim().strip_prefix("bytes=") else { return Range::Full };
    if spec.contains(',') {
        return Range::Full;
    }
    let Some((a, b)) = spec.trim().split_once('-') else { return Range::Full };
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() {
        // Suffix: last N bytes.
        let Ok(n) = b.parse::<u64>() else { return Range::Full };
        if n == 0 || len == 0 {
            return Range::Unsatisfiable;
        }
        let n = n.min(len);
        return Range::Part { start: len - n, end: len - 1 };
    }
    let Ok(start) = a.parse::<u64>() else { return Range::Full };
    if start >= len {
        return Range::Unsatisfiable;
    }
    let end = if b.is_empty() {
        len - 1
    } else {
        match b.parse::<u64>() {
            Ok(e) if e >= start => e.min(len - 1),
            Ok(_) => return Range::Full,
            Err(_) => return Range::Full,
        }
    };
    Range::Part { start, end }
}

/// MIME type from a file name (download page previews and video seeking need the right one).
pub fn content_type(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "ogg" | "opus" => "audio/ogg",
        "pdf" => "application/pdf",
        "txt" | "log" | "md" => "text/plain; charset=utf-8",
        "zip" => "application/zip",
        "apk" => "application/vnd.android.package-archive",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => "application/octet-stream",
    }
}

/// Can the phone show this inline (preview in the page)?
pub fn previewable_image(name: &str) -> bool {
    matches!(content_type(name), "image/jpeg" | "image/png" | "image/gif" | "image/webp" | "image/bmp")
}

/// `Content-Disposition` for a download: ASCII fallback + RFC 5987 UTF-8 name (Arabic names).
pub fn disposition(name: &str, attachment: bool) -> String {
    let ascii: String = name.chars().map(|c| if c.is_ascii() && !c.is_ascii_control() && c != '"' && c != '\\' { c } else { '_' }).collect();
    format!("{}; filename=\"{}\"; filename*=UTF-8''{}", if attachment { "attachment" } else { "inline" }, ascii, percent_encode(name))
}

/// Reason phrase.
pub fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        411 => "Length Required",
        413 => "Payload Too Large",
        416 => "Range Not Satisfiable",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

/// Response head with the security headers every reply carries.
pub fn response_head(code: u16, extra: &[(&str, String)]) -> String {
    let mut s = format!("HTTP/1.1 {code} {}\r\n", reason(code));
    s.push_str("Connection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nX-Frame-Options: DENY\r\n");
    for (k, v) in extra {
        // Header injection guard: values never contain line breaks.
        let v: String = v.chars().filter(|c| *c != '\r' && *c != '\n').collect();
        s.push_str(&format!("{k}: {v}\r\n"));
    }
    s.push_str("\r\n");
    s
}

/// Human size, e.g. `1.4 MB` (decimal units, like phones show).
pub fn human_size(n: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1000.0 && i < U.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else if v < 10.0 {
        format!("{v:.1} {}", U[i])
    } else {
        format!("{v:.0} {}", U[i])
    }
}

/// A file name safe to create on Windows (no path parts, reserved names or characters).
pub fn safe_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut s: String = base.chars().map(|c| if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') { '_' } else { c }).collect();
    s = s.trim().trim_end_matches(['.', ' ']).to_owned();
    if s.chars().count() > 180 {
        let (stem, ext) = match s.rsplit_once('.') {
            Some((a, b)) if b.len() <= 10 => (a.to_owned(), format!(".{b}")),
            _ => (s.clone(), String::new()),
        };
        s = stem.chars().take(170).collect::<String>() + &ext;
    }
    let stem_upper = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(stem_upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") || ((stem_upper.starts_with("COM") || stem_upper.starts_with("LPT")) && stem_upper.len() == 4 && stem_upper.as_bytes()[3].is_ascii_digit());
    if s.is_empty() || s == "." || s == ".." {
        return "file".into();
    }
    if reserved {
        s.insert(0, '_');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head() {
        let raw = b"GET /Tok/f/2?dl=1&name=a%20b HTTP/1.1\r\nHost: x\r\nRange: bytes=0-9\r\n\r\nBODY";
        let end = head_end(raw).unwrap();
        assert_eq!(&raw[end..], b"BODY");
        let r = parse_head(&raw[..end]).unwrap();
        assert_eq!(r.method, "GET");
        assert_eq!(r.segments, vec!["Tok", "f", "2"]);
        assert_eq!(r.query["dl"], "1");
        assert_eq!(r.query["name"], "a b");
        assert_eq!(r.header("range"), Some("bytes=0-9"));
        assert!(parse_head(b"GARBAGE\r\n\r\n").is_none());
        assert!(parse_head(b"GET x HTTP/1.1\r\n\r\n").is_none());
        assert!(head_end(b"GET / HTTP/1.1\r\n").is_none());
    }

    #[test]
    fn percent() {
        assert_eq!(percent_decode("%D9%85%D8%B1%D8%AD%D8%A8%D8%A7.txt").unwrap(), "مرحبا.txt");
        assert!(percent_decode("%zz").is_none());
        assert!(percent_decode("%4").is_none());
        assert_eq!(percent_encode("a b/ç"), "a%20b%2F%C3%A7");
        assert_eq!(percent_decode(&percent_encode("ملف (1).pdf")).unwrap(), "ملف (1).pdf");
    }

    #[test]
    fn ranges() {
        assert_eq!(parse_range(None, 100), Range::Full);
        assert_eq!(parse_range(Some("bytes=0-9"), 100), Range::Part { start: 0, end: 9 });
        assert_eq!(parse_range(Some("bytes=90-"), 100), Range::Part { start: 90, end: 99 });
        assert_eq!(parse_range(Some("bytes=90-500"), 100), Range::Part { start: 90, end: 99 });
        assert_eq!(parse_range(Some("bytes=-10"), 100), Range::Part { start: 90, end: 99 });
        assert_eq!(parse_range(Some("bytes=-500"), 100), Range::Part { start: 0, end: 99 });
        assert_eq!(parse_range(Some("bytes=100-"), 100), Range::Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=-0"), 100), Range::Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=0-1,5-6"), 100), Range::Full);
        assert_eq!(parse_range(Some("bytes=9-3"), 100), Range::Full);
        assert_eq!(parse_range(Some("items=0-1"), 100), Range::Full);
        assert_eq!(parse_range(Some("bytes=0-"), 0), Range::Unsatisfiable);
    }

    #[test]
    fn headers_and_names() {
        let d = disposition("صورة \"1\".jpg", true);
        assert!(d.starts_with("attachment; filename=\""));
        assert!(d.contains("filename*=UTF-8''%D8%B5"));
        assert!(!d[..d.find("filename*").unwrap()].contains('ص'));
        let h = response_head(206, &[("X-Test", "a\r\nInjected: 1".into())]);
        assert!(h.starts_with("HTTP/1.1 206 Partial Content\r\n"));
        assert!(!h.contains("\r\nInjected"));
        assert_eq!(content_type("A.MP4"), "video/mp4");
        assert_eq!(content_type("noext"), "application/octet-stream");
        assert_eq!(human_size(999), "999 B");
        assert_eq!(human_size(1_400_000), "1.4 MB");
        assert_eq!(human_size(25_000_000_000), "25 GB");
    }

    #[test]
    fn file_names() {
        assert_eq!(safe_file_name("..\\..\\evil.exe"), "evil.exe");
        assert_eq!(safe_file_name("a/b/c?.txt"), "c_.txt");
        assert_eq!(safe_file_name("CON.txt"), "_CON.txt");
        assert_eq!(safe_file_name("com1"), "_com1");
        assert_eq!(safe_file_name("..."), "file");
        assert_eq!(safe_file_name(""), "file");
        assert_eq!(safe_file_name("صورة.jpg"), "صورة.jpg");
        assert!(safe_file_name(&"x".repeat(400)).chars().count() <= 180);
    }
}
