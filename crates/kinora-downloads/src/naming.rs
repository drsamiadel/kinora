//! File names: `Content-Disposition` (RFC 6266, `filename*` per RFC 5987 incl. UTF-8 /
//! Arabic names, RFC 2047 encoded words, percent-encoded `filename`), the URL's last path
//! segment, an extension from `Content-Type`, Windows-safe sanitizing, " (2)" collision
//! suffixes and the optional category subfolders.

use std::path::{Path, PathBuf};

/// Suffix of the file being downloaded (`name.zip.kpart`), renamed when complete.
pub const PART_EXT: &str = ".kpart";

/// Bytes of a header value as text: UTF-8 when valid, else ISO-8859-1.
pub fn header_text(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(s) => s.to_owned(),
        Err(_) => raw.iter().map(|&b| b as char).collect(),
    }
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Percent-decode into bytes (invalid escapes are kept as they are).
pub fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

fn bytes_to_string(b: Vec<u8>, latin1: bool) -> String {
    if latin1 {
        return b.iter().map(|&c| c as char).collect();
    }
    match String::from_utf8(b) {
        Ok(s) => s,
        Err(e) => e.into_bytes().iter().map(|&c| c as char).collect(),
    }
}

/// Split `a; b="x;y"; c` into parts at `;` outside quoted strings.
fn split_params(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut esc = false;
    for c in s.chars() {
        if esc {
            cur.push(c);
            esc = false;
            continue;
        }
        match c {
            '\\' if quoted => {
                cur.push(c);
                esc = true;
            }
            '"' => {
                quoted = !quoted;
                cur.push(c);
            }
            ';' if !quoted => parts.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    parts.push(cur);
    parts
}

fn unquote(v: &str) -> String {
    let v = v.trim();
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        // `\"` and `\\` are escapes; any other backslash is kept (Windows paths in the wild,
        // whose directories are then dropped by `last_component`).
        let inner: Vec<char> = v[1..v.len() - 1].chars().collect();
        let mut out = String::new();
        let mut i = 0;
        while i < inner.len() {
            if inner[i] == '\\' && matches!(inner.get(i + 1), Some('"') | Some('\\')) {
                out.push(inner[i + 1]);
                i += 2;
            } else {
                out.push(inner[i]);
                i += 1;
            }
        }
        out
    } else {
        v.to_owned()
    }
}

/// RFC 5987 `ext-value`: `charset'lang'pct-encoded`.
fn decode_ext_value(v: &str) -> Option<String> {
    let v = unquote(v);
    let mut it = v.splitn(3, '\'');
    let charset = it.next()?.trim().to_ascii_lowercase();
    let _lang = it.next()?;
    let enc = it.next()?;
    let bytes = percent_decode(enc);
    let latin1 = charset == "iso-8859-1" || charset == "latin1";
    let s = bytes_to_string(bytes, latin1);
    (!s.trim().is_empty()).then_some(s)
}

fn b64_val(c: u8) -> Option<u32> {
    Some(match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' | b'-' => 62,
        b'/' | b'_' => 63,
        _ => return None,
    } as u32)
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for &c in s.as_bytes() {
        if c == b'=' {
            break;
        }
        acc = (acc << 6) | b64_val(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// RFC 2047 encoded word `=?UTF-8?B?...?=` / `=?UTF-8?Q?...?=` (some servers send these).
fn decode_encoded_word(s: &str) -> Option<String> {
    let s = s.trim();
    let inner = s.strip_prefix("=?")?.strip_suffix("?=")?;
    let mut it = inner.splitn(3, '?');
    let charset = it.next()?.to_ascii_lowercase();
    let enc = it.next()?.to_ascii_uppercase();
    let text = it.next()?;
    let bytes = match enc.as_str() {
        "B" => base64_decode(text)?,
        "Q" => percent_decode(&text.replace('_', " ").replace('=', "%")),
        _ => return None,
    };
    Some(bytes_to_string(bytes, charset == "iso-8859-1"))
}

/// The file name in a `Content-Disposition` header value (raw bytes), `filename*` first.
/// Path parts are removed; the name is not sanitized yet (see [`sanitize`]).
pub fn content_disposition_filename(raw: &[u8]) -> Option<String> {
    let text = header_text(raw);
    let mut plain: Option<String> = None;
    let mut ext: Option<String> = None;
    for part in split_params(&text).into_iter().skip(1) {
        let Some((k, v)) = part.split_once('=') else { continue };
        let k = k.trim().to_ascii_lowercase();
        if k == "filename*" {
            if let Some(s) = decode_ext_value(v) {
                ext = Some(s);
            }
        } else if k == "filename" {
            let mut s = unquote(v);
            if let Some(d) = decode_encoded_word(&s) {
                s = d;
            } else if s.contains('%') {
                // Some servers percent-encode the plain parameter (`filename="%D9%85.pdf"`).
                if let Ok(d) = String::from_utf8(percent_decode(&s)) {
                    if !d.is_ascii() {
                        s = d;
                    }
                }
            }
            if !s.trim().is_empty() {
                plain = Some(s);
            }
        }
    }
    let name = ext.or(plain)?;
    let base = last_component(&name);
    (!base.trim().is_empty()).then(|| base.to_owned())
}

fn last_component(s: &str) -> &str {
    s.rsplit(['/', '\\']).next().unwrap_or(s)
}

/// The decoded last path segment of a URL (`None` for `https://host/` or `…/dir/`).
pub fn name_from_url(url: &str) -> Option<String> {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let path = rest.split_once('/').map(|(_, p)| p).unwrap_or("");
    let seg = path.rsplit('/').next().unwrap_or("");
    if seg.is_empty() {
        return None;
    }
    let s = bytes_to_string(percent_decode(seg), false);
    let s = last_component(&s).trim().to_owned();
    (!s.is_empty() && s != "." && s != "..").then_some(s)
}

/// Extension for common `Content-Type`s (without the dot).
pub fn ext_for_mime(mime: &str) -> Option<&'static str> {
    let m = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    Some(match m.as_str() {
        "application/pdf" => "pdf",
        "application/zip" | "application/x-zip-compressed" => "zip",
        "application/x-7z-compressed" => "7z",
        "application/vnd.rar" | "application/x-rar-compressed" => "rar",
        "application/gzip" | "application/x-gzip" => "gz",
        "application/x-msdownload" | "application/vnd.microsoft.portable-executable" => "exe",
        "application/x-msi" | "application/x-ms-installer" => "msi",
        "application/json" => "json",
        "application/xml" | "text/xml" => "xml",
        "application/epub+zip" => "epub",
        "application/vnd.android.package-archive" => "apk",
        "application/x-iso9660-image" => "iso",
        "application/msword" => "doc",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
        "application/vnd.ms-excel" => "xls",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
        "application/vnd.ms-powerpoint" => "ppt",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => "pptx",
        "text/html" => "html",
        "text/plain" => "txt",
        "text/csv" => "csv",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "image/avif" => "avif",
        "audio/mpeg" => "mp3",
        "audio/mp4" => "m4a",
        "audio/ogg" => "ogg",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/flac" => "flac",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/x-matroska" => "mkv",
        "video/quicktime" => "mov",
        _ => return None,
    })
}

/// `(stem, ext)` where `ext` includes the dot (`".tar.gz"` for the common double extensions,
/// `""` when there is none).
pub fn split_ext(name: &str) -> (&str, &str) {
    let lower = name.to_ascii_lowercase();
    for double in [".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst"] {
        if lower.ends_with(double) && name.len() > double.len() {
            let at = name.len() - double.len();
            return (&name[..at], &name[at..]);
        }
    }
    match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= 16 && !name[i + 1..].contains(' ') => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5",
    "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Longest name kept (UTF-16 units), leaving room for " (99)" and [`PART_EXT`].
pub const MAX_NAME: usize = 180;

/// A name Windows accepts: no path, no `<>:"/\|?*` or control characters, no bidi overrides
/// (which can disguise `fdp.exe` as `exe.pdf`), no trailing dots / spaces, not a device name
/// (`CON`, `COM1.txt`, …), at most [`MAX_NAME`] characters with the extension kept;
/// `"download"` when nothing is left.
pub fn sanitize(name: &str) -> String {
    let base = last_component(name);
    let mut s: String = base
        .chars()
        .filter(|c| !matches!(*c as u32, 0x200E | 0x200F | 0x202A..=0x202E | 0x2066..=0x2069 | 0xFEFF))
        .map(|c| if (c as u32) < 0x20 || c == '\u{7f}' || "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect();
    s = s.trim().trim_end_matches(['.', ' ']).trim_start().to_owned();
    if s.chars().all(|c| c == '.' || c == '_') {
        s.clear();
    }
    if s.is_empty() {
        return "download".to_owned();
    }
    let stem_upper = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    if RESERVED.contains(&stem_upper.as_str()) {
        s.insert(0, '_');
    }
    if s.encode_utf16().count() > MAX_NAME {
        let (stem, ext) = split_ext(&s);
        let ext = ext.to_owned();
        let keep = MAX_NAME.saturating_sub(ext.encode_utf16().count());
        let mut out = String::new();
        let mut n = 0;
        for c in stem.chars() {
            n += c.len_utf16();
            if n > keep {
                break;
            }
            out.push(c);
        }
        s = format!("{}{}", out.trim_end_matches(['.', ' ']), ext);
    }
    s
}

/// Choose the name of a new download (not sanitized): `Content-Disposition`, else the URL,
/// else `"download"`; an extension from `Content-Type` is added when the name has none.
pub fn choose_name(disposition: Option<&str>, url: &str, mime: Option<&str>) -> String {
    let mut name = disposition.map(str::to_owned).or_else(|| name_from_url(url)).unwrap_or_else(|| "download".to_owned());
    if split_ext(&name).1.is_empty() {
        if let Some(e) = mime.and_then(ext_for_mime) {
            name.push('.');
            name.push_str(e);
        }
    }
    name
}

/// `<path>.kpart`, the file written while downloading.
pub fn part_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(PART_EXT);
    PathBuf::from(s)
}

/// `dir\name`, or `dir\stem (2).ext`, `(3)`… so nothing is overwritten: a candidate is free when
/// neither it nor its `.kpart` exists and `taken` (other downloads) says no.
pub fn unique_path(dir: &Path, name: &str, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let free = |p: &Path| !p.exists() && !part_path(p).exists() && !taken(p);
    let first = dir.join(name);
    if free(&first) {
        return first;
    }
    let (stem, ext) = split_ext(name);
    for i in 2..10_000 {
        let p = dir.join(format!("{stem} ({i}){ext}"));
        if free(&p) {
            return p;
        }
    }
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    dir.join(format!("{stem} ({nanos}){ext}"))
}

/// Category subfolder for a file name (stable English folder names), `None` = no category.
pub fn category(name: &str) -> Option<&'static str> {
    let (_, ext) = split_ext(name);
    let ext = ext.to_ascii_lowercase();
    let ext = ext.rsplit('.').next().unwrap_or("");
    Some(match ext {
        "zip" | "rar" | "7z" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "iso" | "cab" | "lzh" | "arj" => "Compressed",
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "rtf" | "odt" | "ods" | "odp" | "epub" | "csv" | "md" => "Documents",
        "mp3" | "wav" | "flac" | "aac" | "m4a" | "ogg" | "opus" | "wma" => "Music",
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "flv" | "m4v" | "mpg" | "mpeg" | "3gp" => "Video",
        "exe" | "msi" | "msix" | "msixbundle" | "appx" | "appxbundle" | "apk" => "Programs",
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "svg" | "tif" | "tiff" | "heic" | "avif" | "ico" => "Images",
        _ => return None,
    })
}

/// Percent-encode what a pasted address may contain but an HTTP request line may not (spaces,
/// non-ASCII such as Arabic paths, quotes…). Existing `%XX` escapes are kept.
pub fn normalize_url(url: &str) -> String {
    let url = url.trim();
    let mut out = String::with_capacity(url.len());
    for b in url.bytes() {
        if b > 0x7e || b <= 0x20 || matches!(b, b'"' | b'<' | b'>' | b'`' | b'{' | b'}' | b'|' | b'\\' | b'^') {
            out.push_str(&format!("%{b:02X}"));
        } else {
            out.push(b as char);
        }
    }
    out
}

/// Is `s` an `http://` / `https://` address with a host (what the queue accepts)?
pub fn is_http_url(s: &str) -> bool {
    let s = s.trim();
    if s.len() > 8192 || s.chars().any(|c| c.is_control()) {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("https://") {
        r
    } else if let Some(r) = lower.strip_prefix("http://") {
        r
    } else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or("");
    !host.is_empty() && !host.starts_with(':') && !host.contains(' ')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disposition_plain_and_quoted() {
        assert_eq!(content_disposition_filename(b"attachment; filename=\"report 2024.pdf\""), Some("report 2024.pdf".into()));
        assert_eq!(content_disposition_filename(b"attachment; filename=setup.exe"), Some("setup.exe".into()));
        assert_eq!(content_disposition_filename(b"attachment;filename=\"a\\\"b;c.txt\""), Some("a\"b;c.txt".into()));
        assert_eq!(content_disposition_filename(b"inline; FILENAME=\"x.png\""), Some("x.png".into()));
        assert_eq!(content_disposition_filename(b"attachment"), None);
        assert_eq!(content_disposition_filename(b"attachment; filename=\"\""), None);
        // path parts removed
        assert_eq!(content_disposition_filename(b"attachment; filename=\"..\\..\\evil.bat\""), Some("evil.bat".into()));
        assert_eq!(content_disposition_filename(b"attachment; filename=\"/etc/passwd\""), Some("passwd".into()));
    }

    #[test]
    fn disposition_rfc5987_utf8_arabic() {
        // "ملف.pdf" (file) in Arabic
        let h = b"attachment; filename=\"fallback.pdf\"; filename*=UTF-8''%D9%85%D9%84%D9%81.pdf";
        assert_eq!(content_disposition_filename(h), Some("\u{645}\u{644}\u{641}.pdf".into()));
        // filename* wins even when it comes first
        let h = b"attachment; filename*=utf-8'ar'%D9%83%D8%AA%D8%A7%D8%A8%20%D8%AC%D8%AF%D9%8A%D8%AF.zip; filename=\"x.zip\"";
        assert_eq!(content_disposition_filename(h), Some("\u{643}\u{62a}\u{627}\u{628} \u{62c}\u{62f}\u{64a}\u{62f}.zip".into()));
        // ISO-8859-1
        assert_eq!(content_disposition_filename(b"attachment; filename*=iso-8859-1'en'%A3%20rates.txt"), Some("\u{a3} rates.txt".into()));
        // quoted ext-value (not standard, seen in the wild)
        assert_eq!(content_disposition_filename(b"attachment; filename*=\"UTF-8''a%20b.txt\""), Some("a b.txt".into()));
    }

    #[test]
    fn disposition_raw_utf8_percent_and_encoded_words() {
        let raw = "attachment; filename=\"\u{645}\u{644}\u{641}.docx\"".as_bytes();
        assert_eq!(content_disposition_filename(raw), Some("\u{645}\u{644}\u{641}.docx".into()));
        assert_eq!(content_disposition_filename(b"attachment; filename=\"%D9%85%D9%84%D9%81.pdf\""), Some("\u{645}\u{644}\u{641}.pdf".into()));
        // plain ASCII with a literal percent stays as is
        assert_eq!(content_disposition_filename(b"attachment; filename=\"100%25 done.txt\""), Some("100%25 done.txt".into()));
        assert_eq!(content_disposition_filename(b"attachment; filename=\"=?UTF-8?B?2YXZhNmBLnR4dA==?=\""), Some("\u{645}\u{644}\u{641}.txt".into()));
        // latin-1 bytes in the header
        assert_eq!(content_disposition_filename(b"attachment; filename=\"caf\xe9.txt\""), Some("caf\u{e9}.txt".into()));
    }

    #[test]
    fn names_from_urls() {
        assert_eq!(name_from_url("https://example.com/files/setup-1.2.exe?token=abc#x"), Some("setup-1.2.exe".into()));
        assert_eq!(name_from_url("https://example.com/%D9%85%D9%84%D9%81%20%D9%A1.pdf"), Some("\u{645}\u{644}\u{641} \u{661}.pdf".into()));
        assert_eq!(name_from_url("https://example.com/"), None);
        assert_eq!(name_from_url("https://example.com"), None);
        assert_eq!(name_from_url("https://example.com/dir/"), None);
        assert_eq!(name_from_url("https://example.com/a%2F..%2Fb.txt"), Some("b.txt".into()));
        assert_eq!(choose_name(None, "https://x.org/get?id=5", Some("application/pdf; charset=binary")), "get.pdf");
        assert_eq!(choose_name(None, "https://x.org/", None), "download");
        assert_eq!(choose_name(Some("a.zip"), "https://x.org/b.rar", Some("text/html")), "a.zip");
    }

    #[test]
    fn sanitizing() {
        assert_eq!(sanitize("a<b>c:d\"e|f?g*h.txt"), "a_b_c_d_e_f_g_h.txt");
        assert_eq!(sanitize("name. . "), "name");
        assert_eq!(sanitize("  spaced.zip  "), "spaced.zip");
        assert_eq!(sanitize("CON"), "_CON");
        assert_eq!(sanitize("com1.txt"), "_com1.txt");
        assert_eq!(sanitize("console.txt"), "console.txt");
        assert_eq!(sanitize(""), "download");
        assert_eq!(sanitize(".."), "download");
        assert_eq!(sanitize("tab\there.txt"), "tab_here.txt");
        assert_eq!(sanitize("photo\u{202E}gpj.exe"), "photogpj.exe");
        assert_eq!(sanitize("\u{645}\u{644}\u{641}.pdf"), "\u{645}\u{644}\u{641}.pdf");
        let long = format!("{}.mkv", "x".repeat(400));
        let s = sanitize(&long);
        assert!(s.ends_with(".mkv") && s.encode_utf16().count() <= MAX_NAME);
    }

    #[test]
    fn extensions_and_categories() {
        assert_eq!(split_ext("a.tar.gz"), ("a", ".tar.gz"));
        assert_eq!(split_ext("archive.zip"), ("archive", ".zip"));
        assert_eq!(split_ext(".hidden"), (".hidden", ""));
        assert_eq!(split_ext("noext"), ("noext", ""));
        assert_eq!(split_ext("v1.2 final"), ("v1.2 final", ""));
        assert_eq!(category("movie.MKV"), Some("Video"));
        assert_eq!(category("src.tar.gz"), Some("Compressed"));
        assert_eq!(category("setup.exe"), Some("Programs"));
        assert_eq!(category("readme"), None);
    }

    #[test]
    fn collisions_get_numbered() {
        let dir = std::env::temp_dir().join(format!("kinora-dl-naming-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(unique_path(&dir, "a.zip", |_| false), dir.join("a.zip"));
        std::fs::write(dir.join("a.zip"), b"x").unwrap();
        assert_eq!(unique_path(&dir, "a.zip", |_| false), dir.join("a (2).zip"));
        // a part file of another download counts as taken
        std::fs::write(part_path(&dir.join("a (2).zip")), b"x").unwrap();
        assert_eq!(unique_path(&dir, "a.zip", |_| false), dir.join("a (3).zip"));
        // names reserved by queued downloads count too
        let p4 = dir.join("a (3).zip");
        assert_eq!(unique_path(&dir, "a.zip", |p| p == p4), dir.join("a (4).zip"));
        std::fs::write(dir.join("b.tar.gz"), b"x").unwrap();
        assert_eq!(unique_path(&dir, "b.tar.gz", |_| false), dir.join("b (2).tar.gz"));
        assert_eq!(part_path(&dir.join("a.zip")), dir.join("a.zip.kpart"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn urls() {
        assert!(is_http_url("https://example.com/a"));
        assert!(is_http_url("HTTP://example.com"));
        assert!(is_http_url("http://user:pw@host:8080/x"));
        assert!(!is_http_url("ftp://example.com/a"));
        assert!(!is_http_url("https://"));
        assert!(!is_http_url("javascript:alert(1)"));
        assert!(!is_http_url("https://a.com/\nb"));
        assert_eq!(normalize_url(" https://a.com/\u{645} x.pdf "), "https://a.com/%D9%85%20x.pdf");
        assert_eq!(normalize_url("https://a.com/%20ok?q=1&r=2"), "https://a.com/%20ok?q=1&r=2");
    }
}
