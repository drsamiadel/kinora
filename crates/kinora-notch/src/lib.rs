//! # kinora-notch
//!
//! The Notch: a pill at the top centre of a monitor (attached to the edge or a
//! floating pill, three sizes, black) that morphs with springs between a compact pill and an
//! expanded card. Live activities: idle clock, volume OSD + output device changes, now playing
//! (GSMTC: artwork, seek, controls), timer / stopwatch / Pomodoro, alarms ([`alarms`]: repeat days,
//! snooze, missed-alarm notice, optional wake from sleep; `alarms.json`), tasks & reminders (quick add
//! with English / Arabic / Turkish due times; export as a Markdown checklist, CSV or JSON, or
//! copy as text), file shelf (drop in, drag out), microphone /
//! camera in-use dots, battery notices, apps asking for attention, Kinora recording status,
//! microphone mute state, the Quran recitation (live ayah + controls), a game ping pill, a Record panel (recording setup: mode, target, devices, Start —
//! shared `rec.*` preferences, see [`recprefs`]), and toasts from other tools ([`services::notch_toast`], `"!"` glyph
//! prefix = important, Do Not Disturb respected), and "Kinora can help" suggestion cards
//! ([`hints`]: `services::show_hint`, with a soft edge wave; the engine is `kinora-hints`), and
//! the assistant card ([`assistant`], `kinora-assistant`: talk or type, steps, confirm, answer;
//! events `"assistant.open"` / `"assistant.changed"`).
//! Persistent activities cycle with the wheel or
//! the arrows; hover expands; the open notch can be dragged along the top edge (empty parts
//! only; `notch.posX`, fraction of the monitor width, 0.5 = centre, double-click resets it);
//! optionally hidden until something happens; hidden over
//! full-screen apps (except important alerts) and on `"shell.hide"` (Game Mode).
//!
//! The notch window is **click-through** until the user means it: clicks, drags and the wheel
//! over the pill reach the app below (a browser's tabs, a title bar). Resting the cursor on the
//! pill for ~0.3 s (no button held) makes it interactive and expands it; leaving hands the mouse
//! back. A cheap cursor poll (only while the notch is on screen) installs a low-level mouse hook
//! only while the cursor is near the notch, never while a game owns the cursor ([`ptrhook`],
//! [`logic::HoverIntent`]). Files dragged in from elsewhere can still be dropped on the shelf.
//!
//! Quick actions ([`actions`]): a grid panel (the "apps" button of the open clock) and a rail of up
//! to three pinned actions beside the clock — Play Quran (long-press / right-click: choose a
//! surah), Screenshot, Record screen, Timer, Tasbeeh, Quick note, Clipboard, Quick search, Prayer
//! times, Game Mode, microphone mute, Focus ([`focus`]: the browser extension's anti-doomscrolling
//! switches and a Pomodoro focus session that blocks distracting sites). Settings `notch.actions` / `notch.actions.rail` (string
//! lists), edited in the notch.
//!
//! Settings page "Notch" (`notch.*` keys), hotkeys `notch.hotkey` (Win+Alt+N, expand /
//! collapse) and `notch.hotkey.task` (Win+Alt+J, quick-add a task).
//!
//! Events listened to: `"kinora.recording"` (`"countdown N"`, `"start"|"pause"|"stop"` +
//! optional elapsed seconds, e.g. `"start 12"`, `"cancel"`, `"failed <message>"`; see
//! [`logic::parse_rec_event`]), `"voice.micmute"` (`"1"|"0"`), `"quran.ayah"` / `"quran.state"`
//! (the Quran player's JSON snapshot, [`logic::parse_quran_snapshot`]; controls are sent back as
//! `"quran.cmd"`), `"net.ping"` (`"<ms>"`, `"-1"` lost, `""` hide; [`logic::parse_ping`]),
//! `"shell.hide"`, `"shell.show"`, `"faith.prayer"` / `"faith.pre"` / `"faith.adhkar"` /
//! `"faith.ayah"` / `"faith.tasbeeh"` / `"faith.changed"` (prayer alerts, reminders, ayah of the
//! day and tasbeeh from `kinora-faith`, see [`faith`]), `"notes.quick"` (open the quick-note box,
//! see [`note`]),
//! plus the core `"theme"`, `"display"`, `"workarea"`, `"power"`.
// On macOS only the platform-neutral parts build (shared recording preferences, task / time
// parsing, alarms, surah names); the Mac notch window lives in the app (GPUI).

