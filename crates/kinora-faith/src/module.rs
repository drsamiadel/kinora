//! Shell-thread module: the "Prayer & adhkar" settings page, the tasbeeh hotkey, and the
//! scheduler that fires prayer alerts, reminders and the ayah of the day.
//!
//! Event-driven: one timer to the next event (capped at 15 minutes so clock changes and sleep
//! are caught), plus the `"power"` event; nothing polls. Events already past when Kinora starts
//! are skipped; after a resume, events up to 20 minutes late still fire.

use std::cell::RefCell;
use std::collections::HashSet;

use kinora_shell_core::hotkeys::{self, HotkeyId};
use kinora_shell_core::runtime::{self, ListenerId, TimerId};
use kinora_shell_core::settings::{self, button, choice, header, hotkey, note, slider, text, toggle};
use kinora_shell_core::{services, tr, trf, util, Module};
#[cfg(windows)]
use kinora_shell_core::shell;

use crate::{audio, ayah, keys, store, tz, NAMES, PRAYERS};

/// Settings page title (also the `services::open_settings` id).
pub const PAGE: &str = "Prayer & adhkar";

const ALERT_CHOICES: [&str; 3] = ["Adhan", "Silent notice", "Off"];
/// How late an event may still fire (after sleep / resume).
const GRACE: i64 = 20 * 60;
/// Longest single wait.
const MAX_WAIT_MS: i64 = 15 * 60 * 1000;

