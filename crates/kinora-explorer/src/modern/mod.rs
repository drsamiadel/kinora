//! "Show Kinora in the new Windows 11 menu" (opt-in, settings key `explorer.modern`, off).
//!
//! Windows 11 shows third-party items on the first level of the File Explorer menu only from a
//! packaged `IExplorerCommand` handler. Kinora's is `kinora_shellext.dll` (crate
//! `kinora-shellext`) next to `kinora.exe`, declared in a **sparse package** whose external
//! location is the folder of `kinora.exe` (template: `packaging/AppxManifest.xml`).
//!
//! [`install`] (as the user, from a worker thread or `kinora.exe --explorer-modern install`):
//! 1. checks Windows 11 and that `kinora_shellext.dll` is next to `kinora.exe`;
//! 2. creates (once) the self-signed code-signing certificate `CN=Kinora Local` in
//!    `CurrentUser\My` (private key stays on this PC, not exportable);
//! 3. exports its public part to `<data>\shellext\kinora-local.cer` and, if not yet trusted,
//!    adds it to `LocalMachine\TrustedPeople` through the elevated helper
//!    (`kinora.exe --explorer-modern trust <cer>`; the one UAC prompt);
//! 4. builds `<data>\shellext\Kinora.ShellExtension.msix` from the template (Windows' packaging
//!    API) and signs it with the certificate (`SignerSignEx2`);
//! 5. registers it for this user: `Add-AppxPackage -Path <msix> -ExternalLocation <exe folder>`
//!    (an older registration is removed first);
//! 6. records the folder and version (`<data>\shellext\state.txt`), turns `explorer.modern` on
//!    and rewrites the classic menu without the entries the new one covers (Explorer would show
//!    both under "Show more options"; drives keep the classic entry — the package schema has no
//!    drive item type).
//!
//! [`uninstall`] reverses it: `Remove-AppxPackage`, classic menu back, certificate removed from
//! `TrustedPeople` (UAC) and from `CurrentUser\My` (with its key), files deleted.
//!
//! When `kinora.exe` moved or was updated, the module re-registers the package at start
//! ([`reregister`]; no prompt, the certificate is already trusted).

pub mod cert;
pub mod pack;
pub mod sys;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::shellext_ids::{self as ids, CLSID_BACKGROUND, CLSID_ITEMS, DLL_NAME, EXE_NAME, PACKAGE_NAME, PUBLISHER};
use kinora_shell_core::{settings, util};

/// Settings key: the Windows 11 menu entry is wanted (also read by the DLL).
pub const KEY: &str = "explorer.modern";
/// `kinora.exe --explorer-modern install|uninstall|trust <cer>|untrust`.
pub const ARG: &str = "--explorer-modern";
/// Folder under the data folder.
pub const WORK_DIR: &str = "shellext";
/// Public certificate file name.
pub const CER_NAME: &str = "kinora-local.cer";
/// Package file name.
pub const MSIX_NAME: &str = "Kinora.ShellExtension.msix";
const STATE_NAME: &str = "state.txt";

/// The manifest template.
pub const TEMPLATE: &str = include_str!("../../../../packaging/AppxManifest.xml");

/// The package logos (path in the package, bytes).
pub fn assets() -> Vec<(&'static str, &'static [u8])> {
    vec![
        (r"Assets\StoreLogo.png", include_bytes!("../../../../packaging/Assets/StoreLogo.png").as_slice()),
        (r"Assets\Square44x44Logo.png", include_bytes!("../../../../packaging/Assets/Square44x44Logo.png").as_slice()),
        (r"Assets\Square150x150Logo.png", include_bytes!("../../../../packaging/Assets/Square150x150Logo.png").as_slice()),
    ]
}

/// Package version from a Cargo version (`0.1.0` → `0.1.0.0`; pre-release / build suffixes
/// dropped, each part clamped to 0‥65535).
pub fn package_version(cargo: &str) -> String {
    let core = cargo.split(['-', '+']).next().unwrap_or("0");
    let mut parts: Vec<u32> = core.split('.').map(|p| p.trim().parse::<u32>().unwrap_or(0).min(65535)).take(4).collect();
    parts.resize(4, 0);
    parts.iter().map(u32::to_string).collect::<Vec<_>>().join(".")
}

/// This build's package version.
pub fn version() -> String {
    package_version(env!("CARGO_PKG_VERSION"))
}

