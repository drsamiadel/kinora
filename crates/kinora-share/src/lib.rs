//! # kinora-share
//!
//! "Send to phone": a tiny HTTP server on the local network that the phone opens by scanning a
//! QR code. LAN only (bound to one private address, peers outside the subnet refused), random
//! port, a 128-bit random token in every URL, only the files listed explicitly, automatic stop
//! after [`keys::MINUTES`] or when the window closes. Optional "receive from phone" uploads into
//! `Downloads\From phone` with a size limit. Windows Firewall is checked and, on request, a
//! scoped rule is added by a one-time elevated helper ([`firewall::cli`]).
//!
//! | Module | What |
//! |---|---|
//! | [`server`] | listener, routes, file / range / zip / upload handling, status, auto-stop |
//! | [`http`] | request parsing, `Range`, percent-encoding, content types, safe names |
//! | [`zip`] | streamed stored zip with exact length, ZIP64 when needed |
//! | [`page`] | the mobile page (Arabic / English / Turkish) |
//! | [`token`] | random token, URL |
//! | [`net`] | LAN adapter choice, network category (public / private) |
//! | [`firewall`] | firewall state, elevated rule helper |
//! | [`qr`] | QR code bitmap |
//! | [`module`] | Settings page "Send to phone" |
#![warn(missing_docs)]

pub mod firewall;
pub mod http;
pub mod module;
pub mod net;
pub mod page;
pub mod qr;
pub mod server;
pub mod token;
pub mod zip;

use std::path::PathBuf;

use kinora_shell_core::{settings, Module};

pub use firewall::cli;
pub use server::{Options, Server, Status};

/// Settings keys.
pub mod keys {
    /// Minutes before a share stops by itself (default 10).
    pub const MINUTES: &str = "share.minutes";
    /// Let the phone send files to the PC by default (default off).
    pub const UPLOAD: &str = "share.upload";
    /// Largest file the phone may send, MB (default 2048).
    pub const MAX_UPLOAD_MB: &str = "share.maxUploadMb";
    /// Folder for received files (empty = `Downloads\From phone`).
    pub const FOLDER: &str = "share.folder";
}

/// Settings page title.
pub const PAGE: &str = "Send to phone";

/// `Downloads\From phone`, or `share.folder`.
pub fn upload_dir() -> PathBuf {
    let s = settings::get_str(keys::FOLDER, "");
    if !s.trim().is_empty() {
        return PathBuf::from(s.trim());
    }
    downloads().join("From phone")
}

/// The user's Downloads folder.
#[cfg(not(windows))]
pub fn downloads() -> PathBuf {
    kinora_shell_core::util::downloads_dir()
}

/// The user's Downloads folder.
#[cfg(windows)]
pub fn downloads() -> PathBuf {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    // SAFETY: the returned string is freed after copying.
    unsafe {
        if let Ok(p) = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None) {
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const _));
            if let Some(s) = s {
                return PathBuf::from(s);
            }
        }
    }
    std::env::var("USERPROFILE").map(|h| PathBuf::from(h).join("Downloads")).unwrap_or_else(|_| std::env::temp_dir())
}

/// Minutes from Settings (1–120).
pub fn minutes() -> u32 {
    settings::get_num(keys::MINUTES, 10.0).round().clamp(1.0, 120.0) as u32
}

/// Upload limit in bytes from Settings.
pub fn max_upload() -> u64 {
    settings::get_num(keys::MAX_UPLOAD_MB, 2048.0).clamp(1.0, 102_400.0) as u64 * 1024 * 1024
}

/// This PC's name for the page title.
pub fn host_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into())
}

/// Options for a share of `files` on `lan` with the Settings values.
pub fn options(files: Vec<PathBuf>, lan: &net::Lan, upload: bool) -> Options {
    Options {
        files,
        upload,
        upload_dir: upload_dir(),
        max_upload: max_upload(),
        minutes: minutes(),
        ip: lan.ip,
        prefix: lan.prefix,
        lang: kinora_shell_core::i18n::code().to_owned(),
        host: host_name(),
    }
}

/// Shell-thread modules of this crate.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(module::ShareModule)]
}
