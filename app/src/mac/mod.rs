//! Kinora on macOS: the hub with the cross-platform tools (Quran, prayer times, notes, PDF reader,
//! AI, archives, file tools, downloads, send to phone), the recorder, studio editors and Settings
//! (shared with Windows), the shell thread (portable runtime), an app menu, and the notch built
//! into the MacBook's own notch ([`notch`]). Windows-only tools (cleaner, tweaks, Game Mode…) are
//! not part of the Mac build.

mod media;
mod native;
pub mod notch;

use crate::{launcher, settings_ui, UiCmd};
use futures::StreamExt;
use gpui::*;
use kinora_shell_core::{runtime, services, settings as store};

actions!(kinora_mac, [MenuHub, MenuRecord, MenuAudio, MenuSettings, MenuNotch, MenuOpenNotch, MenuQuit, MenuHide]);

/// Notch settings keys used on macOS (the Windows notch has many more).
fn register_notch_page() {
    use kinora_shell_core::settings::*;
    page(
        "Notch",
        "\u{E7F4}",
        20,
        vec![
            toggle("notch.enabled", "Show the notch", true)
                .hint("Kinora grows out of your Mac's notch: rest the pointer on it to open it. Recording controls, a timer, tasks and what's playing live there."),
            toggle("notch.media", "Show what's playing", true).hint("Music and Spotify. macOS asks once whether Kinora may read and control them."),
        ],
    );
}

pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let startup = args.iter().any(|a| a == "--startup");
    // Finder passes `-psn_…` on old systems; anything else that is not a flag is a project path.
    let open_path = args.iter().find(|a| !a.starts_with('-')).cloned();

    crate::init_logging();
    crate::trace(&format!("start (macOS) args={args:?}"));
    kinora_capture::init_platform();
    std::thread::spawn(|| {
        let e = kinora_project::h264_encoder();
        log::info!("h264 encoder: {}", e.0);
    });

    let (ui_tx, ui_rx) = futures::channel::mpsc::unbounded::<UiCmd>();
    let _ = crate::UI_TX.set(ui_tx);
    kinora_shell_core::i18n::load();
    install_services();
    crate::bridge_settings();
    kinora_project::set_videos_dir_provider(|| {
        let s = store::get_str("general.videoFolder", "");
        let s = s.trim();
        (!s.is_empty()).then(|| std::path::PathBuf::from(s))
    });
    // The shell thread (portable runtime): events (the recorder's `"kinora.recording"`),
    // settings changes and timers for the shared crates.
    // The modules of the cross-platform tools: settings pages, prayer alerts, the Quran and
    // Listen players, downloads, the file organizer's watcher, notes.
    let shell = runtime::spawn_with(|| {
        let mut m = kinora_quran::modules();
        m.extend(kinora_faith::modules());
        m.extend(kinora_notes::modules());
        m.extend(kinora_pdf::modules());
        m.extend(kinora_files::modules());
        m.extend(kinora_share::modules());
        m.extend(kinora_downloads::modules());
        m.extend(kinora_listen::modules());
        m
    });
    *crate::SHELL.lock() = Some(shell);
    runtime::post(|| {
        let _ = runtime::on("kinora.recording", |p| {
            notch::send(notch::NotchMsg::Rec(p.to_owned()));
        });
        // The Quran player's live ayah / play state, and prayer-time alerts, shown in the notch.
        for ev in ["quran.ayah", "quran.state"] {
            let _ = runtime::on(ev, |p| {
                notch::send(notch::NotchMsg::Quran(p.to_owned()));
            });
        }
        for ev in ["faith.prayer", "faith.pre", "faith.adhkar"] {
            let _ = runtime::on(ev, move |p| {
                notch::send(notch::NotchMsg::Faith(ev, p.to_owned()));
            });
        }
    });

    let app = Application::new().with_assets(crate::Assets);
    // Dock icon clicked: show the hub (Kinora's home).
    app.on_reopen(|cx| crate::hub::open(cx, None));
    app.run(move |cx: &mut App| {
        crate::bind_app_keys(cx);
        cx.bind_keys([
            KeyBinding::new("cmd-q", MenuQuit, None),
            KeyBinding::new("cmd-o", MenuHub, None),
            KeyBinding::new("cmd-,", MenuSettings, None),
            KeyBinding::new("cmd-h", MenuHide, None),
            KeyBinding::new("ctrl-alt-n", MenuOpenNotch, None),
        ]);
        cx.on_action(|_: &MenuHub, cx| crate::hub::open(cx, None));
        cx.on_action(|_: &MenuRecord, cx| launcher::open_recorder(cx, false));
        cx.on_action(|_: &MenuAudio, cx| launcher::open_recorder(cx, true));
        cx.on_action(|_: &MenuSettings, cx| settings_ui::open(cx, ""));
        cx.on_action(|_: &MenuNotch, cx| {
            store::set_bool("notch.enabled", !notch::enabled());
            store::save();
            let _ = cx;
        });
        cx.on_action(|_: &MenuHide, cx| cx.hide());
        cx.on_action(|_: &MenuOpenNotch, _| {
            notch::send(notch::NotchMsg::Toggle);
        });
        cx.on_action(|_: &MenuQuit, cx| crate::quit_app(cx));
        cx.set_menus(vec![
            Menu {
                name: "Kinora".into(),
                items: vec![
                    MenuItem::action("Open Kinora", MenuHub),
                    MenuItem::action("Settings…", MenuSettings),
                    MenuItem::separator(),
                    MenuItem::action("Hide Kinora", MenuHide),
                    MenuItem::action("Quit Kinora", MenuQuit),
                ],
            },
            Menu {
                name: "Record".into(),
                items: vec![
                    MenuItem::action("Record Screen…", MenuRecord),
                    MenuItem::action("Audio Studio…", MenuAudio),
                    MenuItem::separator(),
                    MenuItem::action("Open the Notch", MenuOpenNotch),
                    MenuItem::action("Show / Hide the Notch", MenuNotch),
                ],
            },
        ]);

        kinora_captions::register_settings();
        settings_ui::register_general();
        register_notch_page();
        cx.on_app_quit(|_| {
            crate::shutdown_shell();
            async {}
        })
        .detach();

        // The recorder window always exists (it owns the recording hotkeys); it starts hidden and
        // the hub is Kinora's home, as on Windows.
        launcher::open_launcher(cx, false);
        let opened = open_path.as_deref().is_some_and(|p| crate::open_project(p, cx));
        if !startup && !opened {
            crate::hub::open(cx, None);
        }
        notch::open(cx);

        let mut rx = ui_rx;
        cx.spawn(async move |cx| {
            while let Some(cmd) = rx.next().await {
                if cx.update(|cx| crate::handle(cmd, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    });
}

fn install_services() {
    services::set_open_hub(|| crate::send(UiCmd::OpenHub));
    services::set_open_settings(|page| crate::send(UiCmd::OpenSettings(page.to_owned())));
    services::set_open_tool(|id| crate::send(UiCmd::OpenTool(id.to_owned())));
    services::set_notify(|title, text, important| crate::send(UiCmd::Notify { title: title.to_owned(), text: text.to_owned(), important }));
    // Toasts meant for the notch (`"!"` glyph prefix = important).
    services::set_notch_toast(|glyph, title, text, _ms| {
        crate::send(UiCmd::Notify { title: title.to_owned(), text: text.to_owned(), important: services::is_important(glyph) })
    });
}

/// Show a notification in the notch; false when the notch is off (the caller shows a window).
pub fn notch_toast(title: &str, text: &str, important: bool) -> bool {
    notch::running() && notch::send(notch::NotchMsg::Toast(title.to_owned(), text.to_owned(), important))
}

/// A setting changed (GPUI thread).
pub fn on_setting(key: &str, cx: &mut App) {
    if key == "notch.enabled" || key == store::ALL {
        if notch::enabled() {
            notch::open(cx);
        } else {
            notch::close(cx);
        }
    }
    notch::send(notch::NotchMsg::Setting(key.to_owned()));
}

/// App exit: nothing to restore on macOS.
pub fn shutdown() {}
