//! Pure trigger matching: what a copied text / a URL / a file name is, and the thresholds.

/// A file type Kinora can help with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    /// zip, rar, 7z, tar.gz, …
    Archive,
    /// exe, msi, msix, …
    Installer,
    /// iso, img, vhd, …
    DiskImage,
    /// mp4, mkv, …
    Video,
    /// mp3, flac, …
    Audio,
    /// pdf, epub, …
    Document,
}

const ARCHIVE: &[&str] = &["zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "zst", "cab", "lzh", "lha", "arj"];
const INSTALLER: &[&str] = &["exe", "msi", "msix", "msixbundle", "appx", "appxbundle", "apk", "dmg", "deb", "rpm", "jar"];
const DISK_IMAGE: &[&str] = &["iso", "img", "vhd", "vhdx", "wim", "esd"];
const VIDEO: &[&str] = &["mp4", "mkv", "avi", "mov", "webm", "wmv", "flv", "m4v", "mpg", "mpeg", "ts", "m2ts", "3gp"];
const AUDIO: &[&str] = &["mp3", "flac", "wav", "m4a", "aac", "ogg", "opus", "wma"];
const DOCUMENT: &[&str] = &["pdf", "epub", "djvu"];

/// Videos at least this big get "Compress video" (500 MB).
pub const BIG_VIDEO_BYTES: u64 = 500 * 1024 * 1024;
/// Less free space than this on the system drive is "low" (10 GB).
pub const LOW_DISK_BYTES: u64 = 10 * 1024 * 1024 * 1024;
/// Longest copied text looked at.
pub const MAX_CLIP_CHARS: usize = 2048;

/// Lower-case extension of a file name (`"a.tar.gz"` → `"gz"`), without the dot.
pub fn ext_of(name: &str) -> Option<String> {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let (stem, ext) = base.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() || ext.len() > 12 || !ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

/// What kind of file a name is (by extension).
pub fn file_kind(name: &str) -> Option<FileKind> {
    let e = ext_of(name)?;
    let e = e.as_str();
    if ARCHIVE.contains(&e) {
        Some(FileKind::Archive)
    } else if INSTALLER.contains(&e) {
        Some(FileKind::Installer)
    } else if DISK_IMAGE.contains(&e) {
        Some(FileKind::DiskImage)
    } else if VIDEO.contains(&e) {
        Some(FileKind::Video)
    } else if AUDIO.contains(&e) {
        Some(FileKind::Audio)
    } else if DOCUMENT.contains(&e) {
        Some(FileKind::Document)
    } else {
        None
    }
}

/// A file still being downloaded / written (browser and download-manager temp names, Office
/// lock files)?
pub fn is_partial(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let base = n.rsplit(['/', '\\']).next().unwrap_or(&n);
    base.starts_with("~$")
        || base.starts_with(".~")
        || [".crdownload", ".part", ".partial", ".download", ".opdownload", ".tmp", ".kpart", ".!ut", ".aria2", ".dtapart"]
            .iter()
            .any(|s| base.ends_with(s))
}

/// A video file of at least [`BIG_VIDEO_BYTES`]?
pub fn is_big_video(name: &str, size: u64) -> bool {
    size >= BIG_VIDEO_BYTES && file_kind(name) == Some(FileKind::Video)
}

/// Is `free` bytes on the system drive low?
pub fn disk_low(free: u64) -> bool {
    free < LOW_DISK_BYTES
}

/// What a copied link points to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkKind {
    /// A downloadable file (by the extension of the address' path) and its file name.
    File(FileKind, String),
    /// A video page (YouTube, Vimeo, …) that yt-dlp can save or play.
    VideoPage,
}

/// Host of an http(s) address, lower case, without `www.` / `m.` and port.
pub fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = auth.rsplit('@').next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("").to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    host.strip_prefix("m.").unwrap_or(host).to_owned()
}

/// Path of an address (after the host, before `?` / `#`), starting with `/`.
pub fn path_of(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    match rest.find('/') {
        Some(i) => rest[i..].to_owned(),
        None => "/".to_owned(),
    }
}

fn query_of(url: &str) -> &str {
    url.split_once('?').map(|(_, q)| q.split('#').next().unwrap_or("")).unwrap_or("")
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Last path segment of an address, percent-decoded (`""` when the path ends with `/`).
pub fn file_name_of(url: &str) -> String {
    let p = path_of(url);
    percent_decode(p.rsplit('/').next().unwrap_or(""))
}

fn host_is(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{domain}"))
}

/// A video page that Kinora's yt-dlp helpers (Listen, Download video) handle?
pub fn is_video_page(url: &str) -> bool {
    if !is_http_url(url) {
        return false;
    }
    let h = host_of(url);
    let p = path_of(url).to_ascii_lowercase();
    let q = query_of(url);
    let seg = |prefix: &str| p.starts_with(prefix) && p.len() > prefix.len();
    if host_is(&h, "youtube.com") || h == "youtube-nocookie.com" {
        return (p == "/watch" && q.split('&').any(|kv| kv.starts_with("v=") && kv.len() > 2)) || seg("/shorts/") || seg("/live/") || seg("/embed/");
    }
    if h == "youtu.be" {
        return p.len() > 1;
    }
    if h == "vimeo.com" {
        return p.trim_start_matches('/').split('/').next().is_some_and(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()));
    }
    if host_is(&h, "dailymotion.com") {
        return seg("/video/");
    }
    if h == "dai.ly" || h == "fb.watch" {
        return p.len() > 1;
    }
    if host_is(&h, "facebook.com") {
        return p.contains("/videos/") || p.starts_with("/watch") || seg("/reel/");
    }
    if host_is(&h, "instagram.com") {
        return seg("/reel/") || seg("/reels/") || seg("/tv/");
    }
    if host_is(&h, "tiktok.com") {
        return p.contains("/video/");
    }
    if host_is(&h, "twitch.tv") {
        return seg("/videos/") || p.contains("/clip/") || h == "clips.twitch.tv";
    }
    false
}

