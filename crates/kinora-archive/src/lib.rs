//! # kinora-archive
//!
//! Archives for the Kinora hub ("Archives" tool) and the Explorer menu (logic only; the GPUI view
//! is `app/src/tools/archives.rs`).
//!
//! | Module | What |
//! |---|---|
//! | [`format`] | formats, detection (magic bytes, tar inside compression streams), base names |
//! | [`list`] | entries of an archive: path, size, packed size, date, encrypted, link |
//! | [`extract`] | extraction with progress, cancel, overwrite questions, password, bomb guard |
//! | [`create`] | new ZIP (Deflate, AES-256), 7z (LZMA2, AES-256, encrypted names), TAR.GZ, TAR.ZST |
//! | [`preview`] | one entry into memory (text / image preview) without extracting the rest |
//! | [`safety`] | entry name → safe relative path (zip-slip), links, zip-bomb limits |
//! | [`names`] | ZIP / tar byte names: UTF-8, CP437, Arabic Windows-1256 |
//! | [`job`] | one-at-a-time background queue (low priority) the view and Explorer requests use |
//!
//! Reading: ZIP, 7z, RAR 4/5 (UnRAR, extraction only), TAR, TAR.GZ/XZ/BZ2/ZST, GZ, XZ, BZ2, ZST.
//! Writing: ZIP, 7z, TAR.GZ, TAR.ZST. RAR cannot be created (proprietary format).
//!
//! RAR support (`rar` feature, on by default) links RARLAB's UnRAR source through the `unrar`
//! crate. Its licence: "UnRAR source code may be used in any software to handle RAR archives
//! without limitations free of charge, but cannot be used to develop RAR (WinRAR) compatible
//! archiver and to re-create RAR compression algorithm, which is proprietary." Kinora only
//! extracts RAR. That restriction is not compatible with the GPL family, so Kinora's COPYRIGHT
//! file grants the additional permission (AGPL section 7) to combine Kinora with UnRAR; a build
//! without the `rar` feature contains no UnRAR code at all.
//!
//! Extraction never follows or creates links, never writes outside the chosen folder, never
//! overwrites without asking ([`extract::Ask`]), and writes each file to a temporary name first
//! (a cancelled or failed file leaves nothing half-written behind).
#![warn(missing_docs)]

pub mod create;
pub mod extract;
pub mod format;
pub mod job;
pub mod list;
pub mod names;
pub mod preview;
pub mod safety;
pub mod signal;
pub mod stream;
pub mod wintime;

pub use format::Format;
pub use list::{list, Entry, Listing};

// UnRAR's `GetRnd` (crypt.cpp) calls CryptGenRandom & co. from advapi32, which `unrar_sys`
// does not link itself.
#[cfg(all(feature = "rar", windows))]
#[link(name = "advapi32")]
unsafe extern "system" {}

/// Changes of the job queue and of pending requests; the GPUI view waits on it (no polling).
pub static SIGNAL: signal::Signal = signal::Signal::new();

/// What went wrong (English text through [`Error::english`]; the view translates it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The archive (or some entries) needs a password and none was given.
    PasswordNeeded,
    /// The password is wrong.
    WrongPassword,
    /// Stopped by the user.
    Cancelled,
    /// Not an archive Kinora can open.
    NotArchive,
    /// The format variant is not supported (English detail).
    Unsupported(String),
    /// Damaged data (English detail from the library).
    Corrupt(String),
    /// Reading / writing failed (detail).
    Io(String),
}

impl Error {
    /// English message (fixed text; the detail, if any, is in [`Error::detail`]).
    pub fn english(&self) -> &'static str {
        match self {
            Error::PasswordNeeded => "This archive needs a password.",
            Error::WrongPassword => "The password is wrong.",
            Error::Cancelled => "Stopped.",
            Error::NotArchive => "This is not an archive Kinora can open.",
            Error::Unsupported(_) => "This kind of archive is not supported:",
            Error::Corrupt(_) => "The archive is damaged:",
            Error::Io(_) => "Could not read or write a file:",
        }
    }

    /// Detail (library message, path) for the message.
    pub fn detail(&self) -> Option<&str> {
        match self {
            Error::Unsupported(s) | Error::Corrupt(s) | Error::Io(s) => Some(s),
            _ => None,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.detail() {
            Some(d) => write!(f, "{} {d}", self.english()),
            None => f.write_str(self.english()),
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e.to_string())
    }
}

/// Run `f` with this thread at background priority (low CPU and I/O priority), restoring the
/// normal priority afterwards. Every archive operation of the view goes through it.
#[cfg(not(windows))]
pub fn low_priority<T>(f: impl FnOnce() -> T) -> T {
    // macOS: utility QoS would need pthread_set_qos_class_self_np; archives run on their own
    // worker threads already, so just run.
    f()
}

/// See the macOS version above.
#[cfg(windows)]
pub fn low_priority<T>(f: impl FnOnce() -> T) -> T {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END};
    let began = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) }.is_ok();
    let r = f();
    if began {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END);
        }
    }
    r
}

/// Is `path` an archive Kinora opens (by its name: cheap, for menus and "Open with")?
pub fn is_archive(path: &str) -> bool {
    format::is_archive_name(std::path::Path::new(path))
}

/// Paths of a hub route like `archive-here:C:\a.zip|C:\b.7z` (`None` when `id` does not start
/// with `prefix:`).
pub fn route_paths(id: &str, prefix: &str) -> Option<Vec<std::path::PathBuf>> {
    let rest = id.strip_prefix(prefix)?.strip_prefix(':')?;
    Some(rest.split('|').map(str::trim).filter(|p| !p.is_empty()).map(std::path::PathBuf::from).collect())
}
