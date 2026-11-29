//! File-system helpers shared by the tools: unique names, moves that also work across drives,
//! "is this file open in another program", Recycle Bin, natural sort, JSON files in `data_dir()`.

use std::cmp::Ordering;
use std::io;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde::Serialize;
#[cfg(windows)]
use windows::core::PCWSTR;
#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, GENERIC_READ};
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{
    CreateFileW, MoveFileExW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_SYSTEM, FILE_SHARE_MODE, MOVEFILE_COPY_ALLOWED,
    MOVE_FILE_FLAGS, OPEN_EXISTING,
};
#[cfg(windows)]
use windows::Win32::UI::Shell::{
    SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, FO_DELETE,
    SHFILEOPSTRUCTW,
};

/// Human size: `"1.4 GB"`, `"320 MB"`, `"12 KB"`, `"512 B"`.
pub fn fmt_size(b: u64) -> String {
    if b >= 1 << 30 {
        format!("{:.1} GB", b as f64 / 1073741824.0)
    } else if b >= 10 << 20 {
        format!("{:.0} MB", b as f64 / 1048576.0)
    } else if b >= 1 << 20 {
        format!("{:.1} MB", b as f64 / 1048576.0)
    } else if b >= 1024 {
        format!("{:.0} KB", b as f64 / 1024.0)
    } else {
        format!("{b} B")
    }
}

/// Seconds since 1970 (UTC).
pub fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// File name as a `String` (lossless for every valid Windows name).
pub fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
}

/// Windows compares names case-insensitively.
pub fn same_path(a: &Path, b: &Path) -> bool {
    path_key(a) == path_key(b)
}

/// Key for case-insensitive maps of paths.
pub fn path_key(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

/// `dir\name (2).ext`, `(3)`, … the first name that does not exist yet (`p` itself when free).
pub fn unique_path(p: &Path) -> PathBuf {
    if !p.exists() {
        return p.to_path_buf();
    }
    let dir = p.parent().map(Path::to_path_buf).unwrap_or_default();
    let name = file_name(p);
    let (stem, ext) = split_name(&name, false);
    for i in 2..10_000 {
        let n = if ext.is_empty() { format!("{stem} ({i})") } else { format!("{stem} ({i}).{ext}") };
        let c = dir.join(n);
        if !c.exists() {
            return c;
        }
    }
    p.to_path_buf()
}

/// Split a name into stem and extension (`"a.tar.gz"` → `("a.tar", "gz")`). Folders and names
/// like `.gitignore` have no extension.
pub fn split_name(name: &str, is_dir: bool) -> (&str, &str) {
    if is_dir {
        return (name, "");
    }
    match name.rfind('.') {
        Some(0) | None => (name, ""),
        Some(i) => (&name[..i], &name[i + 1..]),
    }
}

/// Rename / move without ever replacing an existing target (`std::fs::rename` would replace a
/// file). `across_drives` lets Windows copy + delete when the target is on another drive.
#[cfg(windows)]
pub fn rename_no_replace(from: &Path, to: &Path, across_drives: bool) -> io::Result<()> {
    let a: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let b: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    let flags = if across_drives { MOVEFILE_COPY_ALLOWED } else { MOVE_FILE_FLAGS(0) };
    unsafe { MoveFileExW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr()), flags) }.map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
}

/// Move a file (also across drives) without replacing an existing target.
pub fn move_file(from: &Path, to: &Path) -> io::Result<()> {
    rename_no_replace(from, to, true)
}
/// Is the file open in another program without sharing (a download being written, a document
/// open in Office, …)? Opens it for reading with no sharing for an instant.
#[cfg(windows)]
pub fn is_in_use(p: &Path) -> bool {
    let w: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
    let r = unsafe { CreateFileW(PCWSTR(w.as_ptr()), GENERIC_READ.0, FILE_SHARE_MODE(0), None, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, None) };
    match r {
        Ok(h) => {
            unsafe {
                let _ = CloseHandle(h);
            }
            false
        }
        Err(e) => e.code() == ERROR_SHARING_VIOLATION.to_hresult() || e.code() == ERROR_LOCK_VIOLATION.to_hresult(),
    }
}

/// Hidden or system file (`desktop.ini`, `Thumbs.db`, …).
#[cfg(windows)]
pub fn is_hidden_or_system(m: &std::fs::Metadata) -> bool {
    m.file_attributes() & (FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0) != 0
}

/// Move paths to the Recycle Bin (no UI except Windows' warning when a drive has no Recycle
/// Bin and the file would be deleted for good). `Ok` when every path went.
#[cfg(windows)]
pub fn recycle(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut list: Vec<u16> = Vec::new();
    for p in paths {
        list.extend(p.as_os_str().encode_wide());
        list.push(0);
    }
    list.push(0);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(list.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOF_WANTNUKEWARNING).0 as u16,
        ..Default::default()
    };
    let r = unsafe { SHFileOperationW(&mut op) };
    if r == 0 && !op.fAnyOperationsAborted.as_bool() {
        Ok(())
    } else {
        Err(format!("Recycle Bin error {r:#x}"))
    }
}

/// Show a file selected in File Explorer.
#[cfg(windows)]
pub fn reveal(p: &Path) {
    let args = format!("/select,\"{}\"", p.display());
    kinora_shell_core::util::open("explorer.exe", &args, false);
}

// ---- macOS / other systems ---------------------------------------------------------------------

