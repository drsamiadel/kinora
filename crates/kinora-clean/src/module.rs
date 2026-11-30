//! Shell-thread module: Settings page, schedule (startup / daily / weekly / every N days),
//! the optional elevated Task Scheduler task and the `services::run_cleaner` hook.
//!
//! Settings keys: `cleaner.cat.<id>` (bool per category), `cleaner.downloadsDays` (60),
//! `cleaner.schedule` (0 off, 1 at startup, 2 daily, 3 weekly, 4 every N days),
//! `cleaner.everyDays` (3), `cleaner.devRoots` (`|`-separated folders), `cleaner.devRecycle`
//! (true), `cleaner.lastRun` (unix seconds), `cleaner.adminTask` / `cleaner.adminTaskDays`
//! (mode / days of the registered elevated task, 0 = none).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use kinora_shell_core::runtime::{self, ListenerId, Module, TimerId};
use kinora_shell_core::settings::{self, button, choice, header, note, slider, text, toggle};
use kinora_shell_core::{services, tr, util};

use crate::categories::{self, categories};
use crate::engine;
use crate::fsutil::{fmt_size, log_flush, log_line, Cancel};
use crate::proc;

/// Interval in days of a schedule mode.
pub fn schedule_days(mode: i32) -> i32 {
    match mode {
        2 => 1,
        3 => 7,
        _ => settings::get_int("cleaner.everyDays", 3).clamp(1, 365),
    }
}