/// Package architecture of this build.
pub fn arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else if cfg!(target_arch = "x86") {
        "x86"
    } else {
        "x64"
    }
}

/// The manifest for `version` / `arch` (template comment dropped, placeholders filled).
pub fn manifest(version: &str, arch: &str) -> String {
    let mut t = TEMPLATE.to_owned();
    if let (Some(a), Some(b)) = (t.find("<!--"), t.find("-->")) {
        if a < b {
            t.replace_range(a..b + 3, "");
        }
    }
    t.replace("{{NAME}}", PACKAGE_NAME)
        .replace("{{PUBLISHER}}", PUBLISHER)
        .replace("{{VERSION}}", version)
        .replace("{{ARCH}}", arch)
        .replace("{{CLSID_ITEMS}}", &ids::guid_plain(CLSID_ITEMS))
        .replace("{{CLSID_BACKGROUND}}", &ids::guid_plain(CLSID_BACKGROUND))
        .replace("{{DLL}}", DLL_NAME)
        .replace("{{EXE}}", EXE_NAME)
}

/// `<data>\shellext`.
pub fn work_dir() -> PathBuf {
    util::data_dir().join(WORK_DIR)
}

/// Folder of the running `kinora.exe` (no `\\?\`).
pub fn exe_dir() -> PathBuf {
    let d = util::exe_dir();
    let s = d.to_string_lossy();
    s.strip_prefix(r"\\?\").map(PathBuf::from).unwrap_or(d)
}

/// `kinora_shellext.dll` next to `kinora.exe`.
pub fn dll_path() -> PathBuf {
    exe_dir().join(DLL_NAME)
}

/// Does the user want the entry?
pub fn wanted() -> bool {
    settings::get_bool(KEY, false)
}

// ---- state --------------------------------------------------------------------------------------

/// What was registered last (`state.txt`: `exe_dir=…`, `version=…`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Registered {
    /// External location given to `Add-AppxPackage`.
    pub exe_dir: String,
    /// Package version.
    pub version: String,
}

impl Registered {
    /// File text.
    pub fn to_text(&self) -> String {
        format!("exe_dir={}\nversion={}\n", self.exe_dir, self.version)
    }
    /// Parse the file text.
    pub fn parse(text: &str) -> Registered {
        let mut r = Registered::default();
        for l in text.trim_start_matches('\u{feff}').lines() {
            match l.split_once('=') {
                Some(("exe_dir", v)) => r.exe_dir = v.trim().to_owned(),
                Some(("version", v)) => r.version = v.trim().to_owned(),
                _ => {}
            }
        }
        r
    }
    fn load() -> Option<Registered> {
        util::read_text(&work_dir().join(STATE_NAME)).map(|t| Registered::parse(&t))
    }
}

/// Where things stand.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// Windows 11 (the new menu exists).
    pub supported: bool,
    /// `kinora_shellext.dll` is next to `kinora.exe`.
    pub dll: bool,
    /// Full name of the registered package, if any.
    pub package: Option<String>,
    /// A "Kinora Local" certificate is in `CurrentUser\My`.
    pub cert: bool,
    /// A "Kinora Local" certificate is in `LocalMachine\TrustedPeople`.
    pub trusted: bool,
    /// Registered for another folder (Kinora was moved).
    pub moved: bool,
    /// Registered with another version (Kinora was updated).
    pub outdated: bool,
}

impl Status {
    /// The package is registered.
    pub fn installed(&self) -> bool {
        self.package.is_some()
    }
    /// Registered but for another folder / version, and re-registering needs no prompt.
    pub fn needs_reregister(&self) -> bool {
        self.installed() && (self.moved || self.outdated) && self.dll && self.trusted && self.cert
    }
}

fn same_dir(a: &str, b: &Path) -> bool {
    let norm = |s: &str| s.trim_end_matches(['\\', '/']).to_lowercase();
    norm(a) == norm(&b.to_string_lossy())
}

/// Registered package full name (this user), if any. Fast (no PowerShell).
pub fn package_full_name() -> Option<String> {
    let family = sys::family_name(PACKAGE_NAME, PUBLISHER)?;
    sys::packages_of_family(&family).into_iter().next()
}

/// Package registered and wanted: the classic entries it covers are left out.
pub fn active() -> bool {
    wanted() && package_full_name().is_some()
}

