//! Shell-thread module: the "Health" settings page, the daily disk check and the optional
//! in-game GPU temperature watch.
//!
//! - Daily check (`health.daily`, on): 2 minutes after startup when due, then every 24 h, on a
//!   background-mode worker; postponed while a game runs. A notch toast appears only when a
//!   disk's verdict got worse (Good → Watch / Replace), remembered in `health.diskLevels`.
//! - GPU watch (`health.gpuWatch`, **off**): while a Game Mode session runs, reads only the
//!   NVML temperature every 10 s on a background worker; when the game ends, toasts if the
//!   maximum reached `health.gpuLimit` °C. Nothing is drawn during the game.
//!
//! Settings keys: `health.daily` (true), `health.lastCheck` (unix s), `health.diskLevels`
//! (list of `key=code`), `health.gpuWatch` (false), `health.gpuLimit` (85),
//! `health.lastGameMax` (°C, 0 = none), `health.lastGameAt` (unix s).

use std::cell::RefCell;
use std::rc::Rc;
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{bounded, Sender};

use kinora_shell_core::runtime::{self, ListenerId, Module, TimerId};
use kinora_shell_core::settings::{self, button, header, note, slider, toggle};
use kinora_shell_core::{services, tr, trf};

use crate::disks::{self, Level};
use crate::nvml;
use crate::util::{self, Worker};

const GLYPH: &str = "\u{E95E}";
const DISK_GLYPH: &str = "\u{EDA2}";
const DAY: i64 = 86_400;

fn register_page() {
    settings::page(
        "Health",
        GLYPH,
        70,
        vec![
            button("Open Temperatures & health", || services::open_tool("health")).hint("GPU, CPU, memory, disk health and battery wear"),
            header("Disk health"),
            toggle("health.daily", "Check disk health every day", true).hint("Runs in the background at startup and every 24 hours. You get a notice only when a disk needs attention."),
            button("Check disks now", || run_check(true)),
            header("Games"),
            toggle("health.gpuWatch", "Watch GPU temperature while gaming", false)
                .hint("NVIDIA only: reads the GPU temperature every 10 seconds while a game runs. After the game you get a notice if it got too hot."),
            slider("health.gpuLimit", "Warn above", 70.0, 95.0, 1.0, 85.0).unit("°C").visible_if(|| settings::get_bool("health.gpuWatch", false)),
            header("CPU temperature"),
            note("Windows doesn't expose CPU temperature without a driver; Kinora doesn't install one because it conflicts with anti-cheat."),
        ],
    );
}

// ---- daily disk check -------------------------------------------------------------------------------

/// Disk name for a notice: "C: CT500P3SSD8".
fn disk_name(d: &disks::Disk) -> String {
    if d.letters.is_empty() {
        d.model.clone()
    } else {
        format!("{} {}", d.letters.join(" "), d.model)
    }
}

/// Compare new verdicts with the remembered ones; return the disks that got worse (to Watch or
/// Replace) and the new list to remember.
pub fn worsened(stored: &[String], now: &[(String, Level)]) -> (Vec<usize>, Vec<String>) {
    let old = |k: &str| -> Option<Level> { stored.iter().find_map(|s| s.split_once('=').filter(|(sk, _)| *sk == k).map(|(_, c)| Level::from_code(c))) };
    let mut out = Vec::new();
    for (i, (k, lvl)) in now.iter().enumerate() {
        if *lvl >= Level::Watch && old(k).map(|o| o < *lvl).unwrap_or(true) {
            out.push(i);
        }
    }
    let list = now.iter().filter(|(_, l)| *l != Level::Unknown).map(|(k, l)| format!("{k}={}", l.code())).collect();
    (out, list)
}