/// Rename / move without replacing an existing target; across volumes it copies, then deletes.
#[cfg(not(windows))]
pub fn rename_no_replace(from: &Path, to: &Path, across_drives: bool) -> io::Result<()> {
    if to.exists() {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
    }
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        // EXDEV: another volume.
        Err(e) if across_drives && e.raw_os_error() == Some(18) => {
            if from.is_dir() {
                return Err(e);
            }
            std::fs::copy(from, to)?;
            std::fs::remove_file(from)
        }
        Err(e) => Err(e),
    }
}

/// macOS has no mandatory file locks: a file is never "in use" the way Windows reports it.
#[cfg(not(windows))]
pub fn is_in_use(_p: &Path) -> bool {
    false
}

/// Hidden in Finder (`chflags hidden`). Dot-files are filtered by name where it matters.
#[cfg(not(windows))]
pub fn is_hidden_or_system(m: &std::fs::Metadata) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        const UF_HIDDEN: u32 = 0x8000;
        m.st_flags() & UF_HIDDEN != 0
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = m;
        false
    }
}

/// Move paths to the Trash. `Ok` when every path went.
#[cfg(not(windows))]
pub fn recycle(paths: &[PathBuf]) -> Result<(), String> {
    let failed: Vec<String> = paths.iter().filter(|p| !kinora_shell_core::util::move_to_trash(p)).map(|p| file_name(p)).collect();
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("Could not move to the Trash: {}", failed.join(", ")))
    }
}

/// Show a file selected in Finder.
#[cfg(not(windows))]
pub fn reveal(p: &Path) {
    let _ = kinora_shell_core::util::reveal(p);
}

/// Open a folder (or file) with its default program.
pub fn open(p: &Path) {
    kinora_shell_core::util::open(&p.display().to_string(), "", false);
}

/// Natural order: `"file2" < "file10"`, case-insensitive, any script (Arabic-Indic digits count
/// as digits).
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut x = a.chars().peekable();
    let mut y = b.chars().peekable();
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(c), Some(d)) => {
                if let (Some(_), Some(_)) = (c.to_digit(10).or_else(|| arabic_digit(c)), d.to_digit(10).or_else(|| arabic_digit(d))) {
                    let n1 = take_number(&mut x);
                    let n2 = take_number(&mut y);
                    match n1.cmp(&n2) {
                        Ordering::Equal => continue,
                        o => return o,
                    }
                }
                let (lc, ld) = (c.to_lowercase().next().unwrap_or(c), d.to_lowercase().next().unwrap_or(d));
                match lc.cmp(&ld) {
                    Ordering::Equal => {
                        x.next();
                        y.next();
                    }
                    o => return o,
                }
            }
        }
    }
}

/// Value of an Arabic-Indic (U+0660…) or Eastern Arabic-Indic (U+06F0…) digit.
pub fn arabic_digit(c: char) -> Option<u32> {
    match c as u32 {
        0x0660..=0x0669 => Some(c as u32 - 0x0660),
        0x06F0..=0x06F9 => Some(c as u32 - 0x06F0),
        _ => None,
    }
}

fn take_number(it: &mut std::iter::Peekable<std::str::Chars>) -> u128 {
    let mut n: u128 = 0;
    while let Some(&c) = it.peek() {
        match c.to_digit(10).or_else(|| arabic_digit(c)) {
            Some(d) => {
                n = n.saturating_mul(10).saturating_add(d as u128);
                it.next();
            }
            None => break,
        }
    }
    n
}

/// Read a JSON file (`None` when missing or broken).
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let text = kinora_shell_core::util::read_text(path)?;
    match serde_json::from_str(&text) {
        Ok(v) => Some(v),
        Err(e) => {
            log::warn!("files: {} is broken: {e}", path.display());
            None
        }
    }
}

/// Write a JSON file atomically (creates the folder).
pub fn write_json<T: Serialize>(path: &Path, v: &T) -> io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let text = serde_json::to_string_pretty(v).map_err(io::Error::other)?;
    kinora_shell_core::util::write_atomic(path, text.as_bytes())
}

/// The user's Downloads folder (`%USERPROFILE%\Downloads`).
pub fn downloads_dir() -> PathBuf {
    std::env::var_os("USERPROFILE").map(|u| PathBuf::from(u).join("Downloads")).unwrap_or_else(|| PathBuf::from("Downloads"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order() {
        let mut v = vec!["img10.jpg", "img2.jpg", "Img1.jpg", "صورة ١١", "صورة ٣"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, vec!["Img1.jpg", "img2.jpg", "img10.jpg", "صورة ٣", "صورة ١١"]);
    }

    #[test]
    fn names_and_unique() {
        assert_eq!(split_name("a.tar.gz", false), ("a.tar", "gz"));
        assert_eq!(split_name(".gitignore", false), (".gitignore", ""));
        assert_eq!(split_name("folder.v2", true), ("folder.v2", ""));
        assert_eq!(split_name("تقرير.pdf", false), ("تقرير", "pdf"));
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.txt");
        assert_eq!(unique_path(&p), p);
        std::fs::write(&p, "x").unwrap();
        assert_eq!(unique_path(&p), d.path().join("a (2).txt"));
        assert!(!is_in_use(&p));
        assert_eq!(fmt_size(1536), "2 KB");
    }

    #[cfg(windows)]
    #[test]
    fn open_file_is_in_use() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("busy.bin");
        std::fs::write(&p, "x").unwrap();
        // std opens with FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE by default; a
        // writer without sharing (like a browser writing a download) blocks our exclusive open.
        use std::os::windows::fs::OpenOptionsExt;
        let f = std::fs::File::options().write(true).share_mode(0).open(&p).unwrap();
        assert!(is_in_use(&p));
        drop(f);
        assert!(!is_in_use(&p));
    }
}
