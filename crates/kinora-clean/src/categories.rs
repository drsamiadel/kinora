//! The safe cleanup categories and the runner (port of FluidWinPlus `categories.cpp`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::UI::Shell::*;

use crate::admin;
use crate::fsutil::*;
use crate::proc;

/// One cleanup category.
pub struct Category {
    /// Stable id (`cleaner.cat.<id>` setting).
    pub id: &'static str,
    /// English label.
    pub label: &'static str,
    /// English hint.
    pub hint: &'static str,
    /// Needs administrator rights.
    pub admin: bool,
    /// On by default.
    pub def_on: bool,
    /// Allowed in scheduled / startup runs.
    pub scheduled: bool,
    run: fn(&mut Ctx),
}

impl Category {
    /// Settings key of the on/off switch.
    pub fn key(&self) -> String {
        format!("cleaner.cat.{}", self.id)
    }
    /// Is it switched on in settings?
    pub fn enabled(&self) -> bool {
        kinora_shell_core::settings::get_bool(&self.key(), self.def_on)
    }
}

fn j(a: &Path, b: &str) -> PathBuf {
    a.join(b)
}

// ---- user categories ---------------------------------------------------------------------------

fn cat_temp(c: &mut Ctx) {
    let o = DirOpts {
        min_age_hours: 24.0,
        // WSLg / ETW traces and weston logs keep regrowing: they go regardless of age (when not locked).
        any_age_patterns: vec!["*.etl", "*.etl.*", "weston*.log", "*wslg*.log", "wslg*"],
        ..Default::default()
    };
    clean_dir(c, &temp_dir(), &o);
}

fn cat_recycle(c: &mut Ctx) {
    let mut info = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    if unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut info) }.is_err() {
        return;
    }
    if c.dry {
        c.st.bytes += info.i64Size.max(0) as u64;
        c.st.files += info.i64NumItems.max(0) as u64;
        return;
    }
    if info.i64NumItems <= 0 {
        return;
    }
    if unsafe { SHEmptyRecycleBinW(None, PCWSTR::null(), SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND) }.is_ok() {
        c.st.bytes += info.i64Size.max(0) as u64;
        c.st.files += info.i64NumItems.max(0) as u64;
        log_line("emptied Recycle Bin");
    }
}

fn cat_thumbs(c: &mut Ctx) {
    let o = DirOpts { recurse: false, remove_empty_dirs: false, patterns: vec!["thumbcache_*.db", "iconcache_*.db"], ..Default::default() };
    let la = local_app_data();
    clean_dir(c, &j(&la, "Microsoft\\Windows\\Explorer"), &o);
    clean_file(c, &j(&la, "IconCache.db"));
}

/// Disk caches inside a Chromium profile / Electron session folder (never cookies, storage,
/// IndexedDB or Service Worker CacheStorage, which hold logins and offline data).
const PROFILE: &[&str] = &["Cache", "Code Cache", "GPUCache", "Service Worker\\ScriptCache", "DawnCache", "DawnGraphiteCache", "DawnWebGPUCache"];
/// Caches at the root of a Chromium "User Data" / Electron app folder.
const ROOT: &[&str] = &[
    "ShaderCache",
    "GrShaderCache",
    "GraphiteDawnCache",
    "Cache",
    "Code Cache",
    "GPUCache",
    "DawnCache",
    "DawnGraphiteCache",
    "DawnWebGPUCache",
];

fn chromium(c: &mut Ctx, user_data: &Path) {
    if !is_real_dir(user_data) {
        return;
    }
    for r in ROOT {
        clean_dir_all(c, &j(user_data, r));
    }
    let Ok(it) = list(user_data) else { return };
    for e in it {
        if c.cancelled() {
            break;
        }
        if !e.is_dir() || e.is_reparse() || e.name.to_string_lossy().starts_with('.') {
            continue;
        }
        let prof = user_data.join(&e.name);
        // a profile folder is one that has a Preferences file
        if !exists(&prof.join("Preferences")) {
            continue;
        }
        for pc in PROFILE {
            clean_dir_all(c, &j(&prof, pc));
        }
    }
}

