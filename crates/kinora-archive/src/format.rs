//! Archive formats: detection by content (magic bytes) with the file name as a tie-breaker, the
//! extensions the Explorer menu and "Open with" use, and archive base names.

use std::io::Read;
use std::path::{Path, PathBuf};

/// A format Kinora can open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    /// ZIP (also .jar-like containers when named .zip).
    Zip,
    /// 7-Zip.
    SevenZ,
    /// RAR 4 / RAR 5 (extraction only).
    Rar,
    /// Plain tar.
    Tar,
    /// tar + gzip (`.tar.gz`, `.tgz`).
    TarGz,
    /// tar + xz (`.tar.xz`, `.txz`).
    TarXz,
    /// tar + bzip2 (`.tar.bz2`, `.tbz2`).
    TarBz2,
    /// tar + Zstandard (`.tar.zst`, `.tzst`).
    TarZst,
    /// One gzip-compressed file.
    Gz,
    /// One xz-compressed file.
    Xz,
    /// One bzip2-compressed file.
    Bz2,
    /// One Zstandard-compressed file.
    Zst,
}

impl Format {
    /// Short display name ("ZIP", "7z", "TAR.GZ", …).
    pub fn label(self) -> &'static str {
        match self {
            Format::Zip => "ZIP",
            Format::SevenZ => "7z",
            Format::Rar => "RAR",
            Format::Tar => "TAR",
            Format::TarGz => "TAR.GZ",
            Format::TarXz => "TAR.XZ",
            Format::TarBz2 => "TAR.BZ2",
            Format::TarZst => "TAR.ZST",
            Format::Gz => "GZ",
            Format::Xz => "XZ",
            Format::Bz2 => "BZ2",
            Format::Zst => "ZST",
        }
    }

    /// Is this a tar inside an (optional) compression stream?
    pub fn is_tar(self) -> bool {
        matches!(self, Format::Tar | Format::TarGz | Format::TarXz | Format::TarBz2 | Format::TarZst)
    }

    /// One compressed file (no directory inside).
    pub fn is_single(self) -> bool {
        matches!(self, Format::Gz | Format::Xz | Format::Bz2 | Format::Zst)
    }

    /// Can entries be password protected?
    pub fn can_encrypt(self) -> bool {
        matches!(self, Format::Zip | Format::SevenZ | Format::Rar)
    }

    /// The compression stream around a tar / single file.
    pub fn stream(self) -> Option<Stream> {
        match self {
            Format::TarGz | Format::Gz => Some(Stream::Gz),
            Format::TarXz | Format::Xz => Some(Stream::Xz),
            Format::TarBz2 | Format::Bz2 => Some(Stream::Bz2),
            Format::TarZst | Format::Zst => Some(Stream::Zst),
            Format::Tar => Some(Stream::None),
            _ => None,
        }
    }
}

/// Compression stream of tar / single-file formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    /// Not compressed (plain tar).
    None,
    /// gzip.
    Gz,
    /// xz.
    Xz,
    /// bzip2.
    Bz2,
    /// Zstandard.
    Zst,
}

/// File extensions (lower case, no dot) the Explorer menu and "Open with" offer Kinora for.
pub const ARCHIVE_EXTS: [&str; 13] = ["zip", "7z", "rar", "tar", "gz", "tgz", "xz", "txz", "bz2", "tbz2", "tbz", "zst", "tzst"];

/// Lower-case file name of `p`.
fn lower_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// Format from the file name alone.
pub fn from_name(p: &Path) -> Option<Format> {
    let n = lower_name(p);
    let ends = |s: &str| n.ends_with(s) && n.len() > s.len();
    Some(if ends(".tar.gz") || ends(".tgz") {
        Format::TarGz
    } else if ends(".tar.xz") || ends(".txz") {
        Format::TarXz
    } else if ends(".tar.bz2") || ends(".tbz2") || ends(".tbz") {
        Format::TarBz2
    } else if ends(".tar.zst") || ends(".tzst") {
        Format::TarZst
    } else if ends(".tar") {
        Format::Tar
    } else if ends(".zip") {
        Format::Zip
    } else if ends(".7z") {
        Format::SevenZ
    } else if ends(".rar") {
        Format::Rar
    } else if ends(".gz") {
        Format::Gz
    } else if ends(".xz") {
        Format::Xz
    } else if ends(".bz2") {
        Format::Bz2
    } else if ends(".zst") {
        Format::Zst
    } else {
        return None;
    })
}

/// Does the name look like an archive Kinora opens (by extension only, cheap)?
pub fn is_archive_name(p: &Path) -> bool {
    from_name(p).is_some()
}

/// Format from the first bytes of a file.
pub fn from_magic(head: &[u8]) -> Option<Format> {
    let starts = |m: &[u8]| head.len() >= m.len() && &head[..m.len()] == m;
    if starts(b"PK\x03\x04") || starts(b"PK\x05\x06") || starts(b"PK\x07\x08") {
        Some(Format::Zip)
    } else if starts(&[b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C]) {
        Some(Format::SevenZ)
    } else if starts(b"Rar!\x1A\x07") {
        Some(Format::Rar)
    } else if starts(&[0x1F, 0x8B]) {
        Some(Format::Gz)
    } else if starts(&[0xFD, b'7', b'z', b'X', b'Z', 0x00]) {
        Some(Format::Xz)
    } else if starts(b"BZh") {
        Some(Format::Bz2)
    } else if starts(&[0x28, 0xB5, 0x2F, 0xFD]) {
        Some(Format::Zst)
    } else if is_tar_header(head) {
        Some(Format::Tar)
    } else {
        None
    }
}

