//! Installed programs: desktop programs from the `Uninstall` registry keys (machine 64-bit,
//! machine 32-bit, current user) and Store apps of the current user (WinRT `PackageManager`,
//! `Get-AppxPackage` as a fallback). Windows components, updates and driver packages are left
//! out.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use kinora_clean::fsutil::windows_dir;
use kinora_clean::proc;

use crate::reg::{Key, Root};
use crate::sys::expand_env;

/// Desktop program or Store app.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    /// Classic (Win32 / MSI) program.
    #[default]
    Desktop,
    /// Store (MSIX / AppX) app.
    Store,
}

/// One installed program.
#[derive(Clone, Debug, Default)]
pub struct Program {
    /// Unique id (registry location or package full name).
    pub id: String,
    /// Desktop or Store.
    pub kind: Kind,
    /// Display name.
    pub name: String,
    /// Publisher.
    pub publisher: String,
    /// Version.
    pub version: String,
    /// Size in bytes (0 = unknown).
    pub size: u64,
    /// Install date `yyyy-mm-dd` (may be empty).
    pub date: String,
    /// Icon key for the shell icon loader: a file path, or an AUMID for Store apps.
    pub icon: String,
    /// Install folder (may be empty).
    pub location: String,
    /// Official uninstall command.
    pub uninstall: String,
    /// Silent uninstall command (only used on explicit request).
    pub quiet: String,
    /// Registry root of the uninstall entry.
    pub root: Option<Root>,
    /// Uninstall entry key path.
    pub key: String,
    /// Windows Installer product.
    pub msi: bool,
    /// Store package full name.
    pub full_name: String,
    /// Store package family name.
    pub family: String,
    /// Looks like a hardware driver package (no leftover scan, extra warning).
    pub driver: bool,
}

impl Program {
    /// The uninstall entry still exists / the package is still installed.
    pub fn still_installed(&self) -> bool {
        match self.kind {
            Kind::Desktop => self.root.as_ref().is_some_and(|r| Key::open(r, &self.key).is_some()),
            Kind::Store => !self.location.is_empty() && Path::new(&self.location).exists(),
        }
    }
}

/// Same product: same display name and publisher (case-insensitive). Side-by-side versions
/// ("Blender" 4.5 and 5.3) and stale duplicate entries match too.
pub fn same_product(a: &Program, b: &Program) -> bool {
    a.kind == b.kind && a.name.trim().eq_ignore_ascii_case(b.name.trim()) && a.publisher.trim().eq_ignore_ascii_case(b.publisher.trim())
}

fn norm_dir(s: &str) -> String {
    s.trim().trim_matches('"').trim_end_matches('\\').to_ascii_lowercase()
}

/// Where a listed program is in a freshly read list.
#[derive(Clone, Debug)]
pub enum Located {
    /// Its entry (the same key, or the one entry of the same product when the key changed, e.g.
    /// an MSI major upgrade gave it a new product code).
    Found(Program),
    /// No entry for it any more.
    Gone,
    /// Its key is gone and several entries of the same product exist: let the user pick again.
    Ambiguous,
}

/// Find `p` (from an older list) in `current` (just read). Pure.
pub fn locate(p: &Program, current: &[Program]) -> Located {
    if let Some(x) = current.iter().find(|x| x.id == p.id) {
        return Located::Found(x.clone());
    }
    let same: Vec<&Program> = current.iter().filter(|x| same_product(p, x)).collect();
    if !p.location.is_empty() {
        let loc = norm_dir(&p.location);
        let at: Vec<&&Program> = same.iter().filter(|x| norm_dir(&x.location) == loc).collect();
        if at.len() == 1 {
            return Located::Found((*at[0]).clone());
        }
    }
    match same.len() {
        0 => Located::Gone,
        1 => Located::Found(same[0].clone()),
        _ => Located::Ambiguous,
    }
}

/// Other entries of the same product still in `current` (after `p` was removed).
pub fn other_entries<'a>(p: &Program, current: &'a [Program]) -> Vec<&'a Program> {
    current.iter().filter(|x| x.id != p.id && same_product(p, x)).collect()
}

/// Uninstall roots (64-bit view paths).
pub const UNINSTALL_ROOTS: [(Root, &str); 3] = [
    (Root::Hklm, "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall"),
    (Root::Hklm, "SOFTWARE\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall"),
    (Root::Hkcu, "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall"),
];

/// `"C:\x\a.exe",0` → `C:\x\a.exe`.
pub fn icon_path(display_icon: &str) -> String {
    let mut s = display_icon.trim().to_string();
    if let Some(rest) = s.strip_prefix('"') {
        s = rest.split('"').next().unwrap_or("").to_string();
    } else if let Some(i) = s.rfind(',') {
        if s[i + 1..].trim().trim_start_matches('-').bytes().all(|b| b.is_ascii_digit()) {
            s.truncate(i);
        }
    }
    expand_env(s.trim())
}