fn cat_browser(c: &mut Ctx) {
    let (la, ra) = (local_app_data(), roaming_app_data());
    for d in [
        "Google\\Chrome\\User Data",
        "Google\\Chrome Beta\\User Data",
        "Microsoft\\Edge\\User Data",
        "Microsoft\\Edge Beta\\User Data",
        "BraveSoftware\\Brave-Browser\\User Data",
        "Vivaldi\\User Data",
        "Chromium\\User Data",
    ] {
        chromium(c, &j(&la, d));
    }
    // Opera keeps the profile itself in the Stable folder (roaming) and its disk cache in Local.
    for o in ["Opera Software\\Opera Stable", "Opera Software\\Opera GX Stable"] {
        for base in [j(&ra, o), j(&la, o)] {
            for sub in ["Cache", "Code Cache", "GPUCache", "ShaderCache", "Service Worker\\ScriptCache"] {
                clean_dir_all(c, &j(&base, sub));
            }
            chromium(c, &base);
        }
    }
    // Firefox: the Local profile folders only hold caches.
    let ff = j(&la, "Mozilla\\Firefox\\Profiles");
    if let Ok(it) = list(&ff) {
        for e in it {
            if !e.is_dir() || e.is_reparse() || e.name.to_string_lossy().starts_with('.') {
                continue;
            }
            let p = ff.join(&e.name);
            clean_dir_all(c, &p.join("cache2"));
            clean_dir_all(c, &p.join("startupCache"));
        }
    }
}

/// Browser folders (relative to Local / Roaming, lower case): the "browser" category owns them.
const BROWSER_DIRS: &[&str] = &["google\\chrome", "microsoft\\edge", "bravesoftware", "vivaldi", "chromium", "opera software", "mozilla"];

/// Is `d` the data folder of a Chromium-based app (Electron, WebView2, CEF)?
fn is_app_user_data(d: &Path) -> bool {
    exists(&d.join("Local State"))
        || (exists(&d.join("Preferences")) && ["Cache", "Code Cache", "GPUCache"].iter().any(|s| is_real_dir(&d.join(s))))
}

/// Data folders of Chromium-based apps under Roaming (3 levels) and Local (4 levels): Discord,
/// Teams, Slack, Notion, VS Code, Spotify, WebView2 apps… Browsers and Store packages excluded.
fn app_user_data_dirs(c: &Ctx) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for (base, depth) in [(roaming_app_data(), 3usize), (local_app_data(), 4usize)] {
        if base.as_os_str().len() < 4 {
            continue;
        }
        let mut stack = vec![(base.clone(), 0usize)];
        while let Some((dir, d)) = stack.pop() {
            if c.cancelled() {
                return out;
            }
            let Ok(it) = list(&dir) else { continue };
            for e in it {
                if !e.is_dir() || e.is_reparse() {
                    continue;
                }
                let name = e.lname();
                if name.starts_with('.') || matches!(name.as_str(), "packages" | "temp" | "node_modules" | "crashdumps" | "kinora") {
                    continue;
                }
                let p = dir.join(&e.name);
                let rel = lower(p.strip_prefix(&base).unwrap_or(&p));
                if BROWSER_DIRS.iter().any(|b| rel.starts_with(b)) {
                    continue;
                }
                if is_app_user_data(&p) {
                    out.push(p);
                } else if d + 1 < depth {
                    stack.push((p, d + 1));
                }
            }
        }
    }
    out
}

fn cat_appcache(c: &mut Ctx) {
    let la = local_app_data();
    let steam = j(&la, "Steam\\htmlcache");
    let dirs = app_user_data_dirs(c);
    if !dirs.contains(&steam) {
        clean_dir_all(c, &steam);
    }
    clean_dir_all(c, &j(&la, "Microsoft\\vscode-cpptools\\ipch"));
    for ud in dirs {
        if c.cancelled() {
            break;
        }
        chromium(c, &ud);
        // Electron sessions (Notion, Slack and Teams workspaces).
        let parts = ud.join("Partitions");
        if let Ok(it) = list(&parts) {
            for e in it {
                if e.is_dir() && !e.is_reparse() {
                    let p = parts.join(&e.name);
                    for sub in ROOT.iter().chain(PROFILE) {
                        clean_dir_all(c, &j(&p, sub));
                    }
                }
            }
        }
        // V8 code compiled for older app versions, downloaded extension packages (VS Code).
        for sub in ["CachedData", "CachedExtensionVSIXs"] {
            clean_dir_all(c, &j(&ud, sub));
        }
    }
}

