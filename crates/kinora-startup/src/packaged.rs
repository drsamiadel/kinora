//! Store / packaged apps' startup tasks (`windows.startupTask` in the app manifest). Their state
//! lives where Task Manager and Settings › Apps › Startup keep it:
//! `HKCU\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\SystemAppData\<family>\<taskId>`,
//! DWORD `State`: 0 disabled (default), 1 disabled by the user, 2 enabled, 3 disabled by policy,
//! 4 enabled by policy. `StartupTask.GetForCurrentPackageAsync` only works from inside the
//! package itself, so the registry is the documented-behaviour route for other packages.

use std::path::PathBuf;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Storage::Packaging::Appx::{GetPackagePathByFullName, GetPackagesByPackageFamily};
use windows::Win32::UI::Shell::SHLoadIndirectString;

use crate::boot::attr_in;
use crate::util::{from_wide, wide, Hive, Key};

/// Registry folder with the per-package startup task states.
pub const APPDATA_KEY: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\SystemAppData";

/// `State` value meaning "enabled".
pub const STATE_ENABLED: u32 = 2;
/// `State` value meaning "disabled by the user".
pub const STATE_DISABLED_BY_USER: u32 = 1;

/// One packaged startup task.
#[derive(Clone, Debug, Default)]
pub struct PkgTask {
    /// Package family name.
    pub family: String,
    /// `TaskId` from the manifest.
    pub task_id: String,
    /// `State` (see the module docs).
    pub state: u32,
    /// Display name (task or app).
    pub name: String,
    /// Publisher display name.
    pub publisher: String,
    /// Program (absolute when the package was found).
    pub exe: String,
}

impl PkgTask {
    /// Enabled (by the user or policy)?
    pub fn enabled(&self) -> bool {
        matches!(self.state, 2 | 4)
    }
    /// Can the user switch it (not set by policy)?
    pub fn user_can_toggle(&self) -> bool {
        self.state <= 2
    }
}

/// Registry key (under HKCU) of a task's state.
pub fn state_key(family: &str, task_id: &str) -> String {
    format!("{APPDATA_KEY}\\{family}\\{task_id}")
}

/// Every packaged startup task of the current user.
pub fn list() -> Vec<PkgTask> {
    let mut out = Vec::new();
    let Some(root) = Key::open(Hive::Hkcu.hkey(), APPDATA_KEY, false) else { return out };
    for family in root.subkeys() {
        let Some(fk) = Key::open(Hive::Hkcu.hkey(), &format!("{APPDATA_KEY}\\{family}"), false) else { continue };
        let tasks: Vec<(String, u32)> = fk
            .subkeys()
            .into_iter()
            .filter_map(|t| Key::open(Hive::Hkcu.hkey(), &state_key(&family, &t), false).and_then(|k| k.dword("State")).map(|s| (t, s)))
            .collect();
        if tasks.is_empty() {
            continue;
        }
        let pkg = package(&family);
        for (task_id, state) in tasks {
            let mut t = PkgTask { family: family.clone(), task_id: task_id.clone(), state, ..Default::default() };
            if let Some((full, dir, manifest)) = &pkg {
                let pkg_name = family.split('_').next().unwrap_or(&family).to_string();
                let app = tag_text(manifest, "DisplayName").map(|s| resolve(&s, full, &pkg_name)).unwrap_or_default();
                t.publisher = tag_text(manifest, "PublisherDisplayName").map(|s| resolve(&s, full, &pkg_name)).unwrap_or_default();
                if let Some((task_name, exe)) = startup_task(manifest, &task_id) {
                    t.name = resolve(&task_name, full, &pkg_name);
                    if !exe.is_empty() {
                        t.exe = dir.join(exe.replace('/', "\\")).to_string_lossy().to_string();
                    }
                }
                if t.name.is_empty() || t.name.starts_with("ms-resource") {
                    t.name = app;
                }
            } else if !is_startup_task_id(&task_id) {
                continue; // not a startup task we can identify
            }
            if t.name.is_empty() {
                t.name = family.split('_').next().unwrap_or(&family).to_string();
            }
            out.push(t);
        }
    }
    out
}

fn is_startup_task_id(id: &str) -> bool {
    let l = id.to_ascii_lowercase();
    l.contains("startup") || l.contains("autorun") || l.contains("autostart")
}

