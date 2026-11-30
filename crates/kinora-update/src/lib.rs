//! # kinora-update — new versions from GitHub Releases
//!
//! * **Check** (on by default, `update.check`): about once a day, a minute or so after Kinora
//!   starts and then hourly while it runs, Kinora asks GitHub for the latest release of
//!   `drsamiadel/kinora` ([`fetch_latest`]). Only the public release list is read; nothing
//!   about the user or the PC is sent (the request carries a generic `Kinora/<version>`
//!   user agent).
//! * **Ask**: a newer version shows a notch card — "Update now" / "Skip this version" (and the
//!   card's own "Don't show again") — never an automatic install. Settings → General shows the
//!   same choice, a "Check now" button and the progress.
//! * **Install** ([`install`]): download `Kinora.zip`, check its size and the SHA-256 GitHub
//!   publishes, unpack it, swap the files of the running Kinora ([`install::apply`]) and
//!   restart (the app's `"update-restart"` route). Not while recording.
//!
//! `KINORA_FAKE_VERSION=0.0.1` pretends to be an older Kinora (testing the flow).
#![warn(missing_docs)]

pub mod install;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::Value;

use kinora_shell_core::runtime::{self, TimerId};
use kinora_shell_core::services::{self, Hint, HintAction};
use kinora_shell_core::settings::{self, button, header, live_note, toggle};
use kinora_shell_core::{tr, trf, util, Module};

/// Latest release (GitHub REST API).
pub const API_LATEST: &str = "https://api.github.com/repos/drsamiadel/kinora/releases/latest";
/// The page people can download from by hand.
pub const RELEASES_PAGE: &str = "https://github.com/drsamiadel/kinora/releases/latest";
/// The small update package: Kinora without the bundled FFmpeg (`bin\`), so an update does
/// not download FFmpeg again every time.
pub const ASSET_UPDATE: &str = "Kinora-update.zip";
/// The full package for new installs (with FFmpeg); the fallback when a release has no
/// update package (then `bin\` is left as it is when FFmpeg is already there).
pub const ASSET: &str = "Kinora.zip";
/// Generic user agent (GitHub's API requires one).
pub const USER_AGENT: &str = concat!("Kinora/", env!("CARGO_PKG_VERSION"));
/// Hint kind of the notch card (its "Don't show again" key).
pub const KIND: &str = "update.available";
/// The app's route that restarts Kinora from the new files.
pub const RESTART_ROUTE: &str = "update-restart";

/// Settings keys.
pub mod keys {
    /// Check for updates (default on).
    pub const CHECK: &str = "update.check";
    /// A version the user chose to skip.
    pub const SKIP: &str = "update.skip";
    /// Unix time of the last successful check.
    pub const LAST: &str = "update.lastCheck";
}

/// Check again after this long.
const EVERY: f64 = 20.0 * 3600.0;
const G_UPDATE: &str = "\u{E777}";

/// The version this Kinora reports (`KINORA_FAKE_VERSION` overrides it for testing).
pub fn current() -> String {
    std::env::var("KINORA_FAKE_VERSION").ok().filter(|v| parse_version(v).is_some()).unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned())
}

/// `"v1.2.3"` / `"1.2.3-beta"` → `(1, 2, 3)`; `None` when it is not a version.
pub fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let s = s.trim().trim_start_matches(['v', 'V']);
    let core = s.split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u64>());
    let a = it.next()?.ok()?;
    let b = it.next().unwrap_or(Ok(0)).ok()?;
    let c = it.next().unwrap_or(Ok(0)).ok()?;
    Some((a, b, c))
}

/// Is `latest` newer than `current`?
pub fn is_newer(latest: &str, current: &str) -> bool {
    matches!((parse_version(latest), parse_version(current)), (Some(l), Some(c)) if l > c)
}