/// `app-1.0.9270` → `[1, 0, 9270]`.
fn squirrel_version(name: &str) -> Option<Vec<u64>> {
    let v = name.strip_prefix("app-")?;
    v.split('.').map(|x| x.parse().ok()).collect()
}

/// Apps installed with Squirrel (Discord, GitHub Desktop, Teams classic, Slack…) keep older
/// `app-x.y.z` folders next to the current one. Every one but the newest goes, unless in use.
fn cat_oldversions(c: &mut Ctx) {
    let la = local_app_data();
    let Ok(it) = list(&la) else { return };
    for e in it {
        if c.cancelled() {
            break;
        }
        if !e.is_dir() || e.is_reparse() {
            continue;
        }
        let app = la.join(&e.name);
        if !exists(&app.join("Update.exe")) {
            continue;
        }
        let Ok(sub) = list(&app) else { continue };
        let mut vers: Vec<(Vec<u64>, PathBuf)> = sub
            .filter(|s| s.is_dir() && !s.is_reparse())
            .filter_map(|s| squirrel_version(&s.lname()).map(|v| (v, app.join(&s.name))))
            .collect();
        if vers.len() < 2 {
            continue;
        }
        vers.sort();
        vers.pop(); // the newest stays
        for (_, p) in vers {
            if c.dry {
                let (b, f, _) = tree_size(&p, c.cancel);
                c.st.bytes += b;
                c.st.files += f;
                continue;
            }
            if !folder_free(&p) {
                log_line(format!("in use, skipped {}", p.display()));
                continue;
            }
            let mut st = Stats::default();
            delete_tree(&p, &mut st, c.cancel);
            c.st.bytes += st.bytes;
            c.st.files += st.files;
        }
    }
}

/// Downloaded installers and pending updates (Squirrel, electron-updater `<app>-updater`).
fn cat_updaters(c: &mut Ctx) {
    let la = local_app_data();
    clean_dir_all(c, &j(&la, "SquirrelTemp"));
    let Ok(it) = list(&la) else { return };
    for e in it {
        if !e.is_dir() || e.is_reparse() || !e.lname().ends_with("-updater") {
            continue;
        }
        let d = la.join(&e.name);
        clean_file(c, &d.join("installer.exe"));
        clean_dir_all(c, &d.join("pending"));
    }
}

/// Unreal Engine games (VALORANT, PUBG, Fortnite…): `Saved\Logs`, `Saved\Crashes` and the
/// embedded browser caches `Saved\webcache*`. Never `Saved\Config` or save games.
fn cat_gamelogs(c: &mut Ctx) {
    let la = local_app_data();
    let Ok(it) = list(&la) else { return };
    let o = DirOpts { min_age_hours: 1.0, ..Default::default() };
    for e in it {
        if c.cancelled() {
            break;
        }
        if !e.is_dir() || e.is_reparse() {
            continue;
        }
        let saved = la.join(&e.name).join("Saved");
        if !is_real_dir(&saved) {
            continue;
        }
        clean_dir(c, &saved.join("Logs"), &o);
        clean_dir(c, &saved.join("Crashes"), &o);
        if let Ok(sub) = list(&saved) {
            for s in sub {
                if s.is_dir() && !s.is_reparse() && s.lname().starts_with("webcache") {
                    clean_dir_all(c, &saved.join(&s.name));
                }
            }
        }
    }
}

fn cat_shaders(c: &mut Ctx) {
    let (la, ll) = (local_app_data(), local_low());
    for d in [
        "D3DSCache",
        "NVIDIA\\DXCache",
        "NVIDIA\\GLCache",
        "NVIDIA Corporation\\NV_Cache",
        "AMD\\DxCache",
        "AMD\\DxcCache",
        "AMD\\VkCache",
        "AMD\\GLCache",
        "AMD\\DX9Cache",
    ] {
        clean_dir_all(c, &j(&la, d));
    }
    if !ll.as_os_str().is_empty() {
        for d in ["NVIDIA\\PerDriverVersion\\DXCache", "NVIDIA\\PerDriverVersion\\GLCache", "Intel\\ShaderCache", "AMD\\DxCache", "AMD\\VkCache"] {
            clean_dir_all(c, &j(&ll, d));
        }
    }
}