/// `20250314` → `2025-03-14`.
pub fn fmt_install_date(s: &str) -> String {
    let s = s.trim();
    if s.len() == 8 && s.bytes().all(|b| b.is_ascii_digit()) {
        format!("{}-{}-{}", &s[..4], &s[4..6], &s[6..])
    } else {
        String::new()
    }
}

/// FILETIME-style 100 ns ticks since 1601 → `yyyy-mm-dd`.
pub fn date_from_ticks(ticks: i64) -> String {
    if ticks <= 0 {
        return String::new();
    }
    let days = ticks / 864_000_000_000 - 134_774; // days since 1970-01-01
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}")
}

/// Program file of a command line (`"C:\a b\u.exe" /x`, unquoted paths with spaces, env vars).
pub fn command_exe(cmd: &str) -> (PathBuf, String) {
    let cmd = expand_env(cmd.trim());
    if let Some(rest) = cmd.strip_prefix('"') {
        let (exe, args) = rest.split_once('"').unwrap_or((rest, ""));
        return (PathBuf::from(exe), args.trim().to_string());
    }
    // unquoted: the shortest prefix ending in .exe that exists, else the first token
    let lower = cmd.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find(".exe") {
        let end = from + i + 4;
        let cand = &cmd[..end];
        if (lower[end..].is_empty() || lower[end..].starts_with(' ')) && (Path::new(cand).is_file() || !cand.contains(' ')) {
            return (PathBuf::from(cand), cmd[end..].trim().to_string());
        }
        from = end;
    }
    let (exe, args) = cmd.split_once(' ').unwrap_or((&cmd, ""));
    (PathBuf::from(exe), args.trim().to_string())
}

/// Is `exe` inside the Windows folder (other than msiexec)?
fn windows_tool(exe: &Path) -> bool {
    let e = exe.to_string_lossy().to_ascii_lowercase();
    let w = windows_dir().to_string_lossy().to_ascii_lowercase();
    let name = exe.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if name == "msiexec.exe" || name == "msiexec" {
        return false;
    }
    e.starts_with(&format!("{w}\\")) || (!e.contains('\\') && matches!(name.as_str(), "rundll32.exe" | "rundll32" | "dism.exe" | "pnputil.exe"))
}

fn looks_like_driver(name: &str, publisher: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let p = publisher.to_ascii_lowercase();
    n.contains("driver") || n.contains("chipset") || n.starts_with("intel(r) management engine") || (p.contains("realtek") && n.contains("audio"))
}