fn compute() -> Status {
    let package = package_full_name();
    let reg = Registered::load();
    let moved = package.is_some() && reg.as_ref().is_some_and(|r| !same_dir(&r.exe_dir, &exe_dir()));
    let outdated = package.as_deref().and_then(sys::full_name_version).is_some_and(|v| v != version());
    Status { supported: crate::menu::is_windows_11(), dll: dll_path().is_file(), package, cert: cert::any_own(), trusted: cert::any_trusted(), moved, outdated }
}

static STATUS: Mutex<Option<(Instant, Status)>> = Mutex::new(None);

/// Current status (cached for 3 s; cheap: registry / certificate stores, no PowerShell).
pub fn status() -> Status {
    let mut g = STATUS.lock();
    if let Some((t, s)) = g.as_ref() {
        if t.elapsed() < Duration::from_secs(3) {
            return s.clone();
        }
    }
    let s = compute();
    *g = Some((Instant::now(), s.clone()));
    s
}

/// Forget the cached status.
pub fn refresh() {
    *STATUS.lock() = None;
}

// ---- operations ---------------------------------------------------------------------------------

/// What [`start`] runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// [`install`].
    Install,
    /// [`uninstall`].
    Uninstall,
    /// [`reregister`].
    Reregister,
    /// [`sys::restart_explorer`].
    RestartExplorer,
}

static BUSY: AtomicBool = AtomicBool::new(false);
static LAST: Mutex<Option<(Op, Result<(), String>)>> = Mutex::new(None);

/// An operation is running.
pub fn busy() -> bool {
    BUSY.load(Ordering::SeqCst)
}

/// Result of the last operation.
pub fn last() -> Option<(Op, Result<(), String>)> {
    LAST.lock().clone()
}

/// Run `op` on a worker thread (ignored while another one runs).
pub fn start(op: Op) {
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new().name("kinora-explorer-modern".into()).spawn(move || {
        use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
        // ShellExecuteEx (the UAC prompt) wants an STA thread
        let co = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
        let r = run(op);
        if co {
            unsafe { CoUninitialize() };
        }
        if let Err(e) = &r {
            util::log(format!("explorer: windows 11 menu {op:?}: {e}"));
        }
        *LAST.lock() = Some((op, r));
        refresh();
        BUSY.store(false, Ordering::SeqCst);
    });
    if spawned.is_err() {
        BUSY.store(false, Ordering::SeqCst);
    }
}

fn run(op: Op) -> Result<(), String> {
    match op {
        Op::Install => install(),
        Op::Uninstall => uninstall(),
        Op::Reregister => reregister(),
        Op::RestartExplorer => {
            if sys::restart_explorer() {
                Ok(())
            } else {
                Err("could not restart Explorer".into())
            }
        }
    }
}

/// Make sure the certificate exists and is trusted (one UAC prompt when it is not).
fn ensure_certificate() -> Result<(), String> {
    if cert::find_signing().is_none() {
        cert::create().map_err(|e| format!("certificate: {e}"))?;
    }
    let (_store, c) = cert::find_signing().ok_or("the certificate was not created")?;
    if cert::trusted(&c) {
        return Ok(());
    }
    let dir = work_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let cer = dir.join(CER_NAME);
    std::fs::write(&cer, c.der()).map_err(|e| format!("{}: {e}", cer.display()))?;
    match sys::run_elevated_self(&format!("{ARG} trust {}", sys::quote_arg(&cer.to_string_lossy())), Duration::from_secs(120)) {
        sys::Elevated::Exit(0) => {}
        sys::Elevated::Declined => return Err("the administrator prompt was declined; nothing was installed".into()),
        sys::Elevated::Exit(c) => return Err(format!("the administrator helper failed ({c})")),
        sys::Elevated::Failed => return Err("the administrator helper did not run".into()),
    }
    if cert::trusted(&c) {
        Ok(())
    } else {
        Err("the certificate is still not trusted".into())
    }
}