fn cat_dumps(c: &mut Ctx) {
    let la = local_app_data();
    clean_dir_all(c, &j(&la, "CrashDumps"));
    for d in ["ReportArchive", "ReportQueue", "Temp"] {
        clean_dir_all(c, &j(&la, &format!("Microsoft\\Windows\\WER\\{d}")));
    }
}

fn cat_packages(c: &mut Ctx) {
    let (la, up) = (local_app_data(), user_profile());
    for d in ["npm-cache", "uv\\cache", "pip\\Cache", "Yarn\\Cache", "Yarn\\Berry\\cache", "NuGet\\v3-cache", "NuGet\\plugins-cache"] {
        clean_dir_all(c, &j(&la, d));
    }
    clean_dir_all(c, &j(&up, ".bun\\install\\cache"));
    // pnpm: only prune unreferenced packages through pnpm itself; skip the store without pnpm.
    let store = j(&la, "pnpm\\store");
    if let Some(pnpm) = proc::which("pnpm") {
        if is_real_dir(&store) {
            if c.dry {
                c.st.unknown = true;
                return;
            }
            let before = tree_size(&store, c.cancel).0;
            let p = proc::run(&pnpm, "store prune", Duration::from_secs(15 * 60), c.cancel, None, 1 << 20);
            let after = tree_size(&store, c.cancel).0;
            log_line(format!("pnpm store prune exit {:?}", p.code));
            c.st.bytes += before.saturating_sub(after);
        }
    }
}

fn cat_gradle(c: &mut Ctx) {
    clean_dir_all(c, &j(&user_profile(), ".gradle\\caches"));
}

fn cat_downloads(c: &mut Ctx) {
    let dl = downloads_dir();
    if dl.as_os_str().len() < 4 || !is_real_dir(&dl) {
        return;
    }
    let max_age = c.download_days.max(1) as f64 * 24.0;
    let mut batch = Vec::new();
    let mut sizes = Vec::new();
    let Ok(it) = list(&dl) else { return };
    for e in it {
        if c.cancelled() {
            break;
        }
        if e.attr & (A_REPARSE | A_SYSTEM) != 0 || e.lname() == "desktop.ini" {
            continue;
        }
        let p = dl.join(&e.name);
        let (size, files, t) = if e.is_dir() {
            let (s, f, inner) = tree_size(&p, c.cancel);
            (s, f, e.newest().max(inner))
        } else {
            (e.size, 1, e.newest())
        };
        if age_hours(t) < max_age {
            continue;
        }
        c.st.bytes += size;
        c.st.files += files;
        if !c.dry {
            batch.push(p);
            sizes.push(size);
        }
    }
    if !c.dry && !batch.is_empty() && !recycle(&batch) {
        // Count only what actually left the folder.
        let left: u64 = batch.iter().zip(&sizes).filter(|(p, _)| exists(p)).map(|(_, s)| *s).sum();
        c.st.bytes = c.st.bytes.saturating_sub(left);
    }
}

// ---- administrator categories ------------------------------------------------------------------

fn cat_win_temp(c: &mut Ctx) {
    let o = DirOpts { min_age_hours: 24.0, ..Default::default() };
    clean_dir(c, &j(&windows_dir(), "Temp"), &o);
}

fn cat_sys_dumps(c: &mut Ctx) {
    let (pd, wd) = (program_data(), windows_dir());
    for d in ["ReportArchive", "ReportQueue", "Temp"] {
        clean_dir_all(c, &j(&pd, &format!("Microsoft\\Windows\\WER\\{d}")));
    }
    clean_dir_all(c, &j(&wd, "Minidump"));
    let dmp = DirOpts { patterns: vec!["*.dmp"], ..Default::default() };
    clean_dir(c, &j(&wd, "LiveKernelReports"), &dmp);
    clean_file(c, &j(&wd, "MEMORY.DMP"));
}

fn service_dir(c: &mut Ctx, service: &str, dir: &Path) {
    if c.dry {
        clean_dir_all(c, dir);
        return;
    }
    let Some(was_running) = admin::stop_service(service) else {
        log_line(format!("skipped (service busy) {}", dir.display()));
        return;
    };
    clean_dir_all(c, dir);
    if was_running {
        admin::start_service(service);
    }
}

fn cat_update(c: &mut Ctx) {
    service_dir(c, "wuauserv", &j(&windows_dir(), "SoftwareDistribution\\Download"));
}