#[cfg(windows)]
mod actions;
#[cfg(windows)]
mod agent;
#[cfg(windows)]
mod alarm;
#[cfg(windows)]
mod alarm_sound;
#[cfg(windows)]
mod assistant;
pub mod alarms;
#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod campreview;
#[cfg(windows)]
mod downloads;
#[cfg(windows)]
mod export;
#[cfg(windows)]
mod faith;
#[cfg(windows)]
mod focus;
#[cfg(windows)]
mod hints;
#[cfg(windows)]
mod island;
#[cfg(windows)]
mod home;
#[cfg(windows)]
mod listen;
pub mod logic;
#[cfg(windows)]
mod media;
#[cfg(windows)]
mod note;
#[cfg(windows)]
mod privacy;
#[cfg(windows)]
mod ptrhook;
#[cfg(windows)]
mod quran;
#[cfg(windows)]
mod rec;
#[cfg(windows)]
mod record;
pub mod recprefs;
#[cfg(windows)]
mod shelf;
pub mod surahs;
#[cfg(windows)]
mod sys;
#[cfg(windows)]
mod sysinfo;
#[cfg(windows)]
mod tasks;
#[cfg(windows)]
mod timer;
#[cfg(windows)]
mod toast;
#[cfg(windows)]
mod view;

#[cfg(windows)]
pub use shell_module::modules;

#[cfg(windows)]
mod shell_module {
use super::*;
use kinora_shell_core::runtime::{self, ListenerId};
use kinora_shell_core::{hotkeys, services, settings, shell, Module};

/// Shell-thread modules of this crate, started by the app inside `runtime::spawn_with`.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(NotchModule::default())]
}

#[derive(Default)]
struct NotchModule {
    hk_toggle: Option<hotkeys::HotkeyId>,
    hk_task: Option<hotkeys::HotkeyId>,
    shell_listener: Option<shell::ListenerId>,
    listeners: Vec<ListenerId>,
}