#[derive(Clone, Debug, PartialEq)]
enum Ev {
    Prayer(usize),
    Pre(usize, i64),
    Adhkar(&'static str),
    Ayah,
}

#[derive(Default)]
struct Sched {
    timer: TimerId,
    fired: HashSet<String>,
    /// Ayah waiting for the first user activity.
    ayah_armed: bool,
    ayah_loading: bool,
}

thread_local! {
    static S: RefCell<Sched> = RefCell::new(Sched::default());
}

/// The faith module (see the crate docs).
#[derive(Default)]
pub struct FaithModule {
    hk: Option<HotkeyId>,
    listeners: Vec<ListenerId>,
    #[cfg(windows)]
    shell_l: Option<shell::ListenerId>,
}

fn page() {
    use crate::prayer::METHODS;
    let mut methods: Vec<&str> = vec!["Automatic (by location)"];
    methods.extend(METHODS.iter().map(|m| m.name()));
    let on = |k: &'static str, d: bool| move || settings::get_bool(k, d);
    let mut items = vec![
        header("Location"),
        button("Choose the city…", || services::open_tool("prayer")).hint("Search a city or enter coordinates in the Prayer times tool"),
        choice(keys::METHOD, "Calculation method", &methods, 0),
        choice(keys::ASR, "Asr time", &["Standard (Shafi'i, Maliki, Hanbali)", "Hanafi"], 0),
        choice(keys::HIGH_LAT, "High latitudes", &["Automatic", "No adjustment", "Middle of the night", "One seventh of the night", "Angle-based"], 0),
        slider(keys::HIJRI_ADJ, "Hijri date adjustment", -2.0, 2.0, 1.0, 0.0).unit("days").hint("Follow your local moon sighting"),
        header("At prayer time"),
    ];
    for i in PRAYERS {
        let key: &'static str = match i {
            0 => "faith.alert.fajr",
            2 => "faith.alert.dhuhr",
            3 => "faith.alert.asr",
            4 => "faith.alert.maghrib",
            _ => "faith.alert.isha",
        };
        items.push(choice(key, NAMES[i], &ALERT_CHOICES, 1));
    }
    items.extend([
        choice(keys::ADHAN_SOUND, "Adhan sound", &["Short system sound", "My audio file"], 0)
            .hint("Kinora does not download adhan recordings; pick your own MP3 or WAV file"),
        text(keys::ADHAN_FILE, "Adhan file", "").visible_if(|| settings::get_int(keys::ADHAN_SOUND, 0) == 1).hint("Full path, or use Browse in the Prayer times tool"),
        slider(keys::ADHAN_VOLUME, "Adhan volume", 0.0, 100.0, 5.0, 80.0).unit("%"),
        slider(keys::PRE, "Remind me before each prayer", 0.0, 60.0, 5.0, 0.0).unit("min").hint("0 = off"),
        toggle(keys::NOTCH_CHIP, "Show the next prayer next to the notch clock", true),
        note("During a game only a small silent notice appears."),
        header("Adhkar"),
        toggle("faith.adhkar.morning", "Remind me of the morning adhkar", true).hint("Half an hour after Fajr"),
        toggle("faith.adhkar.evening", "Remind me of the evening adhkar", true).hint("Half an hour after Asr"),
        toggle("faith.adhkar.after", "Remind me of the adhkar after each prayer", false),
        toggle("faith.adhkar.sleep", "Remind me of the adhkar before sleep", false),
        text(keys::SLEEP_AT, "Bed time", "22:30").visible_if(on("faith.adhkar.sleep", false)),
        header("Ayah of the day"),
        toggle(keys::AYAH, "Show an ayah of the day with its tafsir", true),
        choice(keys::AYAH_WHEN, "When", &["When I first use the PC after Fajr", "At a set time"], 0).visible_if(on(keys::AYAH, true)),
        text(keys::AYAH_AT, "Time", "08:00").visible_if(|| settings::get_bool(keys::AYAH, true) && settings::get_int(keys::AYAH_WHEN, 0) == 1),
        header("Tasbeeh"),
        hotkey(keys::TASBEEH_HOTKEY, "Tasbeeh counter (press again to count)", ""),
        choice(keys::TASBEEH_TARGET, "Target", &["33", "99", "100", "Custom"], 0),
        slider(keys::TASBEEH_CUSTOM, "Custom target", 1.0, 1000.0, 1.0, 33.0).visible_if(|| settings::get_int(keys::TASBEEH_TARGET, 0) == 3),
        toggle(keys::TASBEEH_SOUND, "Soft tick on each count", false),
        header("Adjustments"),
    ]);
    for (i, k) in crate::KEYS.iter().enumerate() {
        let key: &'static str = match *k {
            "fajr" => "faith.adj.fajr",
            "sunrise" => "faith.adj.sunrise",
            "dhuhr" => "faith.adj.dhuhr",
            "asr" => "faith.adj.asr",
            "maghrib" => "faith.adj.maghrib",
            _ => "faith.adj.isha",
        };
        items.push(slider(key, NAMES[i], -30.0, 30.0, 1.0, 0.0).unit("min"));
    }
    items.push(note("Prayer times are calculated on this PC; nothing is sent anywhere."));
    settings::page(PAGE, "\u{E708}", 66, items);
}

/// Alert mode of a prayer: 0 adhan, 1 silent notice, 2 off.
pub fn alert_mode(i: usize) -> i32 {
    settings::get_int(&format!("{}{}", keys::ALERT, crate::KEYS[i]), 1).clamp(0, 2)
}

