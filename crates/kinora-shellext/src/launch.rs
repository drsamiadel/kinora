//! Start `kinora.exe --explorer <action> …` for a clicked item. The extension has the whole
//! selection at once, so it passes `--complete <paths…>` (no gathering of a multi-process burst
//! as with the classic verbs), or `--list <file>` when the command line would be too long.

use std::path::{Path, PathBuf};

use crate::ids::{COMPLETE_ARG, LIST_ARG, LIST_PREFIX, MAX_CMDLINE};

/// Quote one argument for `CommandLineToArgvW` / the Rust runtime (MSVC rules).
pub fn quote(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '\n', '\u{b}', '"']) {
        return a.to_owned();
    }
    let mut r = String::from("\"");
    let mut bs = 0usize;
    for c in a.chars() {
        if c == '\\' {
            bs += 1;
            continue;
        }
        if c == '"' {
            r.extend(std::iter::repeat_n('\\', bs * 2 + 1));
        } else {
            r.extend(std::iter::repeat_n('\\', bs));
        }
        bs = 0;
        r.push(c);
    }
    r.extend(std::iter::repeat_n('\\', bs * 2));
    r.push('"');
    r
}

/// Full command line with the paths inline; `None` when it is longer than [`MAX_CMDLINE`].
pub fn inline_command(exe: &str, action: &str, paths: &[String]) -> Option<String> {
    let mut s = format!("{} --explorer {} {COMPLETE_ARG}", quote(exe), quote(action));
    for p in paths {
        s.push(' ');
        s.push_str(&quote(p));
    }
    (s.encode_utf16().count() < MAX_CMDLINE).then_some(s)
}

/// Command line that reads the paths from `list`.
pub fn list_command(exe: &str, action: &str, list: &str) -> String {
    format!("{} --explorer {} {LIST_ARG} {}", quote(exe), quote(action), quote(list))
}

/// Text of a list file (one path per line, UTF-8; the batch-file format of the classic menu).
pub fn list_text(paths: &[String]) -> String {
    paths.iter().map(|p| format!("{p}\n")).collect()
}

/// Write a list file into `<data>\explorer\`.
pub fn write_list(data: &Path, paths: &[String]) -> std::io::Result<PathBuf> {
    let dir = data.join("explorer");
    std::fs::create_dir_all(&dir)?;
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let f = dir.join(format!("{LIST_PREFIX}{}-{nanos}.txt", std::process::id()));
    std::fs::write(&f, list_text(paths))?;
    Ok(f)
}

/// The command line for `action` on `paths` (writes a list file when needed).
pub fn command(exe: &Path, action: &str, paths: &[String]) -> std::io::Result<String> {
    let exe_s = exe.to_string_lossy();
    if let Some(c) = inline_command(&exe_s, action, paths) {
        return Ok(c);
    }
    let data = crate::config::data_dir().ok_or_else(|| std::io::Error::other("no data folder"))?;
    let list = write_list(&data, paths)?;
    Ok(list_command(&exe_s, action, &list.to_string_lossy()))
}

/// Start the process (no handles inherited, nothing waited for).
#[cfg(windows)]
pub fn spawn(exe: &Path, cmdline: &str) -> windows::core::Result<()> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW};

    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let app = wide(&exe.to_string_lossy());
    let dir = wide(&exe.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default());
    let mut cmd = wide(cmdline);
    let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, ..Default::default() };
    let mut pi = PROCESS_INFORMATION::default();
    unsafe {
        CreateProcessW(
            PCWSTR(app.as_ptr()),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            false,
            PROCESS_CREATION_FLAGS(0),
            None,
            PCWSTR(dir.as_ptr()),
            &si,
            &mut pi,
        )?;
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(quote(r"C:\a\b.txt"), r"C:\a\b.txt");
        assert_eq!(quote(r"C:\"), r"C:\");
        assert_eq!(quote(r"C:\my folder\"), r#""C:\my folder\\""#);
        assert_eq!(quote(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quote(""), r#""""#);
        assert_eq!(quote(r"C:\سامي\ملف 1.pdf"), r#""C:\سامي\ملف 1.pdf""#);
    }

    #[test]
    fn inline_and_list() {
        let exe = r"C:\Program Files\Kinora\kinora.exe";
        let c = inline_command(exe, "rename", &[r"C:\a b\x.txt".into(), r"D:\".into()]).unwrap();
        assert_eq!(c, r#""C:\Program Files\Kinora\kinora.exe" --explorer rename --complete "C:\a b\x.txt" D:\"#);
        let many: Vec<String> = (0..2000).map(|i| format!(r"C:\Users\someone\Pictures\holiday photo {i:05}.jpg")).collect();
        assert!(inline_command(exe, "images", &many).is_none(), "too long for one command line");
        assert_eq!(list_command(exe, "images", r"C:\Users\x\AppData\Roaming\Kinora\explorer\list-1-2.txt"), r#""C:\Program Files\Kinora\kinora.exe" --explorer images --list C:\Users\x\AppData\Roaming\Kinora\explorer\list-1-2.txt"#);
        assert_eq!(list_text(&["a".into(), "ب c".into()]), "a\nب c\n");
    }

    #[test]
    fn list_file_written_under_explorer() {
        let d = std::env::temp_dir().join(format!("kinora-shellext-list-{}", std::process::id()));
        let f = write_list(&d, &[r"C:\x".into()]).unwrap();
        assert_eq!(f.parent().unwrap(), d.join("explorer"));
        assert!(f.file_name().unwrap().to_string_lossy().starts_with(LIST_PREFIX));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "C:\\x\n");
        let _ = std::fs::remove_dir_all(&d);
    }
}