fn register_page() {
    use settings::*;
    let on = |k: &'static str, d: bool| move || get_bool(k, d);
    page(
        "Notch",
        "\u{E7F4}",
        20,
        vec![
            toggle("notch.enabled", "Show the notch", true).hint("Live activities at the top of the screen"),
            header("Appearance"),
            choice("notch.style", "Style", &["Attached notch", "Floating pill"], 0),
            choice("notch.size", "Size", &["Compact", "Balanced", "Large"], 1),
            choice("notch.monitor", "Monitor", &["Primary monitor", "Monitor with the mouse"], 0),
            note("Position: Centre. To move the notch, open it and drag an empty part of it along the top edge.")
                .visible_if(|| logic::pos_centred(get_num(island::KEY_POS_X, 0.5))),
            button("Reset to centre", island::reset_position)
                .hint("Position: Custom. Double-clicking an empty part of the open notch also centres it")
                .visible_if(|| !logic::pos_centred(get_num(island::KEY_POS_X, 0.5))),
            slider("notch.opacity", "Opacity", 40.0, 100.0, 5.0, 100.0).unit("%").hint("How see-through the black background is; text and icons stay solid"),
            toggle("notch.showDate", "Show the date next to the time", false),
            toggle("notch.hideIdle", "Hidden until something happens", false).hint("Touch the top edge of the screen with the mouse to reveal it"),
            toggle("notch.hoverExpand", "Expand on hover", true).hint("Rest the mouse on the notch for a moment. Until then clicks reach the window below it"),
            toggle("notch.hideFullscreen", "Hide over full-screen apps", true).hint("Important alerts still appear"),
            header("Live activities"),
            toggle("notch.media", "Now playing", true).hint("Title, artwork and controls for any media app"),
            toggle("notch.volume", "Volume indicator", true),
            toggle("notch.devices", "Audio device changes", true).hint("For example “Headphones connected”"),
            toggle("notch.recording", "Kinora recording status", true).hint("A red dot and the time while Kinora records; click to open Kinora"),
            toggle("notch.micmute", "Microphone mute state", true).hint("A red dot while the microphone is muted"),
            toggle("notch.timer", "Timer, stopwatch and Pomodoro", true),
            slider("notch.pomodoro.work", "Pomodoro focus length", 5.0, 90.0, 5.0, 25.0).unit("min").visible_if(on("notch.timer", true)),
            slider("notch.pomodoro.break", "Pomodoro break length", 1.0, 30.0, 1.0, 5.0).unit("min").visible_if(on("notch.timer", true)),
            toggle("notch.timer.sound", "Play a sound when a timer ends", true).visible_if(on("notch.timer", true)),
            header("Alarms"),
            toggle(alarm::KEY_ON, "Alarms", true).hint("Kinora must be running; it starts with Windows if you enabled that. Alarms ring in the notch, so keep the notch on"),
            button("Open alarms", alarm::open_from_settings).hint("Add, edit and switch alarms in the notch (also under Time in the open notch)").visible_if(on(alarm::KEY_ON, true)),
            choice(alarm::KEY_WEEK_START, "First day of the week", &alarm::WEEK_STARTS, 0).hint("Order of the days when you pick repeat days. Automatic follows the Windows region format (Saturday when Kinora is in Arabic)").visible_if(on(alarm::KEY_ON, true)),
            toggle(alarm::KEY_WAKE, "Wake the PC for alarms", false).hint("Wakes the PC from sleep with a Windows wake timer. Windows must allow wake timers (Power options, Sleep, Allow wake timers) and laptops on battery may ignore them. Not when the PC is shut down").visible_if(on(alarm::KEY_ON, true)),
            toggle(alarm::KEY_SHOW_NEXT, "Show the next alarm in the closed notch", false).hint("A small bell and the time beside the clock").visible_if(on(alarm::KEY_ON, true)),
            toggle("notch.tasks", "Tasks and reminders", true).hint("Quick-add example: “Call Sam 17:30” or “Tea in 10m”"),
            toggle("notch.tasks.sound", "Play a sound for reminders", true).visible_if(on("notch.tasks", true)),
            button("Export tasks…", export::save_dialog).hint("Markdown checklist, CSV (Excel) or JSON").visible_if(on("notch.tasks", true)),
            button("Copy tasks as text", export::copy_text).visible_if(on("notch.tasks", true)),
            toggle("notch.shelf", "File shelf", true).hint("Drop files on the notch to park them, drag them out later"),
            toggle("notch.shelf.keep", "Keep files on the shelf after dragging them out", false).visible_if(on("notch.shelf", true)),
            toggle("notch.privacy", "Microphone and camera indicators", true),
            toggle("notch.privacy.toast", "Announce when an app starts using them", true).visible_if(on("notch.privacy", true)),
            toggle("notch.battery", "Battery and charger notices", true),
            slider("notch.battery.low", "Low battery warning", 5.0, 50.0, 5.0, 20.0).unit("%").visible_if(on("notch.battery", true)),
            toggle("notch.flash", "Apps that need attention", true),
            toggle("notch.toasts", "Notices from other Kinora tools", true),
            toggle("notch.sys", "CPU and memory pill", false).hint("Sampled only while it is on screen"),
        ]
        .into_iter()
        // "Kinora can help" (suggestions + edge wave), defined by kinora-hints.
        .chain(kinora_hints::settings_items())
        .chain([
            header("Quick actions"),
            list(actions::KEY_LIST, "Quick actions", home::open_editor).hint("Shown by the apps button in the open notch: choose them and their order"),
            list(actions::KEY_RAIL, "Pinned beside the clock", home::open_editor).hint("Up to 3 actions on a small rail in the open notch"),
            header("Shortcuts"),
            hotkey("notch.hotkey", "Expand or collapse the notch", "Win+Alt+N"),
            hotkey("notch.hotkey.task", "Quick add a task", "Win+Alt+J"),
        ])
        .collect(),
    );
}

