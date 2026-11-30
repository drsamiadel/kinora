//! The entries of an archive (no data is extracted; tar formats are read through once).

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::format::{self, Format};
use crate::names::{self, NameEncoding};
use crate::{stream, wintime, Error};

/// One file or folder in an archive.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// Path inside the archive, `/`-separated, no leading or trailing `/` (decoded name, not yet
    /// checked for safety: see [`crate::safety::safe_relative`]).
    pub path: String,
    /// A folder.
    pub is_dir: bool,
    /// Uncompressed size (0 for folders; see [`Entry::size_known`]).
    pub size: u64,
    /// The format told the size (not for `.xz` / `.bz2` / `.zst` single files).
    pub size_known: bool,
    /// Compressed size, when the format keeps one per entry.
    pub packed: Option<u64>,
    /// Last change.
    pub modified: Option<SystemTime>,
    /// Password protected.
    pub encrypted: bool,
    /// A symbolic / hard link (never extracted).
    pub link: bool,
}

impl Entry {
    /// Last path component.
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

/// An archive's entries and facts.
#[derive(Clone, Debug, Default)]
pub struct Listing {
    /// Archive file.
    pub path: PathBuf,
    /// Detected format (`None` only in `Default`).
    pub format: Option<Format>,
    /// Entries in archive order (folders the archive does not list are not added).
    pub entries: Vec<Entry>,
    /// Size of the archive file.
    pub archive_size: u64,
    /// Solid 7z / RAR (one entry cannot be read without the ones before it).
    pub solid: bool,
    /// Entry names are encrypted too (7z / RAR header encryption).
    pub encrypted_names: bool,
    /// Legacy name encoding used (ZIP / tar names that are not UTF-8), `None` when every name
    /// was UTF-8 or the format stores Unicode.
    pub legacy_names: Option<NameEncoding>,
    /// Multi-volume RAR.
    pub multi_volume: bool,
}

impl Listing {
    /// Any encrypted entry.
    pub fn any_encrypted(&self) -> bool {
        self.encrypted_names || self.entries.iter().any(|e| e.encrypted)
    }
    /// Sum of the uncompressed sizes.
    pub fn total_size(&self) -> u64 {
        self.entries.iter().map(|e| e.size).sum()
    }
    /// Every entry tells its size.
    pub fn sizes_known(&self) -> bool {
        self.entries.iter().all(|e| e.size_known)
    }
    /// Number of files (not folders).
    pub fn file_count(&self) -> usize {
        self.entries.iter().filter(|e| !e.is_dir).count()
    }
}

/// Normalize a name from an archive: `\` → `/`, no leading `./`, no leading / trailing `/`.
pub fn norm(name: &str) -> String {
    let n = name.replace('\\', "/");
    let mut s = n.as_str();
    while let Some(r) = s.strip_prefix("./") {
        s = r;
    }
    s.trim_matches('/').to_owned()
}

/// Is `path` chosen by `sel` (empty = everything; a folder chooses everything below it)?
pub fn selected(path: &str, sel: &[String]) -> bool {
    sel.is_empty() || sel.iter().any(|s| s.is_empty() || path == s || (path.len() > s.len() && path.starts_with(s.as_str()) && path.as_bytes()[s.len()] == b'/'))
}

/// List `path`. `password` for 7z / RAR archives with encrypted names; `enc` for byte names.
pub fn list(path: &Path, password: Option<&str>, enc: NameEncoding) -> Result<Listing, Error> {
    let fmt = format::detect(path).ok_or(Error::NotArchive)?;
    let archive_size = std::fs::metadata(path)?.len();
    let mut l = Listing { path: path.to_path_buf(), format: Some(fmt), archive_size, ..Default::default() };
    match fmt {
        Format::Zip => list_zip(path, enc, &mut l)?,
        Format::SevenZ => list_7z(path, password, &mut l)?,
        #[cfg(feature = "rar")]
        Format::Rar => list_rar(path, password, &mut l)?,
        #[cfg(not(feature = "rar"))]
        Format::Rar => return Err(Error::Unsupported("RAR (this build has no UnRAR)".into())),
        f if f.is_tar() => list_tar(path, f, &mut l)?,
        f => list_single(path, f, &mut l),
    }
    Ok(l)
}

// ---- ZIP ----------------------------------------------------------------------------------------

pub(crate) fn zip_err(e: zip::result::ZipError) -> Error {
    use zip::result::ZipError as Z;
    match e {
        Z::InvalidPassword => Error::WrongPassword,
        Z::Io(e) => Error::Io(e.to_string()),
        Z::InvalidArchive(m) => Error::Corrupt(m.into_owned()),
        Z::UnsupportedArchive(m) if m.contains("assword") => Error::PasswordNeeded,
        Z::UnsupportedArchive(m) => Error::Unsupported(m.to_owned()),
        Z::CompressionMethodNotSupported(m) => Error::Unsupported(format!("compression method {m}")),
        other => Error::Corrupt(other.to_string()),
    }
}

pub(crate) fn open_zip(path: &Path) -> Result<zip::ZipArchive<BufReader<File>>, Error> {
    zip::ZipArchive::new(BufReader::new(File::open(path)?)).map_err(zip_err)
}

/// The legacy encoding to use for a ZIP's byte names (`Auto` resolved).
pub(crate) fn zip_encoding(z: &zip::ZipArchive<BufReader<File>>, enc: NameEncoding) -> NameEncoding {
    match enc {
        NameEncoding::Auto => names::guess((0..z.len()).filter_map(|i| z.by_index_data(i).ok()).map(|e| e.name_raw().to_vec()).collect::<Vec<_>>().iter().map(Vec::as_slice), names::system_is_arabic()),
        e => e,
    }
}

pub(crate) fn zip_time(dt: Option<zip::DateTime>) -> Option<SystemTime> {
    let d = dt?;
    wintime::from_local(wintime::Local { year: d.year(), month: d.month(), day: d.day(), hour: d.hour(), minute: d.minute(), second: d.second() })
}

fn list_zip(path: &Path, enc: NameEncoding, l: &mut Listing) -> Result<(), Error> {
    let z = open_zip(path)?;
    let legacy = zip_encoding(&z, enc);
    let mut any_legacy = false;
    for i in 0..z.len() {
        let e = z.by_index_data(i).map_err(zip_err)?;
        let raw = e.name_raw();
        if !raw.is_ascii() && std::str::from_utf8(raw).is_err() {
            any_legacy = true;
        }
        let path = norm(&names::decode(raw, false, legacy));
        if path.is_empty() {
            continue;
        }
        l.entries.push(Entry {
            is_dir: e.is_dir(),
            size: if e.is_dir() { 0 } else { e.size() },
            size_known: true,
            packed: (!e.is_dir()).then(|| e.compressed_size()),
            modified: zip_time(e.last_modified()),
            encrypted: e.encrypted(),
            link: e.is_symlink(),
            path,
        });
    }
    l.legacy_names = any_legacy.then_some(legacy);
    Ok(())
}

// ---- 7z -----------------------------------------------------------------------------------------

pub(crate) fn sz_err(e: sevenz_rust2::Error, have_password: bool) -> Error {
    use sevenz_rust2::Error as S;
    match e {
        S::PasswordRequired => {
            if have_password {
                Error::WrongPassword
            } else {
                Error::PasswordNeeded
            }
        }
        S::MaybeBadPassword(_) => Error::WrongPassword,
        S::ChecksumVerificationFailed | S::NextHeaderCrcMismatch if have_password => Error::WrongPassword,
        S::Io(e, m) => {
            if have_password && e.kind() == std::io::ErrorKind::InvalidData {
                Error::WrongPassword
            } else {
                Error::Io(format!("{e} {m}").trim().to_owned())
            }
        }
        S::FileOpen(e, p) => Error::Io(format!("{p}: {e}")),
        S::UnsupportedCompressionMethod(m) => Error::Unsupported(m),
        S::Unsupported(m) => Error::Unsupported(m.into_owned()),
        S::BadSignature(_) => Error::NotArchive,
        other => {
            if have_password {
                // Header decryption with a wrong key yields garbage the parser rejects.
                Error::WrongPassword
            } else {
                Error::Corrupt(other.to_string())
            }
        }
    }
}

pub(crate) fn sz_password(pw: Option<&str>) -> sevenz_rust2::Password {
    match pw {
        Some(p) if !p.is_empty() => sevenz_rust2::Password::new(p),
        _ => sevenz_rust2::Password::empty(),
    }
}

/// Reparse-point attribute, or a Unix symlink mode in 7-Zip's high word.
pub(crate) fn attr_is_link(attr: u32, has: bool) -> bool {
    has && (attr & 0x400 != 0 || (attr & 0x8000 != 0 && (attr >> 16) & 0xF000 == 0xA000))
}

fn list_7z(path: &Path, password: Option<&str>, l: &mut Listing) -> Result<(), Error> {
    let have = password.is_some_and(|p| !p.is_empty());
    let a = match sevenz_rust2::Archive::open_with_password(path, &sz_password(password)) {
        Ok(a) => a,
        Err(e) => return Err(sz_err(e, have)),
    };
    // Headers needed the password: names are encrypted.
    if have {
        l.encrypted_names = sevenz_rust2::Archive::open(path).is_err();
    }
    l.solid = a.is_solid;
    for (i, f) in a.files.iter().enumerate() {
        if f.is_anti_item {
            continue;
        }
        let p = norm(&f.name);
        if p.is_empty() {
            continue;
        }
        l.entries.push(Entry {
            is_dir: f.is_directory,
            size: f.size,
            size_known: true,
            packed: (f.compressed_size > 0).then_some(f.compressed_size),
            modified: if f.has_last_modified_date { wintime::from_nt(u64::from(f.last_modified_date)) } else { None },
            encrypted: a.is_file_encrypted(i),
            link: attr_is_link(f.windows_attributes, f.has_windows_attributes),
            path: p,
        });
    }
    Ok(())
}

// ---- RAR ----------------------------------------------------------------------------------------

#[cfg(feature = "rar")]
pub(crate) fn rar_err(e: unrar::error::UnrarError, have_password: bool) -> Error {
    use unrar::error::Code;
    match e.code {
        Code::MissingPassword => {
            if have_password {
                Error::WrongPassword
            } else {
                Error::PasswordNeeded
            }
        }
        Code::BadPassword => Error::WrongPassword,
        Code::BadData if have_password => Error::WrongPassword,
        Code::UnknownFormat => Error::Unsupported("RAR".into()),
        Code::BadArchive => Error::NotArchive,
        Code::EOpen => Error::Io(format!("{e}")),
        Code::ECreate | Code::EWrite | Code::EClose | Code::ERead => Error::Io(format!("{e}")),
        _ => Error::Corrupt(format!("{e}")),
    }
}

/// DOS date/time packed as RAR's `FileTime` (date in the high word).
#[cfg(feature = "rar")]
pub(crate) fn rar_time(t: u32) -> Option<SystemTime> {
    wintime::from_dos((t >> 16) as u16, (t & 0xFFFF) as u16)
}

#[cfg(feature = "rar")]
pub(crate) fn rar_is_link(attr: u32) -> bool {
    // Windows reparse point, or a Unix mode with S_IFLNK (archives made on Unix).
    attr & 0x400 != 0 || attr & 0xF000 == 0xA000
}

#[cfg(feature = "rar")]
fn list_rar(path: &Path, password: Option<&str>, l: &mut Listing) -> Result<(), Error> {
    let have = password.is_some_and(|p| !p.is_empty());
    let arc = match password {
        Some(p) if !p.is_empty() => unrar::Archive::with_password(path, p.as_bytes()),
        _ => unrar::Archive::new(path),
    };
    l.multi_volume = arc.is_multipart();
    let open = arc.open_for_listing().map_err(|e| rar_err(e, have))?;
    l.solid = open.is_solid();
    l.encrypted_names = open.has_encrypted_headers();
    for h in open {
        let h = h.map_err(|e| rar_err(e, have))?;
        let p = norm(&h.filename.to_string_lossy());
        if p.is_empty() {
            continue;
        }
        l.entries.push(Entry {
            is_dir: h.is_directory(),
            size: if h.is_directory() { 0 } else { h.unpacked_size },
            size_known: true,
            packed: None,
            modified: rar_time(h.file_time),
            encrypted: h.is_encrypted() || l.encrypted_names,
            link: rar_is_link(h.file_attr),
            path: p,
        });
    }
    Ok(())
}

// ---- tar ----------------------------------------------------------------------------------------

/// Decode a tar name (UTF-8, else Windows-1256 when it reads as Arabic, else CP437).
pub(crate) fn tar_name(raw: &[u8]) -> String {
    let legacy = if std::str::from_utf8(raw).is_ok() { NameEncoding::Cp437 } else { names::guess([raw], names::system_is_arabic()) };
    names::decode(raw, false, legacy)
}

pub(crate) fn tar_kind(t: tar::EntryType) -> Option<(bool, bool)> {
    use tar::EntryType as T;
    // (is_dir, is_link); None = special file (device, fifo) or metadata.
    match t {
        T::Regular | T::Continuous | T::GNUSparse => Some((false, false)),
        T::Directory => Some((true, false)),
        T::Symlink | T::Link => Some((false, true)),
        _ => None,
    }
}

fn list_tar(path: &Path, fmt: Format, l: &mut Listing) -> Result<(), Error> {
    let r = stream::open_stream(path, fmt.stream().unwrap_or(format::Stream::None))?;
    let mut a = tar::Archive::new(r);
    let entries = a.entries().map_err(|e| Error::Corrupt(e.to_string()))?;
    for e in entries {
        let e = e.map_err(|e| Error::Corrupt(e.to_string()))?;
        let Some((is_dir, link)) = tar_kind(e.header().entry_type()) else { continue };
        let p = norm(&tar_name(&e.path_bytes()));
        if p.is_empty() {
            continue;
        }
        l.entries.push(Entry {
            is_dir,
            size: if is_dir { 0 } else { e.size() },
            size_known: true,
            packed: None,
            modified: e.header().mtime().ok().filter(|t| *t > 0).map(|t| std::time::UNIX_EPOCH + std::time::Duration::from_secs(t)),
            encrypted: false,
            link,
            path: p,
        });
    }
    Ok(())
}

// ---- single compressed file ----------------------------------------------------------------------

/// The one entry name of a `.gz` / `.xz` / `.bz2` / `.zst` file: the gzip header's name (file
/// name part only) or the archive name without the extension.
pub(crate) fn single_name(path: &Path, fmt: Format) -> String {
    if fmt == Format::Gz {
        if let Some(n) = stream::gzip_name(path) {
            let n = n.replace('\\', "/");
            let last = n.rsplit('/').next().unwrap_or("").to_owned();
            if crate::safety::safe_relative(&last).is_ok() {
                return last;
            }
        }
    }
    let b = format::base_name(path);
    if b.is_empty() {
        "file".into()
    } else {
        b
    }
}

fn list_single(path: &Path, fmt: Format, l: &mut Listing) {
    let size = if fmt == Format::Gz { stream::gzip_isize(path) } else { None };
    l.entries.push(Entry {
        path: single_name(path, fmt),
        is_dir: false,
        size: size.unwrap_or(0),
        size_known: size.is_some(),
        packed: Some(l.archive_size),
        modified: std::fs::metadata(path).and_then(|m| m.modified()).ok(),
        encrypted: false,
        link: false,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_and_norm() {
        let sel = vec!["a/b".to_string()];
        assert!(selected("a/b", &sel));
        assert!(selected("a/b/c.txt", &sel));
        assert!(!selected("a/bc.txt", &sel));
        assert!(!selected("a", &sel));
        assert!(selected("x", &[]));
        assert_eq!(norm(r".\a\b\"), "a/b");
        assert_eq!(norm("./././x/"), "x");
    }
}