/// A plain `http://` / `https://` address (no spaces, a host)?
pub fn is_http_url(s: &str) -> bool {
    let l = s.get(..8).unwrap_or(s).to_ascii_lowercase();
    (l.starts_with("http://") || l.starts_with("https://")) && !s.chars().any(char::is_whitespace) && !host_of(s).is_empty()
}

/// Classify a copied text: one http(s) address pointing to a video page or a downloadable file.
/// Returns the kind and the trimmed address.
pub fn link_kind(text: &str) -> Option<(LinkKind, String)> {
    let t = text.trim().trim_matches(['"', '\'', '<', '>']);
    if t.is_empty() || t.chars().count() > MAX_CLIP_CHARS || !is_http_url(t) {
        return None;
    }
    if is_video_page(t) {
        return Some((LinkKind::VideoPage, t.to_owned()));
    }
    let name = file_name_of(t);
    let kind = file_kind(&name)?;
    Some((LinkKind::File(kind, name), t.to_owned()))
}

/// `1536 MB` style size text ("12.3 GB", "640 MB").
pub fn fmt_size(bytes: u64) -> String {
    let gb = bytes as f64 / 1024.0 / 1024.0 / 1024.0;
    if gb >= 1.0 {
        format!("{gb:.1} GB")
    } else {
        format!("{:.0} MB", bytes as f64 / 1024.0 / 1024.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_kinds() {
        assert_eq!(file_kind("setup.EXE"), Some(FileKind::Installer));
        assert_eq!(file_kind("C:\\x\\backup.tar.gz"), Some(FileKind::Archive));
        assert_eq!(file_kind("a.7z"), Some(FileKind::Archive));
        assert_eq!(file_kind("movie.mkv"), Some(FileKind::Video));
        assert_eq!(file_kind("book.pdf"), Some(FileKind::Document));
        assert_eq!(file_kind("win.iso"), Some(FileKind::DiskImage));
        assert_eq!(file_kind("notes.txt"), None);
        assert_eq!(file_kind(".zip"), None);
        assert_eq!(file_kind("noext"), None);
    }

    #[test]
    fn partial_names() {
        assert!(is_partial("big.zip.crdownload"));
        assert!(is_partial("x.part"));
        assert!(is_partial("v.mp4.kpart"));
        assert!(is_partial("~$report.docx"));
        assert!(!is_partial("report.zip"));
    }

    #[test]
    fn thresholds() {
        assert!(is_big_video("a.mp4", BIG_VIDEO_BYTES));
        assert!(!is_big_video("a.mp4", BIG_VIDEO_BYTES - 1));
        assert!(!is_big_video("a.zip", BIG_VIDEO_BYTES * 4));
        assert!(disk_low(LOW_DISK_BYTES - 1));
        assert!(!disk_low(LOW_DISK_BYTES));
        assert_eq!(fmt_size(3 * 1024 * 1024 * 1024 / 2), "1.5 GB");
        assert_eq!(fmt_size(640 * 1024 * 1024), "640 MB");
    }

    #[test]
    fn urls() {
        assert_eq!(host_of("https://www.YouTube.com:443/watch?v=1"), "youtube.com");
        assert_eq!(path_of("https://x.org/a/b.zip?x=1#f"), "/a/b.zip");
        assert_eq!(path_of("https://x.org"), "/");
        assert_eq!(file_name_of("https://x.org/dl/My%20File.zip?token=1"), "My File.zip");
        assert!(is_http_url("https://x.org/a"));
        assert!(!is_http_url("ftp://x.org/a"));
        assert!(!is_http_url("https://x.org/a b"));
        assert!(!is_http_url("https://"));
    }

    #[test]
    fn video_pages() {
        for u in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://m.youtube.com/watch?feature=x&v=abc",
            "https://youtube.com/shorts/abc",
            "https://youtu.be/dQw4w9WgXcQ?t=3",
            "https://vimeo.com/123456",
            "https://www.dailymotion.com/video/x7",
            "https://www.facebook.com/someone/videos/123/",
            "https://fb.watch/abc/",
            "https://www.instagram.com/reel/Cx/",
            "https://www.tiktok.com/@a/video/123",
            "https://www.twitch.tv/videos/123",
        ] {
            assert!(is_video_page(u), "{u}");
        }
        for u in ["https://www.youtube.com/", "https://www.youtube.com/watch", "https://vimeo.com/about", "https://notyoutube.com/watch?v=1", "https://www.instagram.com/p/x/"] {
            assert!(!is_video_page(u), "{u}");
        }
    }

    #[test]
    fn copied_links() {
        assert_eq!(link_kind("  https://youtu.be/x \n"), Some((LinkKind::VideoPage, "https://youtu.be/x".into())));
        assert_eq!(
            link_kind("https://dl.example.com/tools/setup-1.2.exe?sig=abc"),
            Some((LinkKind::File(FileKind::Installer, "setup-1.2.exe".into()), "https://dl.example.com/tools/setup-1.2.exe?sig=abc".into()))
        );
        assert!(matches!(link_kind("<https://x.org/a.zip>"), Some((LinkKind::File(FileKind::Archive, _), _))));
        assert_eq!(link_kind("https://example.com/page.html"), None);
        assert_eq!(link_kind("see https://x.org/a.zip"), None);
        assert_eq!(link_kind("C:\\files\\a.zip"), None);
        let long = format!("https://x.org/{}.zip", "a".repeat(3000));
        assert_eq!(link_kind(&long), None);
    }
}