fn cat_delivery(c: &mut Ctx) {
    service_dir(c, "DoSvc", &j(&windows_dir(), "ServiceProfiles\\NetworkService\\AppData\\Local\\Microsoft\\Windows\\DeliveryOptimization\\Cache"));
}

fn cat_logs(c: &mut Ctx) {
    let mut o = DirOpts { min_age_hours: 7.0 * 24.0, recurse: false, remove_empty_dirs: false, patterns: vec!["*.log", "*.cab"], ..Default::default() };
    clean_dir(c, &j(&windows_dir(), "Logs\\CBS"), &o);
    o.patterns = vec!["*.log"];
    clean_dir(c, &j(&windows_dir(), "Logs\\DISM"), &o);
}

fn cat_dism(c: &mut Ctx) {
    if c.dry {
        c.st.unknown = true;
        return;
    }
    let sys = system_drive();
    let before = free_space(&sys);
    let p = proc::run(
        &j(&windows_dir(), "System32\\Dism.exe"),
        "/Online /Cleanup-Image /StartComponentCleanup /English",
        Duration::from_secs(3 * 3600),
        c.cancel,
        None,
        1 << 20,
    );
    let after = free_space(&sys);
    log_line(format!("DISM StartComponentCleanup exit {:?}", p.code));
    c.st.bytes += after.saturating_sub(before);
}

/// Every category, in run order (the Recycle Bin is emptied before old downloads move into it).
pub fn categories() -> &'static [Category] {
    macro_rules! cat {
        ($id:literal, $label:literal, $hint:literal, $admin:expr, $on:expr, $sched:expr, $f:ident) => {
            Category { id: $id, label: $label, hint: $hint, admin: $admin, def_on: $on, scheduled: $sched, run: $f }
        };
    }
    static V: &[Category] = &[
        cat!("recycle", "Recycle Bin", "Empties the Recycle Bin", false, true, true, cat_recycle),
        cat!("temp", "Temporary files", "Your Temp folder (files older than 24 hours) and WSLg trace logs", false, true, true, cat_temp),
        cat!("browser", "Browser caches", "Chrome, Edge, Brave, Opera, Vivaldi and Firefox caches only. Never cookies, history, passwords or tabs", false, true, true, cat_browser),
        cat!("shaders", "Shader caches", "DirectX, NVIDIA, AMD and Intel. Games rebuild them on next launch", false, true, true, cat_shaders),
        cat!("pkg", "Package manager caches", "npm, pnpm (prune), uv, bun, pip, Yarn and NuGet", false, true, true, cat_packages),
        cat!("thumbs", "Thumbnail and icon cache", "Files in use are skipped; Windows rebuilds them", false, true, true, cat_thumbs),
        cat!("dumps", "Crash dumps and error reports", "Your crash dumps and Windows Error Reporting files", false, true, true, cat_dumps),
        cat!("appcache", "App caches", "Discord, Teams, Slack, Notion, VS Code, Steam and other apps built on Chromium. Never messages, logins or settings", false, true, true, cat_appcache),
        cat!("oldversions", "Old app versions", "Older copies kept by apps that update themselves (Discord, GitHub Desktop, Slack…). Versions in use are skipped", false, true, true, cat_oldversions),
        cat!("updaters", "Leftover update installers", "Downloaded installers and pending updates; apps download them again when needed", false, true, true, cat_updaters),
        cat!("gamelogs", "Game logs and crash reports", "Logs, crash reports and web caches of Unreal Engine games (VALORANT, PUBG, Fortnite…). Never saves or settings", false, true, true, cat_gamelogs),
        cat!("wintemp", "Windows temporary files", "Windows\\Temp, files older than 24 hours", true, true, true, cat_win_temp),
        cat!("syswer", "System crash dumps and error reports", "Memory dumps, minidumps and system error reports", true, true, true, cat_sys_dumps),
        cat!("update", "Windows Update downloads", "Already-installed update files. The update service is paused while cleaning", true, true, true, cat_update),
        cat!("delivery", "Delivery Optimization cache", "Update files shared with other PCs", true, true, true, cat_delivery),
        cat!("logs", "Windows logs", "CBS and DISM logs older than 7 days", true, true, true, cat_logs),
        cat!("gradle", "Gradle caches", "Projects download their dependencies again", false, false, false, cat_gradle),
        cat!("downloads", "Old downloads", "Moves old files from Downloads to the Recycle Bin", false, false, false, cat_downloads),
        cat!("dism", "Component store cleanup (DISM)", "Removes superseded Windows components. Can take a long time", true, false, true, cat_dism),
    ];
    V
}