/// Build, sign and register the package for the current folder (certificate already trusted).
fn register() -> Result<(), String> {
    let exe = exe_dir();
    if !exe.join(DLL_NAME).is_file() {
        return Err(format!("{DLL_NAME} is missing next to kinora.exe (build it with: cargo build --release -p kinora -p kinora-shellext)"));
    }
    let dir = work_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let msix = dir.join(MSIX_NAME);
    pack::pack(&msix, &manifest(&version(), arch()), &assets())?;
    {
        let (_store, c) = cert::find_signing().ok_or("the signing certificate is missing")?;
        pack::sign(&msix, &c)?;
    }
    if package_full_name().is_some() {
        remove_package()?;
    }
    sys::powershell(
        &format!("Add-AppxPackage -Path {} -ExternalLocation {}", sys::ps_quote(&msix.to_string_lossy()), sys::ps_quote(&exe.to_string_lossy())),
        Duration::from_secs(180),
    )
    .map_err(|e| format!("Add-AppxPackage: {e}"))?;
    let reg = Registered { exe_dir: exe.to_string_lossy().into_owned(), version: version() };
    let _ = util::write_atomic(&dir.join(STATE_NAME), reg.to_text().as_bytes());
    Ok(())
}

fn remove_package() -> Result<(), String> {
    sys::powershell(&format!("Get-AppxPackage -Name {} | Remove-AppxPackage", sys::ps_quote(PACKAGE_NAME)), Duration::from_secs(120)).map(|_| ()).map_err(|e| format!("Remove-AppxPackage: {e}"))
}

/// Install (see the module docs). Turns `explorer.modern` on when it worked.
pub fn install() -> Result<(), String> {
    if !crate::menu::is_windows_11() {
        return Err("the new menu needs Windows 11".into());
    }
    if !dll_path().is_file() {
        return Err(format!("{DLL_NAME} is missing next to kinora.exe (build it with: cargo build --release -p kinora -p kinora-shellext)"));
    }
    ensure_certificate()?;
    register()?;
    settings::set_bool(KEY, true);
    settings::save();
    refresh();
    let _ = crate::menu::apply();
    crate::openwith::notify_shell();
    Ok(())
}

/// Re-register for the current folder / version (no prompt; needs the trusted certificate).
pub fn reregister() -> Result<(), String> {
    let trusted = cert::find_signing().is_some_and(|(_store, c)| cert::trusted(&c));
    if !trusted {
        return Err("the certificate is missing or not trusted any more: turn the option off and on".into());
    }
    register()?;
    refresh();
    crate::openwith::notify_shell();
    Ok(())
}

/// Uninstall (see the module docs). Turns `explorer.modern` off first.
pub fn uninstall() -> Result<(), String> {
    settings::set_bool(KEY, false);
    settings::save();
    let mut errors = Vec::new();
    if package_full_name().is_some() {
        if let Err(e) = remove_package() {
            errors.push(e);
        }
    }
    refresh();
    let _ = crate::menu::apply();
    if cert::any_trusted() {
        match sys::run_elevated_self(&format!("{ARG} untrust"), Duration::from_secs(120)) {
            sys::Elevated::Exit(0) => {}
            sys::Elevated::Declined => errors.push("the administrator prompt was declined: the certificate is still trusted".into()),
            _ => errors.push("could not remove the certificate from Trusted People".into()),
        }
    }
    if cert::any_own() {
        if let Err(e) = cert::remove_own() {
            errors.push(format!("certificate: {e}"));
        }
    }
    let _ = std::fs::remove_dir_all(work_dir());
    refresh();
    crate::openwith::notify_shell();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// At start: re-register when Kinora moved or was updated (worker thread; quiet otherwise).
pub fn maintain() {
    if !wanted() {
        return;
    }
    let s = status();
    if s.needs_reregister() {
        start(Op::Reregister);
    }
}

/// `kinora.exe --explorer-modern …` (exit code 0 = done, 1 = failed, 2 = bad arguments).
pub fn cli(full: &[String]) -> i32 {
    let co = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) }.is_ok();
    let (rc, err) = dispatch(full);
    if co {
        unsafe { windows::Win32::System::Com::CoUninitialize() };
    }
    util::log(format!("explorer: {ARG} {:?} → {rc}{}", full.get(2), err.map(|e| format!(" ({e})")).unwrap_or_default()));
    rc
}