/// Desktop programs from the registry.
pub fn list_desktop() -> Vec<Program> {
    let mut out: Vec<Program> = Vec::new();
    for (root, base) in UNINSTALL_ROOTS.iter() {
        let Some(k) = Key::open(root, base) else { continue };
        for sub in k.subkeys() {
            let path = format!("{base}\\{sub}");
            let Some(e) = Key::open(root, &path) else { continue };
            let Some(name) = e.string("DisplayName") else { continue };
            if e.number("SystemComponent") == Some(1) || e.string("ParentKeyName").is_some() {
                continue;
            }
            let rel = e.string("ReleaseType").unwrap_or_default().to_ascii_lowercase();
            if rel.contains("update") || rel.contains("hotfix") {
                continue;
            }
            let lname = name.to_ascii_lowercase();
            if lname.starts_with("windows driver package") || (sub.starts_with("KB") && sub[2..].bytes().all(|b| b.is_ascii_digit())) {
                continue;
            }
            let msi = e.number("WindowsInstaller") == Some(1);
            let is_guid = sub.starts_with('{') && sub.ends_with('}') && sub.len() == 38;
            let mut uninstall = e.string("UninstallString").unwrap_or_default();
            if uninstall.is_empty() && msi && is_guid {
                uninstall = format!("MsiExec.exe /X{sub}");
            }
            if uninstall.is_empty() || e.number("NoRemove") == Some(1) {
                continue;
            }
            let (exe, _) = command_exe(&uninstall);
            if windows_tool(&exe) {
                continue; // Windows components / drivers removed through system tools
            }
            let publisher = e.string("Publisher").unwrap_or_default();
            let version = e.string("DisplayVersion").unwrap_or_default();
            if out.iter().any(|p| p.name.eq_ignore_ascii_case(&name) && p.version == version) {
                continue;
            }
            let mut icon = e.string("DisplayIcon").map(|s| icon_path(&s)).unwrap_or_default();
            let ext = Path::new(&icon).extension().map(|x| x.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            if icon.is_empty() || !matches!(ext.as_str(), "exe" | "ico" | "dll") || !Path::new(&icon).is_file() {
                let uexe = exe.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
                icon = if exe.is_file() && !uexe.starts_with("msiexec") { exe.to_string_lossy().into_owned() } else { String::new() };
            }
            let location = e.string("InstallLocation").map(|s| expand_env(s.trim_matches('"')).trim_end_matches('\\').to_string()).unwrap_or_default();
            out.push(Program {
                id: format!("{}\\{path}", root.name()),
                kind: Kind::Desktop,
                driver: looks_like_driver(&name, &publisher),
                name,
                publisher,
                version,
                size: e.number("EstimatedSize").unwrap_or(0).saturating_mul(1024),
                date: fmt_install_date(&e.string("InstallDate").unwrap_or_default()),
                icon,
                location,
                quiet: e.string("QuietUninstallString").unwrap_or_default(),
                uninstall,
                root: Some(root.clone()),
                key: path,
                msi: msi && is_guid,
                full_name: String::new(),
                family: String::new(),
            });
        }
    }
    out
}

/// MTA COM for WinRT on this thread for the guard's lifetime.
pub struct Mta(bool);

impl Mta {
    /// Initialise.
    pub fn enter() -> Mta {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
        Mta(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Mta {
    fn drop(&mut self) {
        if self.0 {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

/// Store apps of the current user (WinRT). Call on a worker thread.
pub fn list_store_winrt() -> windows::core::Result<Vec<Program>> {
    use windows::ApplicationModel::PackageSignatureKind;
    use windows::Management::Deployment::{PackageManager, PackageTypes};
    let _mta = Mta::enter();
    let pm = PackageManager::new()?;
    let pkgs = pm.FindPackagesByUserSecurityIdWithPackageTypes(&windows::core::HSTRING::new(), PackageTypes::Main)?;
    let mut out = Vec::new();
    for p in pkgs {
        let skip = p.IsFramework().unwrap_or(true)
            || p.IsResourcePackage().unwrap_or(true)
            || p.IsStub().unwrap_or(false)
            || p.SignatureKind().map(|k| k == PackageSignatureKind::System).unwrap_or(true);
        if skip {
            continue;
        }
        let Ok(id) = p.Id() else { continue };
        let aumid = p.GetAppListEntries().ok().and_then(|v| v.into_iter().next()).and_then(|e| e.AppUserModelId().ok()).map(|s| s.to_string());
        let Some(aumid) = aumid else { continue }; // no visible app (helper / extension packages)
        let full = id.FullName().map(|s| s.to_string()).unwrap_or_default();
        let mut name = p.DisplayName().map(|s| s.to_string()).unwrap_or_default();
        if name.is_empty() || name.starts_with("ms-resource:") {
            name = id.Name().map(|s| s.to_string()).unwrap_or_default();
        }
        let v = id.Version().ok();
        out.push(Program {
            id: format!("store:{full}"),
            kind: Kind::Store,
            name,
            publisher: p.PublisherDisplayName().map(|s| s.to_string()).unwrap_or_default(),
            version: v.map(|v| format!("{}.{}.{}.{}", v.Major, v.Minor, v.Build, v.Revision)).unwrap_or_default(),
            size: 0,
            date: p.InstalledDate().map(|d| date_from_ticks(d.UniversalTime)).unwrap_or_default(),
            icon: aumid,
            location: p.InstalledPath().map(|s| s.to_string()).unwrap_or_default(),
            full_name: full,
            family: id.FamilyName().map(|s| s.to_string()).unwrap_or_default(),
            ..Default::default()
        });
    }
    Ok(out)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AppxJson {
    name: Option<String>,
    package_full_name: Option<String>,
    package_family_name: Option<String>,
    publisher: Option<String>,
    version: Option<String>,
    install_location: Option<String>,
}

/// Store apps through `Get-AppxPackage` (fallback when WinRT fails).
pub fn list_store_powershell() -> Vec<Program> {
    let ps = windows_dir().join("System32\\WindowsPowerShell\\v1.0\\powershell.exe");
    let cmd = "Get-AppxPackage | Where-Object { -not $_.IsFramework -and $_.SignatureKind -ne 'System' -and -not $_.IsResourcePackage } | \
        Select-Object Name,PackageFullName,PackageFamilyName,Publisher,Version,InstallLocation | ConvertTo-Json -Compress";
    let r = proc::run(&ps, &format!("-NoProfile -NonInteractive -Command \"{cmd}\""), Duration::from_secs(90), None, None, 8 << 20);
    let text = r.text();
    let items: Vec<AppxJson> = serde_json::from_str::<Vec<AppxJson>>(text.trim())
        .or_else(|_| serde_json::from_str::<AppxJson>(text.trim()).map(|x| vec![x]))
        .unwrap_or_default();
    items
        .into_iter()
        .filter_map(|a| {
            let full = a.package_full_name?;
            Some(Program {
                id: format!("store:{full}"),
                kind: Kind::Store,
                name: a.name.unwrap_or_default(),
                publisher: a.publisher.unwrap_or_default().split(',').next().unwrap_or("").trim_start_matches("CN=").to_string(),
                version: a.version.unwrap_or_default(),
                location: a.install_location.unwrap_or_default(),
                full_name: full,
                family: a.package_family_name.unwrap_or_default(),
                ..Default::default()
            })
        })
        .collect()
}

/// Every program, sorted by name.
pub fn list_all() -> Vec<Program> {
    let mut v = list_desktop();
    match list_store_winrt() {
        Ok(s) => v.extend(s),
        Err(e) => {
            kinora_shell_core::util::log(format!("tweaks: PackageManager failed ({e}), using Get-AppxPackage"));
            v.extend(list_store_powershell());
        }
    }
    v.sort_by_key(|p| p.name.to_lowercase());
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_paths() {
        assert_eq!(icon_path("\"C:\\A B\\x.exe\",0"), "C:\\A B\\x.exe");
        assert_eq!(icon_path("C:\\A B\\x.exe,-101"), "C:\\A B\\x.exe");
        assert_eq!(icon_path("C:\\x\\y.ico"), "C:\\x\\y.ico");
    }

    #[test]
    fn dates() {
        assert_eq!(fmt_install_date("20250314"), "2025-03-14");
        assert_eq!(fmt_install_date("2025"), "");
        // 2024-02-29 00:00 UTC in FILETIME ticks
        assert_eq!(date_from_ticks(133_536_384_000_000_000), "2024-02-29");
    }

    #[test]
    fn commands() {
        let (e, a) = command_exe("\"C:\\Program Files\\X\\unins000.exe\" /SILENT");
        assert_eq!(e, PathBuf::from("C:\\Program Files\\X\\unins000.exe"));
        assert_eq!(a, "/SILENT");
        let (e, a) = command_exe("MsiExec.exe /X{11111111-2222-3333-4444-555555555555}");
        assert_eq!(e, PathBuf::from("MsiExec.exe"));
        assert!(a.starts_with("/X{"));
        assert!(!windows_tool(&e));
        assert!(windows_tool(&windows_dir().join("System32\\rundll32.exe")));
    }

    fn prog(id: &str, name: &str, publisher: &str, location: &str) -> Program {
        Program { id: id.into(), name: name.into(), publisher: publisher.into(), location: location.into(), ..Default::default() }
    }

    #[test]
    fn stale_entries_are_located_again() {
        let old = prog("HKLM\\U\\{OLD}", "Zoom", "Zoom Video", "C:\\Program Files\\Zoom\\");
        // same key
        let cur = vec![prog("HKLM\\U\\{OLD}", "Zoom", "Zoom Video", "C:\\Program Files\\Zoom")];
        assert!(matches!(locate(&old, &cur), Located::Found(p) if p.id == "HKLM\\U\\{OLD}"));
        // MSI major upgrade: new product code, same product
        let cur = vec![prog("HKLM\\U\\{NEW}", "zoom", "Zoom Video", "C:\\Program Files\\Zoom"), prog("HKLM\\U\\X", "Other", "", "")];
        assert!(matches!(locate(&old, &cur), Located::Found(p) if p.id == "HKLM\\U\\{NEW}"));
        // removed meanwhile
        assert!(matches!(locate(&old, &[prog("HKLM\\U\\X", "Other", "", "")]), Located::Gone));
        // two side-by-side installs, neither in the old folder
        let cur = vec![prog("A", "Zoom", "Zoom Video", "D:\\a"), prog("B", "Zoom", "Zoom Video", "D:\\b")];
        assert!(matches!(locate(&old, &cur), Located::Ambiguous));
        // ... one of them in the old folder
        let cur = vec![prog("A", "Zoom", "Zoom Video", "D:\\a"), prog("B", "Zoom", "Zoom Video", "c:\\program files\\zoom")];
        assert!(matches!(locate(&old, &cur), Located::Found(p) if p.id == "B"));
    }

    #[test]
    fn duplicates_are_reported() {
        let me = prog("HKCU\\U\\{a}", "MSYS2", "The MSYS2 Developers", "C:\\msys64");
        let cur = vec![prog("HKCU\\U\\{b}", "MSYS2", "The MSYS2 Developers", "C:\\msys64"), prog("HKCU\\U\\{c}", "MSYS2 tools", "The MSYS2 Developers", "")];
        let o = other_entries(&me, &cur);
        assert_eq!(o.len(), 1);
        assert_eq!(o[0].id, "HKCU\\U\\{b}");
    }

    #[test]
    fn lists_without_changing_anything() {
        // read-only enumeration of the real machine
        let d = list_desktop();
        assert!(d.iter().all(|p| !p.name.is_empty() && !p.uninstall.is_empty()));
    }
}