/// Category by id.
pub fn category(id: &str) -> Option<&'static Category> {
    categories().iter().find(|c| c.id == id)
}

/// Result of [`run_categories`].
#[derive(Clone, Debug, Default)]
pub struct RunResult {
    /// Per category.
    pub per: BTreeMap<String, Stats>,
    /// Total bytes.
    pub total: u64,
    /// The UAC prompt was declined / failed.
    pub admin_declined: bool,
    /// Admin categories were skipped (no helper allowed).
    pub admin_skipped: bool,
    /// Cancelled.
    pub cancelled: bool,
}

static BUSY: AtomicBool = AtomicBool::new(false);

/// Claim the "one cleaning job at a time" flag (UI scan/clean, scheduled run).
pub fn try_busy() -> bool {
    BUSY.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_ok()
}
/// Release it.
pub fn end_busy() {
    BUSY.store(false, Ordering::SeqCst);
}
/// Is a cleaning job running?
pub fn busy() -> bool {
    BUSY.load(Ordering::SeqCst)
}

fn read_result(path: &Path) -> BTreeMap<String, Stats> {
    let mut r = BTreeMap::new();
    let Ok(s) = std::fs::read_to_string(path) else { return r };
    for line in s.lines() {
        let Some((id, rest)) = line.split_once('=') else { continue };
        let Some((b, f)) = rest.split_once(',') else { continue };
        r.insert(id.to_string(), Stats { bytes: b.trim().parse().unwrap_or(0), files: f.trim().parse().unwrap_or(0), ..Default::default() });
    }
    r
}

/// Serialise results for the elevated helper's `--out` file (`id=bytes,files` lines).
pub fn write_result(per: &BTreeMap<String, Stats>) -> String {
    per.iter().map(|(id, st)| format!("{id}={},{}\n", st.bytes, st.files)).collect()
}