/// The command (exit code, error text).
fn dispatch(full: &[String]) -> (i32, Option<String>) {
    let r = match full.get(2).map(String::as_str) {
        Some("install") => install(),
        Some("uninstall") => uninstall(),
        Some("trust") => match full.get(3) {
            Some(cer) => cert::trust_file(Path::new(cer)),
            None => return (2, None),
        },
        Some("untrust") => cert::untrust_all().map(|_| ()),
        _ => return (2, None),
    };
    match r {
        Ok(()) => (0, None),
        Err(e) => (1, Some(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(package_version("0.1.0"), "0.1.0.0");
        assert_eq!(package_version("1.2.3-beta.1"), "1.2.3.0");
        assert_eq!(package_version("2.0"), "2.0.0.0");
        assert_eq!(package_version("1.2.3.4.5"), "1.2.3.4");
        assert_eq!(package_version("70000.1.1"), "65535.1.1.0");
        assert_eq!(version().split('.').count(), 4);
    }

    #[test]
    fn manifest_is_filled() {
        let m = manifest("0.1.0.0", "x64");
        assert!(!m.contains("{{"), "placeholder left");
        assert!(!m.contains("<!--"), "template comment left");
        assert!(m.contains(r#"<Identity Name="Kinora.ShellExtension" Publisher="CN=Kinora Local" Version="0.1.0.0" ProcessorArchitecture="x64" />"#));
        assert!(m.contains("<uap10:AllowExternalContent>true</uap10:AllowExternalContent>"));
        assert!(m.contains(r#"Executable="kinora.exe""#));
        let items = ids::guid_plain(CLSID_ITEMS);
        let bg = ids::guid_plain(CLSID_BACKGROUND);
        assert_eq!(items, "DD196766-B380-4272-9AF7-19D156CC7DDD");
        // files, folders → the items CLSID; folder background → its own; both COM classes in the DLL
        let c = m.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(c.contains(&format!(r#"<desktop5:ItemType Type="*"> <desktop5:Verb Id="Kinora" Clsid="{items}" />"#)));
        assert!(c.contains(&format!(r#"<desktop5:ItemType Type="Directory"> <desktop5:Verb Id="Kinora" Clsid="{items}" />"#)));
        assert!(c.contains(&format!(r#"<desktop5:ItemType Type="Directory\Background"> <desktop5:Verb Id="Kinora" Clsid="{bg}" />"#)));
        assert!(c.contains(&format!(r#"<com:Class Id="{items}" Path="kinora_shellext.dll" ThreadingModel="STA" />"#)));
        assert!(c.contains(&format!(r#"<com:Class Id="{bg}" Path="kinora_shellext.dll" ThreadingModel="STA" />"#)));
        assert!(!c.contains(r#"Type="Drive""#), "not allowed by the schema");
        for (name, bytes) in assets() {
            assert!(m.contains(name), "{name} not referenced");
            assert_eq!(&bytes[1..4], b"PNG");
        }
        assert!(manifest("1.0.0.0", "arm64").contains(r#"ProcessorArchitecture="arm64""#));
    }

    #[test]
    fn registered_state() {
        let r = Registered { exe_dir: r"C:\Users\سامي\Kinora".into(), version: "0.1.0.0".into() };
        assert_eq!(Registered::parse(&r.to_text()), r);
        assert_eq!(Registered::parse("junk\nversion=2"), Registered { exe_dir: String::new(), version: "2".into() });
        assert!(same_dir(r"C:\Apps\Kinora\", Path::new(r"c:\apps\kinora")));
        assert!(!same_dir(r"C:\Apps\Kinora2", Path::new(r"C:\Apps\Kinora")));
    }

    #[test]
    fn reregister_rules() {
        let base = Status { supported: true, dll: true, package: Some("p".into()), cert: true, trusted: true, moved: false, outdated: false };
        assert!(!base.needs_reregister());
        assert!(Status { moved: true, ..base.clone() }.needs_reregister());
        assert!(Status { outdated: true, ..base.clone() }.needs_reregister());
        assert!(!Status { moved: true, trusted: false, ..base.clone() }.needs_reregister(), "would need a prompt");
        assert!(!Status { moved: true, dll: false, ..base.clone() }.needs_reregister());
        assert!(!Status { moved: true, package: None, ..base }.needs_reregister());
    }

    #[test]
    fn cli_bad_args_change_nothing() {
        let a = |v: &[&str]| dispatch(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>()).0;
        assert_eq!(a(&["k", ARG]), 2);
        assert_eq!(a(&["k", ARG, "bogus"]), 2);
        assert_eq!(a(&["k", ARG, "trust"]), 2);
        // refused before any store is opened for writing
        assert_eq!(a(&["k", ARG, "trust", r"C:\Windows\win.ini"]), 1);
    }
}