/// A published release with its Kinora.zip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// `"0.1.2"` (tag without the `v`).
    pub version: String,
    /// Release page.
    pub page: String,
    /// Release notes (Markdown).
    pub notes: String,
    /// Download URL of Kinora.zip.
    pub url: String,
    /// Its size in bytes.
    pub size: u64,
    /// Its SHA-256 (hex) when GitHub publishes one.
    pub sha256: Option<String>,
    /// The full package (with `bin\`) rather than the small update package.
    pub full: bool,
}

/// Read a release from GitHub's JSON: the small update package when the release has one,
/// else the full Kinora.zip. `None` without a version tag or either asset.
pub fn parse_release(v: &Value) -> Option<Release> {
    if v["draft"].as_bool() == Some(true) || v["prerelease"].as_bool() == Some(true) {
        return None;
    }
    let tag = v["tag_name"].as_str()?;
    parse_version(tag)?;
    let assets = v["assets"].as_array()?;
    let find = |name: &str| assets.iter().find(|a| a["name"].as_str() == Some(name));
    let (asset, full) = match find(ASSET_UPDATE) {
        Some(a) => (a, false),
        None => (find(ASSET)?, true),
    };
    let url = asset["browser_download_url"].as_str()?.to_owned();
    if !url.starts_with("https://github.com/") {
        return None;
    }
    Some(Release {
        version: tag.trim_start_matches(['v', 'V']).to_owned(),
        page: v["html_url"].as_str().unwrap_or(RELEASES_PAGE).to_owned(),
        notes: v["body"].as_str().unwrap_or("").to_owned(),
        url,
        size: asset["size"].as_u64().unwrap_or(0),
        sha256: asset["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).map(str::to_owned),
        full,
    })
}

/// Ask GitHub for the latest release (blocking; call off the shell thread).
pub fn fetch_latest() -> Result<Release, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .user_agent(USER_AGENT)
        .http_status_as_error(false)
        .build()
        .into();
    let resp = agent.get(API_LATEST).header("Accept", "application/vnd.github+json").call().map_err(|e| format!("{e}"))?;
    let status = resp.status().as_u16();
    if status != 200 {
        return Err(format!("GitHub answered HTTP {status}"));
    }
    let body = resp.into_body().with_config().limit(2 * 1024 * 1024).read_to_string().map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    parse_release(&v).ok_or_else(|| "the latest release has no Kinora download".to_string())
}

// ---- state ---------------------------------------------------------------------------------

#[derive(Default)]
struct State {
    checking: bool,
    available: Option<Release>,
    /// Bytes done / total while downloading.
    progress: Option<(u64, u64)>,
    /// Unpacking / copying files.
    applying: bool,
    error: Option<String>,
    /// The last check found nothing newer.
    up_to_date: bool,
}

static STATE: Mutex<State> = Mutex::new(State { checking: false, available: None, progress: None, applying: false, error: None, up_to_date: false });
static CANCEL: AtomicBool = AtomicBool::new(false);
static APP_EXE: OnceLock<PathBuf> = OnceLock::new();

/// The `kinora.exe` this process started from (remembered before an update renames it).
pub fn app_exe() -> PathBuf {
    APP_EXE.get_or_init(|| std::env::current_exe().unwrap_or_else(|_| PathBuf::from(install::EXE))).clone()
}

fn busy() -> bool {
    let s = STATE.lock();
    s.progress.is_some() || s.applying
}

/// Is an update downloaded or being installed right now?
pub fn installing() -> bool {
    busy()
}

/// The newer release found by the last check, if any.
pub fn available() -> Option<Release> {
    STATE.lock().available.clone()
}

