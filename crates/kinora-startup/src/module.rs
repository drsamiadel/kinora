//! Shell-thread module: the "Startup & performance" Settings page and the optional "one app
//! keeps the processor busy" notch alert. On stop it resumes processes Kinora suspended and
//! restores priorities it lowered.
//!
//! Settings keys: `startup.showWindowsTasks` (false), `startup.gpu` (true), `startup.hogAlert`
//! (false), `startup.hogPercent` (80).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use kinora_shell_core::runtime::Module;
use kinora_shell_core::settings::{self, button, header, note, slider, toggle};
use kinora_shell_core::{services, tr, trf, util};

use crate::engine::KEY_WINDOWS_TASKS;
use crate::util::{abort_waits, Background};
use crate::{actions, fileinfo, ops, procs, protected};

/// Settings key: show the GPU column.
pub const KEY_GPU: &str = "startup.gpu";
/// Settings key: notch alert for a busy app.
pub const KEY_ALERT: &str = "startup.hogAlert";
/// Settings key: alert threshold (% of the whole processor).
pub const KEY_PERCENT: &str = "startup.hogPercent";

/// Settings page title (also the page id for `services::open_settings`).
pub const PAGE: &str = "Startup & performance";

const GLYPH: &str = "\u{E9D9}";

fn register_page() {
    settings::page(
        PAGE,
        GLYPH,
        70,
        vec![
            header("Startup apps"),
            button("Open Startup apps", || services::open_tool("startup")).hint("See and switch off what starts with Windows"),
            toggle(KEY_WINDOWS_TASKS, "Show Windows tasks", false).hint("Also list Windows' own scheduled tasks that run at startup or sign-in"),
            button("View change history file", || {
                let p = ops::journal_path();
                if p.exists() {
                    util::open(&p.to_string_lossy(), "", false);
                }
            })
            .hint("Every change Kinora made to startup items, with what is needed to undo it"),
            header("What's slowing my PC"),
            button("Open What's slowing my PC", || services::open_tool("processes")),
            toggle(KEY_GPU, "Show graphics use per app", true).hint("Read from Windows performance counters only while the view is open"),
            header("Alerts"),
            toggle(KEY_ALERT, "Tell me when one app keeps the processor busy", false)
                .hint("A notch message when a single app stays above the limit for a minute while no game is running"),
            slider(KEY_PERCENT, "Limit", 20.0, 100.0, 5.0, 80.0).unit("%").visible_if(|| settings::get_bool(KEY_ALERT, false)),
            note("Measured as a share of the whole processor, like Task Manager. Checked every 5 seconds while the alert is on."),
        ],
    );
}

// ---- busy-app watcher ---------------------------------------------------------------------------

struct Watcher {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

const STEP: Duration = Duration::from_secs(5);
const HOLD: Duration = Duration::from_secs(60);
const COOLDOWN: Duration = Duration::from_secs(30 * 60);

fn watch(stop: Arc<AtomicBool>) {
    let _bg = Background::enter();
    let ncpu = procs::cpu_count() as f64;
    let mut prev: HashMap<(u32, i64), u64> = HashMap::new();
    let mut prev_at = Instant::now();
    let mut above: HashMap<(u32, i64), Instant> = HashMap::new();
    let mut told: HashMap<String, Instant> = HashMap::new();
    while !stop.load(Ordering::SeqCst) {
        let raw = procs::query();
        let now = Instant::now();
        let dt = now.duration_since(prev_at).as_secs_f64();
        let limit = settings::get_num(KEY_PERCENT, 80.0).clamp(20.0, 100.0);
        let game = services::game_active();
        let mut next = HashMap::with_capacity(raw.len());
        for p in &raw {
            let id = (p.pid, p.create);
            next.insert(id, p.cpu);
            if p.pid == 0 || game || protected::lock_for(&p.name, p.pid) == Some(protected::Lock::Critical) {
                continue;
            }
            let Some(&c) = prev.get(&id) else { continue };
            let pct = p.cpu.saturating_sub(c) as f64 / (dt * 1e7 * ncpu) * 100.0;
            if pct < limit {
                above.remove(&id);
                continue;
            }
            let since = *above.entry(id).or_insert(now);
            if now.duration_since(since) < HOLD {
                continue;
            }
            let key = p.name.to_lowercase();
            if told.get(&key).is_some_and(|t| now.duration_since(*t) < COOLDOWN) {
                continue;
            }
            told.insert(key, now);
            let path = procs::image_path(p.pid);
            let name = if path.is_empty() {
                p.name.clone()
            } else {
                let d = fileinfo::version_info(std::path::Path::new(&path)).description;
                if d.is_empty() { p.name.clone() } else { d }
            };
            services::notch_toast(GLYPH, &tr("What's slowing my PC"), &trf!("%ls is using %d%% of the processor", name, pct.round() as i32), 6000);
        }
        if game {
            above.clear();
        }
        above.retain(|k, _| next.contains_key(k));
        prev = next;
        prev_at = now;
        let t0 = Instant::now();
        while t0.elapsed() < STEP && !stop.load(Ordering::SeqCst) {
            std::thread::park_timeout(STEP);
        }
    }
}

/// The module.
#[derive(Default)]
pub struct StartupModule {
    watcher: Option<Watcher>,
}

impl StartupModule {
    fn sync_watcher(&mut self) {
        let want = settings::get_bool(KEY_ALERT, false);
        if want && self.watcher.is_none() {
            let stop = Arc::new(AtomicBool::new(false));
            let s2 = stop.clone();
            if let Ok(thread) = std::thread::Builder::new().name("kinora-busy-watch".into()).spawn(move || watch(s2)) {
                self.watcher = Some(Watcher { stop, thread });
            }
        } else if !want {
            self.stop_watcher();
        }
    }

    fn stop_watcher(&mut self) {
        if let Some(w) = self.watcher.take() {
            w.stop.store(true, Ordering::SeqCst);
            w.thread.thread().unpark();
            let _ = w.thread.join();
        }
    }
}

impl Module for StartupModule {
    fn id(&self) -> &'static str {
        "startup"
    }
    fn order(&self) -> i32 {
        170
    }
    fn start(&mut self) {
        register_page();
        self.sync_watcher();
    }
    fn stop(&mut self) {
        self.stop_watcher();
        abort_waits();
        actions::restore_all();
    }
    fn on_setting(&mut self, key: &str) {
        if key == KEY_ALERT || key == settings::ALL {
            self.sync_watcher();
        }
        if key == KEY_WINDOWS_TASKS && crate::engine::snapshot().scanned {
            crate::engine::scan(); // the Startup apps list depends on it
        }
    }
}