impl NotchModule {
    fn start_all(&mut self) {
        if island::running() || !island::start() {
            return;
        }
        services::set_notch_toast(|glyph, title, text, ms| {
            let (g, t, x) = (glyph.to_owned(), title.to_owned(), text.to_owned());
            runtime::post(move || island::with(move |n, c| n.service_toast(&g, &t, &x, ms, c)));
        });
        // "Kinora can help": cards for suggestions the hint engine accepted (any thread).
        services::set_show_hint(|h| {
            runtime::post(move || island::with(move |n, c| n.acts.hint.push(h, c)));
            true
        });
        self.hk_toggle = Some(hotkeys::bind("notch.hotkey", "Win+Alt+N", || island::with(|n, c| n.toggle_hotkey(c))));
        self.hk_task = Some(hotkeys::bind("notch.hotkey.task", "Win+Alt+J", || {
            if settings::get_bool("notch.tasks", true) {
                island::with(|_, c| tasks::quick_add(c));
            }
        }));
        self.shell_listener = Some(shell::listen(|e, h| match e {
            shell::Event::Activated => {
                island::with(move |n, c| {
                    if let Some(s) = island::surface() {
                        n.on_activated(h, c, &s);
                    }
                });
                // A game (or any top-most app) that gets focus back puts itself above us; take
                // the top spot back now and again once the game has finished re-asserting its own.
                for ms in [0u32, 300, 1200] {
                    runtime::after(ms, || {
                        if let Some(s) = island::surface() {
                            s.raise();
                        }
                    });
                }
            }
            shell::Event::Flash => island::with(move |n, c| n.acts.toast.flash(h, c)),
            _ => {}
        }));
    }

    fn stop_all(&mut self) {
        if let Some(id) = self.hk_toggle.take() {
            hotkeys::unbind(id);
        }
        if let Some(id) = self.hk_task.take() {
            hotkeys::unbind(id);
        }
        if let Some(id) = self.shell_listener.take() {
            shell::unlisten(id);
        }
        services::clear_notch_toast();
        services::clear_show_hint();
        island::stop();
    }
}

/// Run `f` with the notch and its surface context.
fn with_surface(f: impl FnOnce(&mut island::Notch, &mut view::Ctl, &kinora_shell_core::gfx::SurfaceCtx) + 'static) {
    island::with(move |n, c| {
        if let Some(s) = island::surface() {
            f(n, c, &s);
        }
    });
}