/// One line for Settings → General.
pub fn status_text() -> String {
    let s = STATE.lock();
    if let Some((done, total)) = s.progress {
        let pct = if total > 0 { done * 100 / total } else { 0 };
        return trf!("Downloading the update… %d%%", pct);
    }
    if s.applying {
        return tr("Installing the update…");
    }
    if s.checking {
        return tr("Checking for updates…");
    }
    if let Some(e) = &s.error {
        return trf!("The last update attempt failed: %s", e);
    }
    if let Some(r) = &s.available {
        return trf!("Kinora %s is available (you have %s).", r.version, current());
    }
    if s.up_to_date {
        return trf!("Kinora %s is up to date.", current());
    }
    trf!("You have Kinora %s.", current())
}

// ---- check ---------------------------------------------------------------------------------

/// Check now on a background thread. `manual`: the user asked (always answers, even "up to
/// date", and ignores "skip this version").
pub fn check_now(manual: bool) {
    {
        let mut s = STATE.lock();
        if s.checking || s.progress.is_some() || s.applying {
            return;
        }
        s.checking = true;
        s.error = None;
    }
    let spawned = std::thread::Builder::new().name("kinora-update-check".into()).spawn(move || {
        let r = fetch_latest();
        runtime::post(move || on_checked(r, manual));
    });
    if spawned.is_err() {
        STATE.lock().checking = false;
    }
}

fn on_checked(r: Result<Release, String>, manual: bool) {
    STATE.lock().checking = false;
    match r {
        Ok(rel) => {
            settings::set_str(keys::LAST, &format!("{}", util::now() as i64));
            if is_newer(&rel.version, &current()) {
                log::info!("update: {} is available (this is {})", rel.version, current());
                {
                    let mut s = STATE.lock();
                    s.available = Some(rel.clone());
                    s.up_to_date = false;
                }
                let skipped = settings::get_str(keys::SKIP, "") == rel.version;
                if manual || (!skipped && !kinora_hints::is_never(KIND)) {
                    offer(&rel);
                }
            } else {
                {
                    let mut s = STATE.lock();
                    s.available = None;
                    s.up_to_date = true;
                }
                if manual {
                    services::notch_toast(G_UPDATE, &tr("Kinora is up to date"), &trf!("You have the latest version, %s.", current()), 3500);
                }
            }
        }
        Err(e) => {
            log::warn!("update: check failed: {e}");
            if manual {
                STATE.lock().error = Some(e.clone());
                services::notify(&tr("Could not check for updates"), &e);
            }
        }
    }
}

/// Ask the user (notch card; a notification when the notch is off).
fn offer(rel: &Release) {
    let v = rel.version.clone();
    let title = trf!("Kinora %s is available", rel.version);
    let text = tr("Update now? Kinora restarts by itself.");
    let shown = services::show_hint(
        Hint::new(KIND, &rel.version, G_UPDATE, title.clone(), text)
            .action(tr("Update now"), HintAction::Run(Arc::new(install)))
            .action(tr("Skip this version"), HintAction::Run(Arc::new(move || settings::set_str(keys::SKIP, &v)))),
    );
    if !shown {
        services::notify(&title, &tr("Open Settings → General to install it."));
    }
}

fn due() -> bool {
    if !settings::get_bool(keys::CHECK, true) {
        return false;
    }
    let last: f64 = settings::get_str(keys::LAST, "0").parse().unwrap_or(0.0);
    util::now() - last >= EVERY
}

// ---- install -------------------------------------------------------------------------------