fn plan() -> Vec<(i64, Ev, String)> {
    let loc = crate::location();
    let now = tz::now();
    let d = crate::today_date(&loc);
    let mut out = Vec::new();
    let days = crate::prayer::days_from_civil(d.0, d.1, d.2);
    for k in [-1i64, 0, 1] {
        let date = crate::prayer::civil_from_days(days + k);
        let key = crate::date_key(date);
        let day = crate::day_at(&loc, date);
        let base = crate::prayer::days_from_civil(date.0, date.1, date.2) * 86_400;
        let off = tz::offset_min(&loc.tz, base + 43_200) as i64 * 60;
        let pre = settings::get_num(keys::PRE, 0.0).clamp(0.0, 120.0) as i64;
        for i in PRAYERS {
            let t = day.times[i];
            if t == 0 {
                continue;
            }
            let mode = alert_mode(i);
            if mode != 2 {
                out.push((t, Ev::Prayer(i), format!("{key}:p{i}")));
            }
            if pre > 0 && mode != 2 {
                out.push((t - pre * 60, Ev::Pre(i, pre), format!("{key}:r{i}")));
            }
            if settings::get_bool("faith.adhkar.after", false) {
                out.push((t + 12 * 60, Ev::Adhkar("after"), format!("{key}:a{i}")));
            }
        }
        if settings::get_bool("faith.adhkar.morning", true) && day.times[0] != 0 {
            out.push((day.times[0] + 30 * 60, Ev::Adhkar("morning"), format!("{key}:morning")));
        }
        if settings::get_bool("faith.adhkar.evening", true) && day.times[3] != 0 {
            out.push((day.times[3] + 30 * 60, Ev::Adhkar("evening"), format!("{key}:evening")));
        }
        if settings::get_bool("faith.adhkar.sleep", false) {
            if let Some(m) = crate::parse_hm(&settings::get_str(keys::SLEEP_AT, "22:30")) {
                out.push((base + m * 60 - off, Ev::Adhkar("sleep"), format!("{key}:sleep")));
            }
        }
        if settings::get_bool(keys::AYAH, true) && k == 0 {
            let at = if settings::get_int(keys::AYAH_WHEN, 0) == 1 {
                crate::parse_hm(&settings::get_str(keys::AYAH_AT, "08:00")).map(|m| base + m * 60 - off)
            } else {
                (day.times[0] != 0).then_some(day.times[0])
            };
            if let Some(t) = at {
                out.push((t, Ev::Ayah, format!("{key}:ayah")));
            }
        }
    }
    out.retain(|(t, ..)| *t > now - 2 * 86_400);
    out
}

/// Skip everything already past (Kinora just started): no alerts for times long gone.
fn mark_past() {
    let now = tz::now();
    let p = plan();
    S.with(|s| {
        let mut s = s.borrow_mut();
        for (t, ev, key) in &p {
            if *t <= now && *ev != Ev::Ayah {
                s.fired.insert(key.clone());
            }
        }
    });
    // The ayah: today's time is past and it was not shown yet → show on the next activity.
    if p.iter().any(|(t, ev, _)| *ev == Ev::Ayah && *t <= now) && !store::shown("ayah", &crate::today_key()) {
        S.with(|s| s.borrow_mut().ayah_armed = true);
    }
}

/// Recompute and arm the timer (shell thread).
pub(crate) fn reschedule() {
    let now = tz::now();
    let p = plan();
    let due: Vec<(Ev, String)> = S.with(|s| {
        let s = s.borrow();
        p.iter().filter(|(t, _, k)| *t <= now && now - *t <= GRACE && !s.fired.contains(k)).map(|(_, e, k)| (e.clone(), k.clone())).collect()
    });
    for (ev, key) in due {
        S.with(|s| s.borrow_mut().fired.insert(key));
        fire(ev);
    }
    let next = p.iter().filter(|(t, ..)| *t > now).map(|(t, ..)| *t).min();
    let wait = next.map(|t| ((t - now) * 1000 + 300).min(MAX_WAIT_MS)).unwrap_or(MAX_WAIT_MS);
    S.with(|s| {
        let mut s = s.borrow_mut();
        runtime::cancel(std::mem::take(&mut s.timer));
        s.timer = runtime::after(wait.max(500) as u32, || {
            S.with(|s| s.borrow_mut().timer = TimerId(0));
            reschedule();
        });
        if s.fired.len() > 400 {
            s.fired.clear();
        }
    });
}

fn notch() -> bool {
    services::has_notch_toast()
}