impl Module for NotchModule {
    fn id(&self) -> &'static str {
        "notch"
    }
    fn order(&self) -> i32 {
        120
    }
    fn start(&mut self) {
        actions::ensure_defaults();
        register_page();
        agent::install(); // AI agent tools: timer / alarms (kinora-agent)
        if self.listeners.is_empty() {
            let l = &mut self.listeners;
            l.push(runtime::on("shell.hide", |_| {
                island::with(|n, c| {
                    n.core.shell_hidden = true;
                    c.update();
                })
            }));
            l.push(runtime::on("shell.show", |_| {
                island::with(|n, c| {
                    n.core.shell_hidden = false;
                    c.update();
                })
            }));
            // Game sessions change which hide rule applies (see island.rs `fs_hide`).
            for ev in ["game.start", "game.stop"] {
                l.push(runtime::on(ev, |_| island::with(|_, c| c.update())));
            }
            l.push(runtime::on("theme", |_| island::with(|_, c| c.redraw())));
            l.push(runtime::on("display", |_| with_surface(|n, c, s| n.on_display(c, s))));
            l.push(runtime::on("workarea", |_| with_surface(|n, c, s| n.on_display(c, s))));
            l.push(runtime::on("power", |_| {
                island::with(|n, c| {
                    n.acts.toast.power(c);
                    n.acts.tasks.recheck(c);
                    // Resume from sleep: an alarm due meanwhile rings now.
                    n.acts.alarm.recheck(c);
                })
            }));
            l.push(runtime::on("kinora.recording", |p| {
                let p = p.to_owned();
                island::with(move |n, c| {
                    n.acts.rec.on_event(&p, c);
                    if n.acts.rec.busy() {
                        n.acts.record.recording_started(c);
                    }
                });
            }));
            for ev in ["quran.ayah", "quran.state"] {
                l.push(runtime::on(ev, |p| {
                    let p = p.to_owned();
                    island::with(move |n, c| n.acts.quran.on_event(&p, c));
                }));
            }
            l.push(runtime::on(kinora_listen::player::EVENT, |_| island::with(|n, c| n.acts.listen.on_event(c))));
            l.push(runtime::on("net.ping", |p| {
                if let Some(ping) = logic::parse_ping(p) {
                    island::with(move |n, c| n.on_ping(ping, c));
                }
            }));
            // A task sent from the browser extension (kinora-bridge `add_task`).
            l.push(runtime::on("tasks.add", |t| {
                let t = t.to_owned();
                island::with(move |n, c| n.acts.tasks.add_text(c, &t));
            }));
            l.push(runtime::on("faith.prayer", |p| {
                if let Ok(i) = p.trim().parse::<usize>() {
                    island::with(move |n, c| n.acts.faith.on_prayer(i, c));
                }
            }));
            l.push(runtime::on("faith.pre", |p| {
                let mut it = p.split(':').filter_map(|x| x.trim().parse::<i64>().ok());
                if let (Some(i), Some(m)) = (it.next(), it.next()) {
                    island::with(move |n, c| n.acts.faith.on_pre(i.max(0) as usize, m, c));
                }
            }));
            l.push(runtime::on("faith.adhkar", |p| {
                let p = p.to_owned();
                island::with(move |n, c| n.acts.faith.on_adhkar(&p, c));
            }));
            l.push(runtime::on("faith.ayah", |_| island::with(|n, c| n.acts.faith.on_ayah(c))));
            l.push(runtime::on("faith.tasbeeh", |_| island::with(|n, c| n.acts.faith.on_tasbeeh_key(c))));
            l.push(runtime::on("faith.changed", |_| {
                faith::invalidate();
                island::with(|_, c| {
                    c.update();
                    c.redraw();
                });
            }));
            l.push(runtime::on("notes.quick", |_| island::with(|_, c| note::open(c))));
            // The assistant (kinora-assistant): hotkey / --ask open the card; phase changes.
            l.push(runtime::on(kinora_assistant::EVENT_OPEN, |p| {
                let p = p.to_owned();
                island::with(move |n, c| n.acts.assistant.on_open(&p, c));
            }));
            l.push(runtime::on(kinora_assistant::EVENT_CHANGED, |_| island::with(|n, c| n.acts.assistant.on_changed(c))));
            l.push(runtime::on("voice.micmute", |p| {
                let p = p.to_owned();
                island::with(move |n, c| rec::on_micmute(n, &p, c));
            }));
        }
        if settings::get_bool("notch.enabled", true) {
            self.start_all();
        }
    }
    fn stop(&mut self) {
        agent::uninstall();
        self.stop_all();
        for id in self.listeners.drain(..) {
            runtime::off(id);
        }
    }
    fn on_setting(&mut self, key: &str) {
        if key == "notch.enabled" || key == settings::ALL {
            let want = settings::get_bool("notch.enabled", true);
            if want && !island::running() {
                self.start_all();
            } else if !want && island::running() {
                self.stop_all();
            }
            if key != settings::ALL {
                return;
            }
        }
        if !island::running() {
            return;
        }
        if key.starts_with("rec.") || key == settings::ALL {
            island::with(|n, c| n.acts.record.reload(c));
        }
        if key.starts_with("notch.") || key == settings::ALL {
            let k = key.to_owned();
            with_surface(move |n, c, s| n.on_setting(&k, c, s));
        } else if key.starts_with("general.") {
            island::with(|_, c| {
                c.update();
                c.redraw();
            });
        }
    }
}

}