fn last_run() -> i64 {
    settings::get_str("cleaner.lastRun", "0").trim().parse().unwrap_or(0)
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Is an admin category switched on that a scheduled run would use?
pub fn any_scheduled_admin() -> bool {
    categories().iter().any(|c| c.admin && c.scheduled && c.enabled())
}

/// Does the registered elevated task no longer match the schedule?
pub fn task_outdated() -> bool {
    let m = settings::get_int("cleaner.schedule", 0);
    let t = settings::get_int("cleaner.adminTask", 0);
    m != 0 && t != 0 && (t != m || settings::get_int("cleaner.adminTaskDays", 0) != schedule_days(m))
}

/// Create / update the elevated scheduled task for the admin categories (one UAC prompt).
/// Any thread; works in the background and reports through a notch toast.
pub fn register_task() {
    let mode = settings::get_int("cleaner.schedule", 0);
    if mode == 0 {
        return;
    }
    let days = schedule_days(mode);
    let mut user = std::env::var("USERDOMAIN").unwrap_or_default();
    if !user.is_empty() {
        user.push('\\');
    }
    user.push_str(&std::env::var("USERNAME").unwrap_or_default());
    std::thread::spawn(move || {
        let _bg = proc::Background::enter();
        let args = format!("--cleaner-task-register {mode} {days} {}", proc::quote_arg(&user));
        let (ok, declined) = if proc::elevated() {
            (crate::admin::register_admin_task(mode, days, &user), false)
        } else {
            let r = proc::run_elevated_self(&args, Duration::from_secs(120));
            (r.ok(), r == proc::Elevated::Declined)
        };
        if ok {
            settings::set_int("cleaner.adminTaskDays", days);
            settings::set_int("cleaner.adminTask", mode);
        }
        let msg = if ok {
            tr("Automatic admin cleaning is on")
        } else if declined {
            tr("Cancelled")
        } else {
            tr("Could not create the scheduled task")
        };
        services::notch_toast("\u{E74D}", &tr("Cleaner"), &msg, 3000);
    });
}

/// Remove the elevated scheduled task (one UAC prompt). Any thread.
pub fn remove_task() {
    std::thread::spawn(|| {
        let _bg = proc::Background::enter();
        let ok = if proc::elevated() { crate::admin::remove_admin_task() } else { proc::run_elevated_self("--cleaner-task-remove", Duration::from_secs(60)).ok() };
        if ok {
            settings::set_int("cleaner.adminTask", 0);
            settings::set_int("cleaner.adminTaskDays", 0);
        }
    });
}

fn register_page() {
    let mut items = vec![
        header("Cleanup"),
        button("Open Cleaner", || services::open_tool("clean")).hint("Scan, see the size of each category and clean"),
        button("Clean now", services::run_cleaner).hint("Cleans the categories that are switched on below"),
        header("Categories"),
    ];
    for c in categories().iter().filter(|c| !c.admin) {
        items.push(toggle(&c.key(), c.label, c.def_on).hint(c.hint));
    }
    items.push(
        slider("cleaner.downloadsDays", "Downloads older than", 7.0, 365.0, 1.0, 60.0)
            .unit("days")
            .visible_if(|| settings::get_bool("cleaner.cat.downloads", false)),
    );
    items.push(header("Needs administrator"));
    for c in categories().iter().filter(|c| c.admin) {
        items.push(toggle(&c.key(), c.label, c.def_on).hint(c.hint));
    }
    items.push(note("When Kinora is not running as administrator these run through one UAC prompt."));
    items.push(header("Schedule"));
    items.push(choice("cleaner.schedule", "Clean automatically", &["Off", "At startup", "Daily", "Weekly", "Every N days"], 0));
    items.push(slider("cleaner.everyDays", "Every", 2.0, 60.0, 1.0, 3.0).unit("days").visible_if(|| settings::get_int("cleaner.schedule", 0) == 4));
    items.push(note("Automatic runs use only the safe categories, run in the background and wait while a game is running."));
    items.push(
        button("Allow automatic admin cleaning", register_task)
            .hint("Creates a Windows scheduled task with administrator rights for the categories above (one UAC prompt)")
            .visible_if(|| settings::get_int("cleaner.schedule", 0) != 0 && settings::get_int("cleaner.adminTask", 0) == 0 && any_scheduled_admin()),
    );
    items.push(button("Update automatic admin cleaning", register_task).hint("The schedule changed since the task was created").visible_if(task_outdated));
    items.push(button("Remove automatic admin cleaning", remove_task).visible_if(|| settings::get_int("cleaner.adminTask", 0) != 0));
    items.push(header("Developer folders"));
    items.push(text("cleaner.devRoots", "Folders to scan", "").hint("Drives or folders separated by |, for example I:\\|D:\\Projects"));
    items.push(toggle("cleaner.devRecycle", "Move small build folders to the Recycle Bin", true).hint("node_modules and caches are always deleted permanently"));
    items.push(note("Big items, developer folders and duplicates are only cleaned when you click them in the Cleaner window."));
    items.push(button("View cleanup log", || {
        log_flush();
        util::open(&crate::fsutil::log_path().to_string_lossy(), "", false);
    }));
    settings::page("Cleaner", "\u{E74D}", 60, items);
}

// ---- schedule --------------------------------------------------------------------------------------

#[derive(Default)]
struct Inner {
    timer: TimerId,
    started: bool,
    startup_done: bool,
    worker: Option<JoinHandle<()>>,
    cancel: Arc<Cancel>,
}

type Shared = Rc<RefCell<Inner>>;

thread_local! {
    static ME: RefCell<Option<Shared>> = const { RefCell::new(None) };
}

fn with_me(f: impl FnOnce(&Shared)) {
    if let Some(sh) = ME.with(|m| m.borrow().clone()) {
        f(&sh)
    }
}

fn set_timer(sh: &Shared, ms: u32, f: impl FnOnce(&Shared) + 'static) {
    let old = std::mem::take(&mut sh.borrow_mut().timer);
    runtime::cancel(old);
    let s2 = sh.clone();
    let id = runtime::after(ms, move || {
        s2.borrow_mut().timer = TimerId::default();
        f(&s2);
    });
    sh.borrow_mut().timer = id;
}

fn reschedule(sh: &Shared, app_start: bool) {
    let old = std::mem::take(&mut sh.borrow_mut().timer);
    runtime::cancel(old);
    let mode = settings::get_int("cleaner.schedule", 0);
    if mode == 0 {
        return;
    }
    if mode == 1 {
        let done = sh.borrow().startup_done;
        if !done && app_start {
            set_timer(sh, 2 * 60 * 1000, |sh| {
                sh.borrow_mut().startup_done = true;
                run_scheduled(sh);
            });
        }
        return;
    }
    let (n, due) = (now(), last_run() + schedule_days(mode) as i64 * 86400);
    let delay = if n >= due {
        if app_start {
            2 * 60 * 1000
        } else {
            30 * 1000
        }
    } else {
        ((due - n) * 1000).min(6 * 3600 * 1000) as u32
    };
    set_timer(sh, delay, move |sh| {
        if now() >= last_run() + schedule_days(mode) as i64 * 86400 {
            run_scheduled(sh);
        } else {
            reschedule(sh, false);
        }
    });
}

fn retry(sh: &Shared, ms: u32) {
    set_timer(sh, ms, run_scheduled);
}

fn mark_run(sh: &Shared) {
    engine::mark_run();
    reschedule(sh, false);
}

fn run_scheduled(sh: &Shared) {
    if !sh.borrow().started {
        return;
    }
    if services::game_active() {
        retry(sh, 30 * 60 * 1000);
        return;
    }
    if categories::busy() || engine::snapshot().working() {
        retry(sh, 10 * 60 * 1000);
        return;
    }
    let admin_task = settings::get_int("cleaner.adminTask", 0) != 0;
    let ids: Vec<&'static str> = categories()
        .iter()
        .filter(|c| c.scheduled && c.enabled())
        .filter(|c| !c.admin || (proc::elevated() && !admin_task)) // handled by the task, or not allowed
        .map(|c| c.id)
        .collect();
    if ids.is_empty() {
        mark_run(sh);
        return;
    }
    if !categories::try_busy() {
        retry(sh, 10 * 60 * 1000);
        return;
    }
    if let Some(w) = sh.borrow_mut().worker.take() {
        let _ = w.join();
    }
    let cancel = Arc::new(Cancel::new(false));
    sh.borrow_mut().cancel = cancel.clone();
    let days = engine::download_days();
    let w = std::thread::Builder::new().name("kinora-cleaner-auto".into()).spawn(move || {
        let r = {
            let _bg = proc::Background::enter();
            log_line("scheduled cleanup");
            let r = categories::run_categories(&ids, false, false, days, Some(&cancel), |_, _| {});
            log_line(format!("scheduled cleanup freed {}", fmt_size(r.total)));
            log_flush();
            r
        };
        categories::end_busy();
        let (freed, was_cancelled) = (r.total, r.cancelled || cancel.load(Ordering::SeqCst));
        runtime::post(move || {
            with_me(|sh| {
                if !sh.borrow().started || was_cancelled {
                    return;
                }
                mark_run(sh);
                if freed >= 1 << 20 {
                    engine::announce(freed, false);
                }
            })
        });
    });
    match w {
        Ok(h) => sh.borrow_mut().worker = Some(h),
        Err(_) => categories::end_busy(),
    }
}

/// The cleaner's shell-thread module.
#[derive(Default)]
pub struct CleanerModule {
    sh: Option<Shared>,
    power: ListenerId,
}

impl Module for CleanerModule {
    fn id(&self) -> &'static str {
        "cleaner"
    }
    fn order(&self) -> i32 {
        160
    }
    fn start(&mut self) {
        register_page();
        services::set_run_cleaner(|| {
            services::open_tool("clean");
            engine::clean_now();
        });
        let sh: Shared = Rc::new(RefCell::new(Inner { started: true, ..Default::default() }));
        ME.with(|m| *m.borrow_mut() = Some(sh.clone()));
        self.power = runtime::on("power", |_| with_me(|sh| reschedule(sh, false)));
        reschedule(&sh, true);
        self.sh = Some(sh);
    }
    fn stop(&mut self) {
        runtime::off(std::mem::take(&mut self.power));
        services::clear_run_cleaner();
        engine::shutdown();
        if let Some(sh) = self.sh.take() {
            let (timer, worker) = {
                let mut i = sh.borrow_mut();
                i.started = false;
                i.cancel.store(true, Ordering::SeqCst);
                (std::mem::take(&mut i.timer), i.worker.take())
            };
            runtime::cancel(timer);
            if let Some(w) = worker {
                let _ = w.join();
            }
        }
        ME.with(|m| *m.borrow_mut() = None);
    }
    fn on_setting(&mut self, key: &str) {
        if !key.starts_with("cleaner.") && key != settings::ALL {
            return;
        }
        if key == "cleaner.schedule" || key == "cleaner.everyDays" || key == settings::ALL {
            if let Some(sh) = &self.sh {
                reschedule(sh, false);
            }
            if settings::get_int("cleaner.schedule", 0) == 0 && settings::get_int("cleaner.adminTask", 0) != 0 {
                remove_task();
            }
        }
        engine::SIGNAL.bump(); // the Cleaner window shows category switches
    }
}