/// (full name, install folder, manifest text) of the first installed package of a family.
fn package(family: &str) -> Option<(String, PathBuf, String)> {
    let f = wide(family);
    unsafe {
        let mut count = 0u32;
        let mut len = 0u32;
        let _ = GetPackagesByPackageFamily(PCWSTR(f.as_ptr()), &mut count, None, &mut len, None);
        if count == 0 || len == 0 {
            return None;
        }
        let mut names = vec![PWSTR::null(); count as usize];
        let mut buf = vec![0u16; len as usize];
        if GetPackagesByPackageFamily(PCWSTR(f.as_ptr()), &mut count, Some(names.as_mut_ptr()), &mut len, Some(PWSTR(buf.as_mut_ptr()))).0 != 0 {
            return None;
        }
        let full = names.first()?.to_string().ok()?;
        let fw = wide(&full);
        let mut plen = 0u32;
        let _ = GetPackagePathByFullName(PCWSTR(fw.as_ptr()), &mut plen, None);
        if plen == 0 {
            return None;
        }
        let mut pbuf = vec![0u16; plen as usize];
        if GetPackagePathByFullName(PCWSTR(fw.as_ptr()), &mut plen, Some(PWSTR(pbuf.as_mut_ptr()))).0 != 0 {
            return None;
        }
        let dir = PathBuf::from(from_wide(&pbuf));
        let manifest = std::fs::read(dir.join("AppxManifest.xml")).ok().map(|b| String::from_utf8_lossy(&b).into_owned())?;
        Some((full, dir, manifest))
    }
}

/// Text of the first `<…:tag>` / `<tag>` element.
fn tag_text(xml: &str, tag: &str) -> Option<String> {
    let mut from = 0;
    while let Some(i) = xml[from..].find(tag) {
        let at = from + i;
        from = at + tag.len();
        let lt = xml[..at].rfind('<')?;
        let between = &xml[lt + 1..at];
        if !(between.is_empty() || between.ends_with(':')) || between.contains(['/', ' ', '>']) {
            continue;
        }
        let rest = &xml[from..];
        if !rest.starts_with('>') {
            continue;
        }
        let end = rest.find('<')?;
        return Some(rest[1..end].trim().to_string());
    }
    None
}

/// (DisplayName, Executable) of the `StartupTask` with `TaskId="id"`.
pub fn startup_task(xml: &str, id: &str) -> Option<(String, String)> {
    let mut from = 0;
    while let Some(i) = xml[from..].find("StartupTask ") {
        let at = from + i;
        from = at + 12;
        let end = at + xml[at..].find('>')?;
        let tag = &xml[at..end];
        if attr_in(tag, "TaskId").as_deref() != Some(id) {
            continue;
        }
        let name = attr_in(tag, "DisplayName").unwrap_or_default();
        // The Executable sits on the enclosing <…:Extension Category="windows.startupTask" …>.
        let ext_start = xml[..at].rfind("Extension ").unwrap_or(0);
        let ext_end = ext_start + xml[ext_start..].find('>').unwrap_or(0);
        let mut exe = attr_in(&xml[ext_start..ext_end], "Executable").unwrap_or_default();
        if exe.is_empty() {
            // Otherwise the startup task runs the app's own executable.
            if let Some(app) = xml[..at].rfind("<Application ") {
                let end = app + xml[app..].find('>').unwrap_or(0);
                exe = attr_in(&xml[app..end], "Executable").unwrap_or_default();
            }
        }
        return Some((name, exe));
    }
    None
}

/// Resolve an `ms-resource:` string of a package.
fn resolve(s: &str, full: &str, pkg_name: &str) -> String {
    let Some(rest) = s.strip_prefix("ms-resource:") else { return s.to_string() };
    let uri = if rest.starts_with("//") {
        format!("ms-resource:{rest}")
    } else if let Some(r) = rest.strip_prefix('/') {
        format!("ms-resource://{pkg_name}/{r}")
    } else {
        format!("ms-resource://{pkg_name}/resources/{rest}")
    };
    let src = wide(&format!("@{{{full}?{uri}}}"));
    let mut out = vec![0u16; 512];
    match unsafe { SHLoadIndirectString(PCWSTR(src.as_ptr()), &mut out, None) } {
        Ok(()) => from_wide(&out),
        Err(_) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: &str = r#"<Package><Properties><DisplayName>Spotify Music</DisplayName><PublisherDisplayName>Spotify AB</PublisherDisplayName></Properties>
<Applications><Application><Extensions><uap5:Extension Category="windows.startupTask" Executable="Spotify/Spotify.exe" EntryPoint="Windows.FullTrustApplication"><uap5:StartupTask TaskId="SpotifyStartupTask" Enabled="false" DisplayName="Spotify" /></uap5:Extension></Extensions></Application></Applications></Package>"#;

    #[test]
    fn manifest_parsing() {
        assert_eq!(tag_text(M, "DisplayName").as_deref(), Some("Spotify Music"));
        assert_eq!(tag_text(M, "PublisherDisplayName").as_deref(), Some("Spotify AB"));
        assert_eq!(startup_task(M, "SpotifyStartupTask"), Some(("Spotify".into(), "Spotify/Spotify.exe".into())));
        assert_eq!(startup_task(M, "Other"), None);
    }

    #[test]
    fn listing_never_panics() {
        for t in list() {
            assert!(!t.family.is_empty() && !t.task_id.is_empty());
        }
    }
}
