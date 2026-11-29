//! Small helpers shared by every module (macOS / non-Windows version of `util.rs`): data
//! directory, `shell.log`, files, opening things, system appearance.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Instant;

use parking_lot::Mutex;

/// Environment variable that overrides the data directory (keeps a dev copy's settings apart).
pub const DATA_ENV: &str = "KINORA_DATA";

/// Maximum size of `shell.log` before it is rotated to `shell.log.1`.
const LOG_MAX: u64 = 2 * 1024 * 1024;

/// `~/Library/Application Support/Kinora` (or `$KINORA_DATA`), created on first use.
pub fn data_dir() -> PathBuf {
    static DIR: LazyLock<PathBuf> = LazyLock::new(|| {
        let dir = match std::env::var_os(DATA_ENV).filter(|v| !v.is_empty()) {
            Some(d) => PathBuf::from(d),
            None => match std::env::var_os("HOME") {
                Some(h) if cfg!(target_os = "macos") => PathBuf::from(h).join("Library/Application Support/Kinora"),
                Some(h) => std::env::var_os("XDG_CONFIG_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from(h).join(".config"))
                    .join("kinora"),
                None => PathBuf::from("."),
            },
        };
        let _ = std::fs::create_dir_all(&dir);
        dir
    });
    DIR.clone()
}

/// Folder that holds the running executable.
pub fn exe_dir() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_else(|| PathBuf::from("."))
}

/// Path of the shell log (`<data_dir>/shell.log`).
pub fn log_path() -> PathBuf {
    data_dir().join("shell.log")
}

/// Append a time-stamped line to `shell.log` (rotated at 2 MB); also forwards to `log`.
pub fn log(msg: impl AsRef<str>) {
    static LOCK: Mutex<()> = Mutex::new(());
    let msg = msg.as_ref();
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let line = format!("{secs} {msg}\n");
    log::info!(target: "kinora_shell", "{msg}");
    let _g = LOCK.lock();
    let path = log_path();
    if std::fs::metadata(&path).map(|m| m.len() > LOG_MAX).unwrap_or(false) {
        let _ = std::fs::rename(&path, path.with_extension("log.1"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all(line.as_bytes());
    }
}

/// `format!`-style wrapper around [`util::log`](crate::util::log).
#[macro_export]
macro_rules! shell_log {
    ($($t:tt)*) => { $crate::util::log(format!($($t)*)) };
}

/// Monotonic seconds since the first call (for animation timing).
pub fn now() -> f64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_secs_f64()
}

/// Read a UTF-8 text file, stripping a BOM. `None` if missing or unreadable.
pub fn read_text(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    Some(String::from_utf8_lossy(bytes).into_owned())
}

/// Write a file atomically (write `<path>.tmp`, flush, then rename over `path`).
pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// NUL-terminated UTF-16 copy of `s` (kept for API parity with Windows).
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// UTF-16 → `String`, stopping at the first NUL.
pub fn from_wide(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

/// Lower-case copy (Unicode-aware).
pub fn lower(s: &str) -> String {
    s.to_lowercase()
}

/// Open a document, folder, app or URL with the default handler (`open`). `args` are passed
/// to the app (`open --args`); `admin` is ignored (macOS asks for rights itself).
pub fn open(target: &str, args: &str, _admin: bool) -> bool {
    let mut c = std::process::Command::new("/usr/bin/open");
    c.arg(target);
    if !args.trim().is_empty() {
        c.arg("--args").args(args.split_whitespace());
    }
    c.spawn().is_ok()
}

/// Open `dir` in Finder (optionally selecting `select`).
pub fn open_folder_out_of_process(dir: &Path, select: Option<&Path>) -> bool {
    let mut c = std::process::Command::new("/usr/bin/open");
    match select {
        Some(f) => c.arg("-R").arg(f),
        None => c.arg(dir),
    };
    c.spawn().is_ok()
}

/// "Show in Finder": a folder opens, a file is selected in its folder.
pub fn reveal(path: &Path) -> bool {
    if path.is_dir() {
        open_folder_out_of_process(path, None)
    } else {
        open_folder_out_of_process(path.parent().unwrap_or(path), Some(path))
    }
}

/// Is the system in dark mode?
pub fn system_dark() -> bool {
    std::process::Command::new("/usr/bin/defaults")
        .args(["read", "-g", "AppleInterfaceStyle"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().eq_ignore_ascii_case("dark"))
        .unwrap_or(false)
}

/// Accent colour as `0xRRGGBB` (macOS default blue).
pub fn accent_color() -> u32 {
    0x007AFF
}

/// Full-screen detection is not wired up on this platform yet: never full screen.
pub fn foreground_is_fullscreen(_mon: Option<isize>) -> bool {
    false
}

// ---- user folders, local time, Trash (what Windows gets from known folders / GetLocalTime /
// the Recycle Bin) --------------------------------------------------------------------------------

/// The home folder.
pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// `~/Documents`.
pub fn documents_dir() -> PathBuf {
    home_dir().join("Documents")
}

/// `~/Downloads`.
pub fn downloads_dir() -> PathBuf {
    home_dir().join("Downloads")
}

/// `~/Pictures`.
pub fn pictures_dir() -> PathBuf {
    home_dir().join("Pictures")
}

/// `~/Music`.
pub fn music_dir() -> PathBuf {
    home_dir().join("Music")
}

/// Local date and time now: (year, month, day, hour, minute, second, millisecond).
pub fn local_time() -> (u16, u16, u16, u16, u16, u16, u16) {
    use chrono::{Datelike, Local, Timelike};
    let t = Local::now();
    (t.year() as u16, t.month() as u16, t.day() as u16, t.hour() as u16, t.minute() as u16, t.second() as u16, (t.nanosecond() / 1_000_000).min(999) as u16)
}

/// Local UTC offset in minutes (east positive), now.
pub fn utc_offset_minutes() -> i32 {
    chrono::Local::now().offset().local_minus_utc() / 60
}

/// Move a file or folder to the Trash (recoverable). True on success.
pub fn move_to_trash(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    // macOS 15+: /usr/bin/trash puts it in the Trash with "Put Back" support.
    if Path::new("/usr/bin/trash").exists() {
        if let Ok(s) = std::process::Command::new("/usr/bin/trash").arg(path).status() {
            if s.success() && !path.exists() {
                return true;
            }
        }
    }
    // Older systems: move it into ~/.Trash under a free name.
    let trash = home_dir().join(".Trash");
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "item".into());
    let mut dest = trash.join(&name);
    let mut i = 2;
    while dest.exists() {
        dest = trash.join(format!("{name} {i}"));
        i += 1;
    }
    std::fs::rename(path, &dest).is_ok()
}