fn fire(ev: Ev) {
    match ev {
        Ev::Prayer(i) => {
            let mode = alert_mode(i);
            let quiet = services::game_active() || services::dnd_active();
            if mode == 0 && !quiet {
                let file = settings::get_str(keys::ADHAN_FILE, "");
                let vol = (settings::get_num(keys::ADHAN_VOLUME, 80.0) / 100.0) as f32;
                if settings::get_int(keys::ADHAN_SOUND, 0) == 1 && !file.trim().is_empty() && std::path::Path::new(file.trim()).is_file() {
                    // The Quran player pauses for the adhan.
                    runtime::emit("quran.cmd", "pause");
                    audio::play_file(file.trim().into(), vol);
                } else {
                    audio::system_sound();
                }
            }
            if notch() {
                runtime::emit("faith.prayer", &i.to_string());
            } else {
                services::notify(&tr(NAMES[i]), &tr("It is time for prayer"));
            }
        }
        Ev::Pre(i, m) => {
            if notch() {
                runtime::emit("faith.pre", &format!("{i}:{m}"));
            } else {
                services::notify(&tr(NAMES[i]), &trf!("in %d min", m));
            }
        }
        Ev::Adhkar(id) => {
            if notch() {
                runtime::emit("faith.adhkar", id);
            } else if let Some(s) = crate::adhkar::set(id) {
                services::notify(s.title(kinora_shell_core::i18n::code()), &tr("Open Prayer times to read them"));
            }
        }
        Ev::Ayah => {
            if settings::get_int(keys::AYAH_WHEN, 0) == 1 {
                show_ayah();
            } else {
                // Shown on the next sign of the user (a window activation).
                S.with(|s| s.borrow_mut().ayah_armed = true);
            }
        }
    }
}

/// Load today's ayah on a worker and announce it (once per day).
fn show_ayah() {
    let date = crate::today_date(&crate::location());
    let key = crate::date_key(date);
    if store::shown("ayah", &key) || !settings::get_bool(keys::AYAH, true) || !notch() {
        return;
    }
    let busy = S.with(|s| std::mem::replace(&mut s.borrow_mut().ayah_loading, true));
    if busy {
        return;
    }
    let _ = std::thread::Builder::new().name("kinora-faith-ayah".into()).spawn(move || {
        kinora_quran_bg();
        let r = ayah::load(&key, date.0, date.1, date.2);
        runtime::post(move || {
            S.with(|s| s.borrow_mut().ayah_loading = false);
            match r {
                Ok(_) => {
                    store::mark_shown("ayah", &key);
                    runtime::emit("faith.ayah", "");
                }
                // Offline: try again on a later activity.
                Err(e) => {
                    util::log(format!("faith: ayah of the day: {e}"));
                    S.with(|s| s.borrow_mut().ayah_armed = true);
                }
            }
        });
    });
}

#[cfg(not(windows))]
fn kinora_quran_bg() {}

#[cfg(windows)]
fn kinora_quran_bg() {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn on_activity() {
    let armed = S.with(|s| s.borrow().ayah_armed);
    if !armed || services::game_active() {
        return;
    }
    S.with(|s| s.borrow_mut().ayah_armed = false);
    show_ayah();
}

impl Module for FaithModule {
    fn id(&self) -> &'static str {
        "faith"
    }

    fn start(&mut self) {
        page();
        self.hk = Some(hotkeys::bind(keys::TASBEEH_HOTKEY, "", || {
            if notch() {
                runtime::emit("faith.tasbeeh", "");
            } else {
                services::open_tool("prayer");
            }
        }));
        self.listeners = vec![
            runtime::on("power", |_| reschedule()),
            runtime::on("game.start", |_| audio::stop()),
        ];
        // The ayah of the day shows on the next app switch (window tracker: Windows only).
        #[cfg(windows)]
        {
            self.shell_l = Some(shell::listen(|e, _| {
                if let shell::Event::Activated = e {
                    on_activity();
                }
            }));
        }
        mark_past();
        reschedule();
    }

    fn stop(&mut self) {
        if let Some(h) = self.hk.take() {
            hotkeys::unbind(h);
        }
        for l in self.listeners.drain(..) {
            runtime::off(l);
        }
        #[cfg(windows)]
        if let Some(l) = self.shell_l.take() {
            shell::unlisten(l);
        }
        S.with(|s| runtime::cancel(std::mem::take(&mut s.borrow_mut().timer)));
        audio::stop();
        store::flush();
    }

    fn on_setting(&mut self, key: &str) {
        if key.starts_with("faith.") || key == settings::ALL {
            // Changing settings must not replay today's past alerts.
            mark_past();
            reschedule();
            runtime::emit("faith.changed", "");
        }
    }
}