fn run_check(manual: bool) {
    let _ = std::thread::Builder::new().name("kinora-health-daily".into()).spawn(move || {
        let r = {
            let _w = Worker::enter(true);
            disks::read_all(false)
        };
        runtime::post(move || {
            settings::set_str("health.lastCheck", &util::now().to_string());
            with_me(|sh| reschedule(sh, false));
            let Ok(v) = r else {
                if manual {
                    services::notch_toast(GLYPH, &tr("Disk health"), &tr("Could not read disk health"), 3000);
                }
                return;
            };
            let now: Vec<(String, Level)> = v.iter().map(|d| (d.key(), d.level)).collect();
            let (bad, list) = worsened(&settings::get_list("health.diskLevels"), &now);
            settings::set_list("health.diskLevels", &list);
            let mut told = false;
            for i in bad {
                let d = &v[i];
                let glyph = if d.level == Level::Replace { format!("!{DISK_GLYPH}") } else { DISK_GLYPH.to_owned() };
                let reason = d.reasons.first().map(|r| r.text()).unwrap_or_default();
                let text = trf!("%ls: %ls. %ls", disk_name(d), tr(d.level.label()), reason);
                services::notch_toast(&glyph, &tr("Disk health"), &text, 8000);
                told = true;
            }
            if manual && !told {
                let worst = v.iter().map(|d| d.level).max().unwrap_or(Level::Unknown);
                let text = if worst >= Level::Watch {
                    tr("Some disks need attention: open Temperatures & health")
                } else {
                    tr("All disks look healthy")
                };
                services::notch_toast(DISK_GLYPH, &tr("Disk health"), &text, 4000);
            }
        });
    });
}

// ---- GPU watch during games -------------------------------------------------------------------------

struct Watch {
    stop: Sender<()>,
    join: JoinHandle<Option<u32>>,
}

/// Starts the watch worker; it loads NVML itself (never on the shell thread) and ends at once
/// without an NVIDIA driver.
fn start_watch() -> Option<Watch> {
    let (tx, rx) = bounded::<()>(1);
    let join = std::thread::Builder::new()
        .name("kinora-health-gpuwatch".into())
        .spawn(move || {
            let _w = Worker::enter(true);
            let s = nvml::Session::open()?;
            let mut max: Option<u32> = None;
            loop {
                for i in 0..s.len() {
                    if let Some(t) = s.temp(i) {
                        max = Some(max.map_or(t, |m| m.max(t)));
                    }
                }
                if rx.recv_timeout(Duration::from_secs(10)) != Err(crossbeam_channel::RecvTimeoutError::Timeout) {
                    break;
                }
            }
            max
        })
        .ok()?;
    Some(Watch { stop: tx, join })
}

fn stop_watch(w: Watch, report: bool) {
    let _ = w.stop.send(());
    // The worker answers within one recv; join off the shell thread anyway.
    std::thread::spawn(move || {
        let max = w.join.join().ok().flatten();
        let Some(max) = max else { return };
        runtime::post(move || {
            settings::set_int("health.lastGameMax", max as i32);
            settings::set_str("health.lastGameAt", &util::now().to_string());
            let limit = settings::get_num("health.gpuLimit", 85.0).round() as u32;
            if report && max >= limit {
                let text = trf!("It reached %d °C (your limit is %d °C). Clean the dust filters or raise the fan curve.", max, limit);
                services::notch_toast("!\u{E7BA}", &tr("GPU got hot in your last game"), &text, 9000);
            }
        });
    });
}

// ---- module -----------------------------------------------------------------------------------------