/// Is `block` (at least 512 bytes) a tar header (ustar magic or a valid v7 checksum)?
pub fn is_tar_header(block: &[u8]) -> bool {
    if block.len() < 512 {
        return false;
    }
    if &block[257..262] == b"ustar" {
        return true;
    }
    // v7 tar: checksum field (148..156, octal) = sum of the header with the field as spaces.
    let field = &block[148..156];
    let digits: String = field.iter().take_while(|b| **b != 0 && **b != b' ').map(|b| *b as char).collect();
    let Ok(want) = u32::from_str_radix(digits.trim(), 8) else { return false };
    let sum: u32 = block[..512].iter().enumerate().map(|(i, b)| if (148..156).contains(&i) { 32 } else { *b as u32 }).sum();
    want == sum && block[0] != 0
}

/// Detect the format of `path`: magic bytes first; a compressed stream is a tar when its first
/// 512 decompressed bytes are a tar header (or the name says `.tar.*` and the stream is empty).
pub fn detect(path: &Path) -> Option<Format> {
    let mut head = [0u8; 512];
    let n = std::fs::File::open(path).and_then(|mut f| read_full(&mut f, &mut head)).ok()?;
    let by_name = from_name(path);
    let Some(m) = from_magic(&head[..n]) else {
        // e.g. an old tar with an unusual header: trust the name for tar only.
        return by_name.filter(|f| *f == Format::Tar);
    };
    let wrap = |single: Format, tar: Format| -> Format {
        if by_name == Some(tar) {
            return tar;
        }
        match crate::stream::open_stream(path, single.stream().unwrap_or(Stream::None)) {
            Ok(mut r) => {
                let mut b = [0u8; 512];
                match read_full(&mut r, &mut b) {
                    Ok(512) if is_tar_header(&b) => tar,
                    _ => single,
                }
            }
            Err(_) => single,
        }
    };
    Some(match m {
        Format::Gz => wrap(Format::Gz, Format::TarGz),
        Format::Xz => wrap(Format::Xz, Format::TarXz),
        Format::Bz2 => wrap(Format::Bz2, Format::TarBz2),
        Format::Zst => wrap(Format::Zst, Format::TarZst),
        f => f,
    })
}

/// Read until `buf` is full or the end; the number of bytes read.
pub fn read_full(r: &mut dyn Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// Archive name without its archive extension(s): `photos.tar.gz` → `photos`,
/// `backup.part1.rar` → `backup`, `notes.txt.gz` → `notes.txt`.
pub fn base_name(p: &Path) -> String {
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let lower = name.to_lowercase();
    for ext in [".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst", ".tgz", ".txz", ".tbz2", ".tbz", ".tzst", ".tar", ".zip", ".7z", ".gz", ".xz", ".bz2", ".zst"] {
        if lower.ends_with(ext) && lower.len() > ext.len() {
            return name[..name.len() - ext.len()].to_owned();
        }
    }
    if lower.ends_with(".rar") && lower.len() > 4 {
        let stem = &name[..name.len() - 4];
        // `.partN` of a multi-volume RAR
        if let Some(i) = stem.to_lowercase().rfind(".part") {
            if stem[i + 5..].chars().all(|c| c.is_ascii_digit()) && i + 5 < stem.len() {
                return stem[..i].to_owned();
            }
        }
        return stem.to_owned();
    }
    match name.rsplit_once('.') {
        Some((s, _)) if !s.is_empty() => s.to_owned(),
        _ => name,
    }
}

/// For a later volume of a multi-volume RAR (`x.part3.rar`) the first volume (`x.part1.rar`,
/// same digit count) when it exists; otherwise `p` itself.
pub fn first_volume(p: &Path) -> PathBuf {
    let Some(name) = p.file_name().map(|n| n.to_string_lossy().into_owned()) else { return p.to_path_buf() };
    let lower = name.to_lowercase();
    if !lower.ends_with(".rar") {
        return p.to_path_buf();
    }
    let stem = &name[..name.len() - 4];
    let Some(i) = stem.to_lowercase().rfind(".part") else { return p.to_path_buf() };
    let digits = &stem[i + 5..];
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return p.to_path_buf();
    }
    let first = format!("{}.part{:0width$}.rar", &stem[..i], 1, width = digits.len());
    let cand = p.with_file_name(first);
    if cand.exists() {
        cand
    } else {
        p.to_path_buf()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(from_name(Path::new(r"C:\a\B.TAR.GZ")), Some(Format::TarGz));
        assert_eq!(from_name(Path::new("x.tgz")), Some(Format::TarGz));
        assert_eq!(from_name(Path::new("x.gz")), Some(Format::Gz));
        assert_eq!(from_name(Path::new("صور.zip")), Some(Format::Zip));
        assert_eq!(from_name(Path::new(".zip")), None);
        assert_eq!(from_name(Path::new("x.txt")), None);
        assert_eq!(base_name(Path::new("photos.tar.gz")), "photos");
        assert_eq!(base_name(Path::new("notes.txt.gz")), "notes.txt");
        assert_eq!(base_name(Path::new("backup.part01.rar")), "backup");
        assert_eq!(base_name(Path::new("ملفات.7z")), "ملفات");
        assert_eq!(base_name(Path::new("a.b.zip")), "a.b");
    }

    #[test]
    fn magic() {
        assert_eq!(from_magic(b"PK\x03\x04rest"), Some(Format::Zip));
        assert_eq!(from_magic(&[b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C, 0, 4]), Some(Format::SevenZ));
        assert_eq!(from_magic(b"Rar!\x1A\x07\x01\x00"), Some(Format::Rar));
        assert_eq!(from_magic(b"hello"), None);
    }
}