/// Download, verify and install the available update, then restart Kinora (any thread).
pub fn install() {
    if kinora_hints::recording() {
        services::notch_toast(G_UPDATE, &tr("Update after the recording"), &tr("Finish the recording, then install the update from Settings → General."), 4000);
        return;
    }
    let Some(rel) = available() else {
        check_now(true);
        return;
    };
    {
        let mut s = STATE.lock();
        if s.progress.is_some() || s.applying {
            return;
        }
        s.progress = Some((0, rel.size));
        s.error = None;
    }
    CANCEL.store(false, Ordering::SeqCst);
    let exe = app_exe();
    services::notch_toast(G_UPDATE, &trf!("Updating to Kinora %s", rel.version), &tr("Downloading… Kinora restarts by itself when it is ready."), 3500);
    let spawned = std::thread::Builder::new().name("kinora-update-install".into()).spawn(move || {
        let r = (|| -> Result<usize, String> {
            let zip = install::download(&rel, &CANCEL, |d, t| STATE.lock().progress = Some((d, t)))?;
            {
                let mut s = STATE.lock();
                s.progress = None;
                s.applying = true;
            }
            let root = install::unpack(&zip)?;
            let dir = exe.parent().ok_or("unknown Kinora folder")?.to_path_buf();
            // A full package also carries FFmpeg: keep the copy this PC already has.
            let keep_bin = rel.full && dir.join("bin").join("ffmpeg.exe").is_file();
            let n = install::apply(&root, &dir, if keep_bin { &["bin"] } else { &[] })?;
            let _ = std::fs::remove_dir_all(install::work_dir());
            Ok(n)
        })();
        {
            let mut s = STATE.lock();
            s.progress = None;
            s.applying = false;
        }
        match r {
            Ok(n) => {
                log::info!("update: installed {} ({n} files), restarting", rel.version);
                runtime::post(|| services::open_tool(RESTART_ROUTE));
            }
            Err(e) => {
                log::warn!("update: install failed: {e}");
                STATE.lock().error = Some(e.clone());
                runtime::post(move || {
                    services::notify_important(&tr("Kinora could not update"), &trf!("%s. You can download the new version from GitHub instead (Settings → General).", e));
                });
            }
        }
    });
    if spawned.is_err() {
        STATE.lock().progress = None;
    }
}

/// Stop a download in progress.
pub fn cancel() {
    CANCEL.store(true, Ordering::SeqCst);
}

// ---- settings + module ---------------------------------------------------------------------

/// The "Updates" section of Settings → General.
pub fn settings_items() -> Vec<settings::Item> {
    vec![
        header("Updates"),
        toggle(keys::CHECK, "Check for updates", true)
            .hint("Once a day Kinora asks GitHub whether a new version is out, and asks you before installing it. Nothing about you or this PC is sent."),
        live_note("Update status", status_text),
        button("Check now", || check_now(true)).visible_if(|| !busy() && !STATE.lock().checking),
        button("Install the update", install).visible_if(|| available().is_some() && !busy()),
        button("Cancel the download", cancel).visible_if(|| STATE.lock().progress.is_some()),
        button("Release notes on GitHub", || {
            let page = available().map(|r| r.page).unwrap_or_else(|| RELEASES_PAGE.to_owned());
            util::open(&page, "", false);
        }),
    ]
}

/// Shell-thread module: periodic checks and cleanup after an update.
#[derive(Default)]
struct UpdateModule {
    timers: Vec<TimerId>,
}

impl Module for UpdateModule {
    fn id(&self) -> &'static str {
        "update"
    }
    fn order(&self) -> i32 {
        150
    }
    fn start(&mut self) {
        let exe = app_exe();
        if let Some(dir) = exe.parent().map(|d| d.to_path_buf()) {
            let _ = std::thread::Builder::new().name("kinora-update-cleanup".into()).spawn(move || {
                let n = install::remove_old_files(&dir);
                if n > 0 {
                    log::info!("update: removed {n} old files");
                }
            });
        }
        let first = if std::env::var_os("KINORA_FAKE_VERSION").is_some() { 5_000 } else { 90_000 };
        self.timers.push(runtime::after(first, || {
            if due() || std::env::var_os("KINORA_FAKE_VERSION").is_some() {
                check_now(false);
            }
        }));
        self.timers.push(runtime::every(3_600_000, || {
            if due() {
                check_now(false);
            }
        }));
    }
    fn stop(&mut self) {
        for t in self.timers.drain(..) {
            runtime::cancel(t);
        }
        cancel();
    }
    fn on_setting(&mut self, key: &str) {
        if key == keys::CHECK && settings::get_bool(keys::CHECK, true) && due() {
            self.timers.push(runtime::after(5_000, || check_now(false)));
        }
    }
}