#[derive(Default)]
struct Inner {
    timer: TimerId,
    started: bool,
    watch: Option<Watch>,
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

fn last_check() -> i64 {
    settings::get_str("health.lastCheck", "0").trim().parse().unwrap_or(0)
}

fn reschedule(sh: &Shared, app_start: bool) {
    let old = std::mem::take(&mut sh.borrow_mut().timer);
    runtime::cancel(old);
    if !sh.borrow().started || !settings::get_bool("health.daily", true) {
        return;
    }
    let (n, due) = (util::now(), last_check() + DAY);
    let delay = if n >= due {
        if app_start {
            2 * 60 * 1000
        } else {
            60 * 1000
        }
    } else {
        ((due - n) * 1000).min(6 * 3600 * 1000) as u32
    };
    let s2 = sh.clone();
    let id = runtime::after(delay, move || {
        s2.borrow_mut().timer = TimerId::default();
        if util::now() < last_check() + DAY {
            reschedule(&s2, false);
        } else if services::game_active() {
            let s3 = s2.clone();
            let id = runtime::after(30 * 60 * 1000, move || reschedule(&s3, false));
            s2.borrow_mut().timer = id;
        } else {
            run_check(false);
        }
    });
    sh.borrow_mut().timer = id;
}

/// The health shell-thread module.
#[derive(Default)]
pub struct HealthModule {
    sh: Option<Shared>,
    game_start: ListenerId,
    game_stop: ListenerId,
}

impl Module for HealthModule {
    fn id(&self) -> &'static str {
        "health"
    }
    fn order(&self) -> i32 {
        170
    }
    fn start(&mut self) {
        util::ABORT.store(false, std::sync::atomic::Ordering::SeqCst);
        register_page();
        let sh: Shared = Rc::new(RefCell::new(Inner { started: true, ..Default::default() }));
        ME.with(|m| *m.borrow_mut() = Some(sh.clone()));
        self.game_start = runtime::on("game.start", |_| {
            with_me(|sh| {
                if settings::get_bool("health.gpuWatch", false) && sh.borrow().watch.is_none() {
                    let w = start_watch();
                    sh.borrow_mut().watch = w;
                }
            })
        });
        self.game_stop = runtime::on("game.stop", |_| {
            with_me(|sh| {
                let w = sh.borrow_mut().watch.take();
                if let Some(w) = w {
                    stop_watch(w, true);
                }
            })
        });
        reschedule(&sh, true);
        self.sh = Some(sh);
    }
    fn stop(&mut self) {
        util::ABORT.store(true, std::sync::atomic::Ordering::SeqCst);
        crate::live::shutdown();
        runtime::off(std::mem::take(&mut self.game_start));
        runtime::off(std::mem::take(&mut self.game_stop));
        if let Some(sh) = self.sh.take() {
            let (timer, watch) = {
                let mut i = sh.borrow_mut();
                i.started = false;
                (std::mem::take(&mut i.timer), i.watch.take())
            };
            runtime::cancel(timer);
            if let Some(w) = watch {
                let _ = w.stop.send(());
                let _ = w.join.join();
            }
        }
        ME.with(|m| *m.borrow_mut() = None);
    }
    fn on_setting(&mut self, key: &str) {
        if key != "health.daily" && key != "health.gpuWatch" && key != settings::ALL {
            return;
        }
        let Some(sh) = &self.sh else { return };
        if key == "health.daily" || key == settings::ALL {
            reschedule(sh, false);
        }
        if !settings::get_bool("health.gpuWatch", false) {
            let w = sh.borrow_mut().watch.take();
            if let Some(w) = w {
                stop_watch(w, false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worsened_only_reports_new_problems() {
        let now = vec![("a".to_string(), Level::Good), ("b".to_string(), Level::Watch), ("c".to_string(), Level::Replace)];
        // first run: anything at Watch or worse is new
        let (bad, list) = worsened(&[], &now);
        assert_eq!(bad, vec![1, 2]);
        assert_eq!(list, vec!["a=g", "b=w", "c=r"]);
        // same verdicts again: nothing to say
        let (bad, _) = worsened(&list, &now);
        assert!(bad.is_empty());
        // b got worse, c got better
        let now2 = vec![("a".to_string(), Level::Good), ("b".to_string(), Level::Replace), ("c".to_string(), Level::Watch)];
        let (bad, _) = worsened(&list, &now2);
        assert_eq!(bad, vec![1]);
    }
}