/// Run (or measure, `dry`) the given categories, blocking. Admin categories run in-process
/// when elevated; otherwise through the elevated helper (one UAC prompt) when `allow_helper`,
/// else they are skipped. `on_cat` is called after each category.
pub fn run_categories(
    ids: &[&str],
    dry: bool,
    allow_helper: bool,
    download_days: u32,
    cancel: Option<&Cancel>,
    mut on_cat: impl FnMut(&str, &Stats),
) -> RunResult {
    let mut out = RunResult::default();
    let admin = proc::elevated();
    let mut helper_ids: Vec<&str> = Vec::new();
    for cat in categories() {
        if !ids.contains(&cat.id) {
            continue;
        }
        if cancelled(cancel) {
            out.cancelled = true;
            break;
        }
        if cat.admin && !admin && !dry {
            if allow_helper {
                helper_ids.push(cat.id);
            } else {
                out.admin_skipped = true;
            }
            continue;
        }
        let mut c = Ctx::new(dry, cancel);
        c.download_days = download_days;
        if !dry {
            log_line(format!("== {}", cat.id));
        }
        (cat.run)(&mut c);
        out.per.insert(cat.id.to_string(), c.st);
        out.total += c.st.bytes;
        on_cat(cat.id, &c.st);
    }
    if !helper_ids.is_empty() && !cancelled(cancel) {
        let file = kinora_shell_core::util::data_dir().join(format!("cleaner-result-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&file);
        log_flush();
        let args = format!("--clean-admin {} --out {}", helper_ids.join(","), proc::quote_arg(&file.to_string_lossy()));
        match proc::run_elevated_self(&args, Duration::from_secs(4 * 3600)) {
            proc::Elevated::Exit(_) => {
                let res = read_result(&file);
                for id in &helper_ids {
                    let st = res.get(*id).copied().unwrap_or_default();
                    out.per.insert(id.to_string(), st);
                    out.total += st.bytes;
                    on_cat(id, &st);
                }
            }
            _ => out.admin_declined = true,
        }
        let _ = std::fs::remove_file(&file);
    }
    log_flush();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn category_table() {
        let ids: Vec<&str> = categories().iter().map(|c| c.id).collect();
        // Recycle Bin is emptied before old downloads are moved into it.
        assert!(ids.iter().position(|i| *i == "recycle") < ids.iter().position(|i| *i == "downloads"));
        // Old downloads and Gradle never run automatically and are off by default.
        for id in ["downloads", "gradle"] {
            let c = category(id).unwrap();
            assert!(!c.scheduled && !c.def_on);
        }
        assert!(category("nope").is_none());
    }

    #[test]
    fn squirrel_versions() {
        assert_eq!(squirrel_version("app-1.0.9270"), Some(vec![1, 0, 9270]));
        assert_eq!(squirrel_version("app-3.3.3"), Some(vec![3, 3, 3]));
        assert_eq!(squirrel_version("packages"), None);
        assert_eq!(squirrel_version("app-1.0-beta"), None);
        // Numeric, not text, order: 1.0.10 is newer than 1.0.9.
        let mut v = [squirrel_version("app-1.0.10").unwrap(), squirrel_version("app-1.0.9").unwrap()];
        v.sort();
        assert_eq!(v[1], vec![1, 0, 10]);
    }

    #[test]
    fn app_user_data_detection() {
        let t = crate::test_dir();
        let d = t.path();
        assert!(!is_app_user_data(d));
        std::fs::write(d.join("Preferences"), "{}").unwrap();
        assert!(!is_app_user_data(d), "Preferences alone is not enough");
        std::fs::create_dir(d.join("Code Cache")).unwrap();
        assert!(is_app_user_data(d));
        let e = d.join("webview");
        std::fs::create_dir(&e).unwrap();
        std::fs::write(e.join("Local State"), "{}").unwrap();
        assert!(is_app_user_data(&e));
    }

    #[test]
    fn appcache_keeps_logins() {
        // Cache folders go; cookies, Local Storage, IndexedDB and CacheStorage stay.
        let t = crate::test_dir();
        let d = t.path();
        for sub in ["Cache\\Cache_Data", "Code Cache\\js", "Local Storage\\leveldb", "IndexedDB\\x", "Service Worker\\CacheStorage\\a"] {
            std::fs::create_dir_all(d.join(sub)).unwrap();
            std::fs::write(d.join(sub).join("f"), "x").unwrap();
        }
        std::fs::write(d.join("Cookies"), "x").unwrap();
        std::fs::write(d.join("Local State"), "{}").unwrap();
        let mut c = Ctx::new(false, None);
        chromium(&mut c, d);
        assert!(!d.join("Cache\\Cache_Data\\f").exists());
        assert!(!d.join("Code Cache\\js\\f").exists());
        for keep in ["Local Storage\\leveldb\\f", "IndexedDB\\x\\f", "Service Worker\\CacheStorage\\a\\f", "Cookies", "Local State"] {
            assert!(d.join(keep).exists(), "{keep} must stay");
        }
    }

    /// Measure (dry run, nothing deleted) the app categories on this PC:
    /// `cargo test -p kinora-clean -- --ignored measure_here --nocapture`.
    #[test]
    #[ignore]
    fn measure_here() {
        let c = Ctx::new(true, None);
        for d in app_user_data_dirs(&c) {
            println!("app data: {}", d.display());
        }
        for id in ["appcache", "oldversions", "updaters", "gamelogs"] {
            let mut c = Ctx::new(true, None);
            (category(id).unwrap().run)(&mut c);
            println!("{id}: {} in {} files", fmt_size(c.st.bytes), c.st.files);
        }
    }

    #[test]
    fn new_categories_listed() {
        for id in ["appcache", "oldversions", "updaters", "gamelogs"] {
            let c = category(id).unwrap();
            assert!(!c.admin && c.def_on);
        }
    }

    #[test]
    fn result_roundtrip() {
        let mut m = BTreeMap::new();
        m.insert("wintemp".to_string(), Stats { bytes: 123, files: 4, ..Default::default() });
        let dir = crate::test_dir();
        let f = dir.path().join("r.txt");
        std::fs::write(&f, write_result(&m)).unwrap();
        let back = read_result(&f);
        assert_eq!(back.get("wintemp").unwrap().bytes, 123);
        assert_eq!(back.get("wintemp").unwrap().files, 4);
    }
}