/// Shell-thread modules of this crate.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(UpdateModule::default())]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert_eq!(parse_version("v0.1.1"), Some((0, 1, 1)));
        assert_eq!(parse_version("1.2"), Some((1, 2, 0)));
        assert_eq!(parse_version("2.0.0-beta.1"), Some((2, 0, 0)));
        assert_eq!(parse_version("latest"), None);
        assert!(is_newer("v0.1.2", "0.1.1"));
        assert!(is_newer("0.2.0", "0.1.9"));
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(!is_newer("0.1.1", "0.1.1"));
        assert!(!is_newer("0.1.0", "0.1.1"));
        assert!(!is_newer("garbage", "0.1.1"));
    }

    #[test]
    fn reads_a_github_release() {
        let v: Value = serde_json::from_str(
            r#"{"tag_name":"v0.1.2","html_url":"https://github.com/drsamiadel/kinora/releases/tag/v0.1.2","body":"notes",
               "draft":false,"prerelease":false,
               "assets":[{"name":"other.zip","browser_download_url":"https://github.com/x/other.zip","size":1},
                         {"name":"Kinora.zip","browser_download_url":"https://github.com/drsamiadel/kinora/releases/download/v0.1.2/Kinora.zip","size":103000000,
                          "digest":"sha256:ab12"}]}"#,
        )
        .unwrap();
        let r = parse_release(&v).unwrap();
        assert_eq!(r.version, "0.1.2");
        assert_eq!(r.size, 103_000_000);
        assert_eq!(r.sha256.as_deref(), Some("ab12"));
        assert!(r.url.ends_with("/v0.1.2/Kinora.zip"));
        assert!(r.full, "no update package: the full one");

        let mut small = v.clone();
        small["assets"].as_array_mut().unwrap().push(serde_json::json!({"name":"Kinora-update.zip",
            "browser_download_url":"https://github.com/drsamiadel/kinora/releases/download/v0.1.2/Kinora-update.zip","size":25000000}));
        let r = parse_release(&small).unwrap();
        assert!(!r.full && r.url.ends_with("/Kinora-update.zip") && r.size == 25_000_000, "the update package wins");

        let mut pre = v.clone();
        pre["prerelease"] = Value::Bool(true);
        assert_eq!(parse_release(&pre), None, "pre-releases are not offered");
        let mut foreign = v.clone();
        foreign["assets"][1]["browser_download_url"] = Value::String("https://evil.example/Kinora.zip".into());
        assert_eq!(parse_release(&foreign), None, "only GitHub download URLs");
    }

    /// The real GitHub API: `cargo test -p kinora-update -- --ignored live --nocapture`.
    #[test]
    #[ignore]
    fn live_latest_release() {
        let r = fetch_latest().unwrap();
        println!("{r:?}");
        assert!(r.size > 1_000_000);
    }

    /// Downloads the real latest Kinora.zip and installs it into a temp folder (no restart):
    /// `cargo test -p kinora-update -- --ignored live_install --nocapture`.
    #[test]
    #[ignore]
    fn live_install_into_temp() {
        let r = fetch_latest().unwrap();
        let zip = install::download(&r, &AtomicBool::new(false), |_, _| {}).unwrap();
        let root = install::unpack(&zip).unwrap();
        let dst = std::env::temp_dir().join("kinora-update-live");
        let _ = std::fs::remove_dir_all(&dst);
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(dst.join(install::EXE), b"old").unwrap();
        let n = install::apply(&root, &dst, &[]).unwrap();
        println!("installed {n} files into {}", dst.display());
        assert!(std::fs::metadata(dst.join(install::EXE)).unwrap().len() > 1_000_000);
        let _ = std::fs::remove_dir_all(&dst);
        let _ = std::fs::remove_dir_all(install::work_dir());
    }
}
