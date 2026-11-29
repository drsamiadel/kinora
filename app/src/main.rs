// Kinora — PC toolkit: screen recorder + studio, audio studio, notch, game mode, cleaner and more.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// The macOS build leaves out the Windows toolkit, so some shared helpers have no caller there.
#![cfg_attr(not(windows), allow(dead_code))]

mod anchor;
mod area;
mod audio_editor;
mod editor;
mod launcher;
mod rtl_text;
mod settings;
mod settings_ui;
mod studio;
mod text_area;
mod text_edit;
mod theme;
mod titlebar;
mod toast;
// Windows only: elevation, single instance (macOS: LaunchServices), AI action confirmations.
#[cfg(windows)]
mod agent_confirm;
#[cfg(windows)]
mod elevation;
mod hub;
mod hub_search;
#[cfg(windows)]
mod instance;
mod pdf;
mod tools;
// macOS: app start-up, the notch around the hardware notch, the menu-bar item.
#[cfg(target_os = "macos")]
mod mac;

use futures::channel::mpsc::UnboundedSender;
#[cfg(windows)]
use futures::StreamExt;
use gpui::*;
use kinora_shell_core::{hotkeys, ShellHandle};
#[cfg(windows)]
use kinora_shell_core::services;
#[cfg(windows)]
use kinora_shell_core::tray;
use std::borrow::Cow;
use std::sync::OnceLock;

/// The shell's settings store (`shell.json`); `crate::settings` is the recorder's own file.
use kinora_shell_core::settings as store;

actions!(kinora, [TogglePlay, Split, DeleteSelected, AddZoom, AddMarker, Undo, Redo, StepBack, StepForward, CloseOverlay]);

struct Assets;

macro_rules! embed {
    ($($name:literal),* $(,)?) => {
        fn embedded(path: &str) -> Option<&'static [u8]> {
            match path {
                $(concat!("icons/", $name, ".svg") => Some(include_bytes!(concat!("../../assets/icons/", $name, ".svg"))),)*
                "logo.svg" => Some(include_bytes!("../../assets/logo.svg")),
                "logo-64.png" => Some(include_bytes!("../../assets/logo-64.png")),
                _ => None,
            }
        }
    };
}

embed!(
    "play", "pause", "stop", "record", "restart", "trash", "scissors", "plus", "zoom", "monitor", "window", "area",
    "camera", "mic", "speaker", "x", "minus", "folder", "undo", "redo", "export", "check", "cursor", "style", "speed",
    "refresh", "chevron", "keyboard", "eye-off", "copy", "wave", "file-in", "sparkle", "sliders", "flag", "gear",
    "search", "pin", "star", "eye", "link", "globe", "calc", "file", "image", "gamepad", "quran", "package", "thermometer", "drive", "lock", "menu", "layout", "pdf", "pdf-note", "pdf-highlight", "mosque", "note", "chart", "code", "rename", "organize", "merge", "shot-arrow", "shot-rect", "shot-highlight", "shot-pen", "shot-text", "shot-blur", "shot-pixelate", "shot-crop", "shot-ocr", "shot-pipette", "phone", "qr",
    "chevron-right", "chevron-left", "status-ok", "status-warn", "status-fail", "status-pending", "status-info",
    "film", "type", "captions", "download", "bolt"
);

impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        Ok(embedded(path).map(Cow::Borrowed))
    }
    fn list(&self, _path: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(vec![])
    }
}

struct FileLogger(parking_lot::Mutex<Option<std::fs::File>>);

impl log::Log for FileLogger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Info && !m.target().starts_with("wgpu") && !m.target().starts_with("naga") && !m.target().starts_with("pdf_extract") && !m.target().starts_with("lopdf")
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            use std::io::Write;
            let line = format!("[{}] {}: {}\n", r.level(), r.target(), r.args());
            eprint!("{line}");
            if let Some(f) = self.0.lock().as_mut() {
                let _ = f.write_all(line.as_bytes());
            }
        }
    }
    fn flush(&self) {}
}

/// Start-up trace in `%TEMP%\kinora-start.log` (kept short): where Kinora gets stuck or why a
/// file cannot be written, also when it runs as administrator and its normal log fails.
pub(crate) fn trace(msg: &str) {
    use std::io::Write;
    let p = std::env::temp_dir().join("kinora-start.log");
    if std::fs::metadata(&p).map(|m| m.len() > 64 * 1024).unwrap_or(false) {
        let _ = std::fs::remove_file(&p);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        #[cfg(windows)]
        {
            let st = unsafe { kinora_shell_core::windows::Win32::System::SystemInformation::GetLocalTime() };
            let _ = writeln!(f, "{:02}:{:02}:{:02}.{:03} [{}] {msg}", st.wHour, st.wMinute, st.wSecond, st.wMilliseconds, std::process::id());
        }
        #[cfg(not(windows))]
        {
            let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
            let _ = writeln!(f, "{ms} [{}] {msg}", std::process::id());
        }
    }
}

fn init_logging() {
    let path = settings::config_dir().join("kinora.log");
    let _ = std::fs::create_dir_all(settings::config_dir());
    let f = match std::fs::File::create(&path) {
        Ok(f) => Some(f),
        Err(e) => {
            trace(&format!("cannot create {}: {e}", path.display()));
            None
        }
    };
    let logger = Box::leak(Box::new(FileLogger(parking_lot::Mutex::new(f))));
    let _ = log::set_logger(logger);
    log::set_max_level(log::LevelFilter::Info);
}

#[cfg(target_os = "macos")]
fn main() {
    mac::main();
}

#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // ---- command line (before anything else starts) ----
    if let Some(i) = args.iter().position(|a| a == kinora_shell_core::watchdog::ARG) {
        let pid = args.get(i + 1).and_then(|p| p.parse::<u32>().ok()).unwrap_or(0);
        std::process::exit(kinora_shell_core::watchdog::watchdog_main(pid));
    }
    // Elevated cleaner helper, scheduled task (un)registration, WSL disk compaction.
    {
        let full: Vec<String> = std::env::args().collect();
        // "Run as administrator": elevated (un)registration of the logon task.
        if let Some(code) = elevation::cli(&full) {
            std::process::exit(code);
        }
        if let Some(code) = kinora_clean::cli(&full) {
            std::process::exit(code);
        }
        // Elevated one-shot helpers of the other tools (each returns None for foreign args).
        if let Some(code) = kinora_net::cli(&full) {
            std::process::exit(code);
        }
        if let Some(code) = kinora_tweaks::cli(&full) {
            std::process::exit(code);
        }
        if let Some(code) = kinora_startup::cli(&full) {
            std::process::exit(code);
        }
        if let Some(code) = kinora_health::cli(&full) {
            std::process::exit(code);
        }
        // Developer tools: elevated hosts / system-variable helper and the Ctrl+C helper.
        if let Some(code) = kinora_devtools::cli(&full) {
            std::process::exit(code);
        }
        // Window tools: the watchdog's un-pin of always-on-top windows after a crash.
        if let Some(code) = kinora_wintools::cli(&full) {
            std::process::exit(code);
        }
        // Send to phone: `--share-firewall add|remove` (elevated, scoped firewall rule).
        if let Some(code) = kinora_share::cli(&full) {
            std::process::exit(code);
        }
        // Right-click menu: `--explorer <action> <paths…>` (forwards to the running Kinora).
        if let Some(code) = kinora_explorer::cli(&full) {
            std::process::exit(code);
        }
        // Browser extension: native messaging host (`--native-host`, or the
        // `chrome-extension://<id>/` origin Chrome / Edge pass); talks to the running Kinora.
        if let Some(code) = kinora_bridge::cli(&full) {
            std::process::exit(code);
        }
        // AI agent tools: `--mcp` MCP server on stdio (Claude Desktop / Claude Code); forwards to the running Kinora.
        if let Some(code) = kinora_agent::cli(&full) {
            std::process::exit(code);
        }
    }
    // Mic mute restore written by the voice module for the watchdog (`--voice-restore …`).
    if let Some(i) = args.iter().position(|a| a == kinora_voice::RESTORE_ARG) {
        std::process::exit(kinora_voice::restore_main(args.get(i + 1).map(String::as_str).unwrap_or("")));
    }
    // "Download with Kinora": `--download <url>` / `--download-video <url>` (browser extension,
    // scripts). Taken out first so the address is never mistaken for a project path.
    let (args, download_req) = kinora_downloads::take_cli(args);
    // "Listen in Kinora": `--listen <url>` plays a video page's audio (kinora-listen).
    let (args, listen_req) = kinora_listen::take_cli(args);
    // The assistant: `--ask "<text>"` (kinora-assistant), answered in the notch.
    let (args, ask_req) = kinora_assistant::take_cli(args);
    if args.iter().any(|a| a == "--quit") {
        if !instance::acquire() {
            instance::send(&instance::Request::Quit);
        }
        return;
    }
    // `--replace <pid>` / `--show <id>`: a restart with / without administrator rights.
    let launch = elevation::parse_launch(&args);
    let startup = launch.startup;
    let open_path = launch.open_path.clone();
    let show = launch.show.clone();

    // ---- single instance: a second launch focuses the running Kinora ----
    // A restart first waits for the Kinora it replaces to quit (it quits right after this
    // process was created), so the two never run side by side.
    trace(&format!(
        "start args={args:?} elevated={} APPDATA={:?} cwd={:?} data={}",
        elevation::elevated(),
        std::env::var_os("APPDATA"),
        std::env::current_dir().ok(),
        kinora_shell_core::util::data_dir().display()
    ));
    let acquired = match launch.replace {
        Some(pid) => elevation::acquire_after(pid),
        None => instance::acquire(),
    };
    trace(&format!("single instance acquired={acquired}"));
    if !acquired {
        let req = match (&download_req, &open_path) {
            (Some(d), _) => instance::Request::Download(d.clone()),
            _ if listen_req.is_some() => instance::Request::Listen(listen_req.clone().unwrap_or_default()),
            _ if ask_req.is_some() => instance::Request::Ask(ask_req.clone().unwrap_or_default()),
            (None, Some(p)) => instance::Request::Open(absolute(p)),
            (None, None) => instance::Request::Hub,
        };
        instance::send(&req);
        return;
    }

    init_logging();
    trace("logging ready");
    kinora_capture::init_platform();
    // probe the hardware encoder in the background so the first recording starts fast
    std::thread::spawn(|| {
        let e = kinora_project::h264_encoder();
        log::info!("h264 encoder: {}", e.0);
    });

    // ---- shell side: watchdog, i18n, services, tray, modules ----
    let (ui_tx, ui_rx) = futures::channel::mpsc::unbounded::<UiCmd>();
    let _ = UI_TX.set(ui_tx);
    kinora_shell_core::watchdog::start();
    kinora_shell_core::i18n::load();
    install_services();
    install_tray();
    bridge_settings();
    instance::listen(|req| {
        send(match req {
            // `kinora.exe --ask "<text>"` from a second launch: the assistant answers in the notch.
            instance::Request::Ask(text) => {
                kinora_assistant::ask_external(text);
                return;
            }
            instance::Request::Hub => UiCmd::OpenHub,
            instance::Request::Open(p) => UiCmd::OpenPath(p),
            // `--download <url>` from a second launch: starts silently, the notch shows it.
            instance::Request::Download(id) => UiCmd::OpenTool(kinora_downloads::quick::to_background(&id)),
            instance::Request::Listen(url) => UiCmd::OpenTool(format!("{}{url}", kinora_listen::PREFIX)),
            instance::Request::Quit => UiCmd::Quit,
        })
    });
    // The videos folder chosen in Settings → General (read live).
    kinora_project::set_videos_dir_provider(|| {
        let s = kinora_shell_core::settings::get_str("general.videoFolder", "");
        let s = s.trim();
        (!s.is_empty()).then(|| std::path::PathBuf::from(s))
    });
    // Elevated: let normal right-click menu launches reach the Explorer menu listener too.
    if let Some(sa) = elevation::instance_sa() {
        kinora_explorer::ipc::set_event_security(sa.as_ptr() as usize);
    }
    let shell = kinora_shell_core::runtime::spawn_with(|| {
        let mut m = kinora_notch::modules();
        m.extend(kinora_game::modules());
        m.extend(kinora_clean::modules());
        m.extend(kinora_productivity::modules());
        m.extend(kinora_voice::modules());
        m.extend(kinora_quran::modules());
        m.extend(kinora_faith::modules());
        m.extend(kinora_notes::modules());
        m.extend(kinora_net::modules());
        m.extend(kinora_tweaks::modules());
        m.extend(kinora_health::modules());
        m.extend(kinora_startup::modules());
        m.extend(kinora_explorer::modules());
        m.extend(kinora_workspaces::modules());
        m.extend(kinora_pdf::modules());
        m.extend(kinora_devtools::modules());
        m.extend(kinora_snippets::modules());
        m.extend(kinora_wintools::modules());
        m.extend(kinora_wellbeing::modules());
        m.extend(kinora_files::modules());
        m.extend(kinora_shot::modules());
        m.extend(kinora_share::modules());
        m.extend(kinora_downloads::modules());
        m.extend(kinora_listen::modules());
        m.extend(kinora_bridge::modules());
        m.extend(kinora_hints::modules());
        m.extend(kinora_agent::modules());
        m.extend(kinora_assistant::modules());
        m.extend(kinora_automations::modules());
        m.extend(kinora_update::modules());
        // The assistant / MCP can create automations (add_automation, Confirm risk).
        kinora_agent::set_automation_hooks(kinora_agent::AutomationHooks {
            add: kinora_automations::add_from_value,
            schema: kinora_automations::schema,
            check: |v| kinora_automations::parse_spec(v).map(|_| ()),
        });
        m
    });
    *SHELL.lock() = Some(shell);
    // Runs on the shell thread after every module started, so "Quit" stays last in the menu.
    kinora_shell_core::runtime::post(|| {
        tray::add_separator();
        tray::add_item("Quit Kinora", || send(UiCmd::Quit));
    });

    Application::new().with_assets(Assets).run(move |cx: &mut App| {
        bind_app_keys(cx);
        kinora_captions::register_settings();
        settings_ui::register_general();
        sync_autostart();
        elevation::sync_at_startup(cx);
        cx.on_app_quit(|_| {
            shutdown_shell();
            async {}
        })
        .detach();
        // The recorder window always exists (it owns the recording hotkeys): it starts hidden
        // and is shown from the hub's "Record screen", the tray or `open_tool("record")`.
        launcher::open_launcher(cx, false);
        let opened_project = open_path.as_deref().is_some_and(|p| open_project(p, cx));
        match show.as_deref() {
            Some("settings") => settings_ui::open(cx, "General"),
            Some(id) => handle(UiCmd::OpenTool(id.to_owned()), cx),
            None if !startup && !opened_project && download_req.is_none() && listen_req.is_none() && ask_req.is_none() => hub::open(cx, None),
            None => {}
        }
        if let Some(d) = download_req {
            handle(UiCmd::OpenTool(kinora_downloads::quick::to_background(&d)), cx);
        }
        // `--listen <url>`: the notch shows the player (no window opens).
        if let Some(u) = listen_req {
            kinora_listen::play_url(&u);
        }
        // `--ask "<text>"` on a fresh start: once the notch is up.
        if let Some(t) = ask_req {
            kinora_shell_core::runtime::post(move || {
                kinora_shell_core::runtime::after(1500, move || kinora_assistant::ask_external(t));
            });
        }
        let mut rx = ui_rx;
        cx.spawn(async move |cx| {
            while let Some(cmd) = rx.next().await {
                if cx.update(|cx| handle(cmd, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    });
}

/// Editor / audio studio / text box key bindings (both platforms).
fn bind_app_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("space", TogglePlay, Some("Editor")),
        KeyBinding::new("s", Split, Some("Editor")),
        KeyBinding::new("delete", DeleteSelected, Some("Editor")),
        KeyBinding::new("backspace", DeleteSelected, Some("Editor")),
        KeyBinding::new("z", AddZoom, Some("Editor")),
        KeyBinding::new("ctrl-z", Undo, Some("Editor")),
        KeyBinding::new("ctrl-shift-z", Redo, Some("Editor")),
        KeyBinding::new("ctrl-y", Redo, Some("Editor")),
        KeyBinding::new("cmd-z", Undo, Some("Editor")),
        KeyBinding::new("cmd-shift-z", Redo, Some("Editor")),
        KeyBinding::new("left", StepBack, Some("Editor")),
        KeyBinding::new("right", StepForward, Some("Editor")),
        KeyBinding::new("escape", CloseOverlay, Some("Editor")),
        KeyBinding::new("escape", CloseOverlay, Some("Area")),
        KeyBinding::new("space", TogglePlay, Some("AudioEditor")),
        KeyBinding::new("s", Split, Some("AudioEditor")),
        KeyBinding::new("delete", DeleteSelected, Some("AudioEditor")),
        KeyBinding::new("backspace", DeleteSelected, Some("AudioEditor")),
        KeyBinding::new("m", AddMarker, Some("AudioEditor")),
        KeyBinding::new("ctrl-z", Undo, Some("AudioEditor")),
        KeyBinding::new("ctrl-shift-z", Redo, Some("AudioEditor")),
        KeyBinding::new("ctrl-y", Redo, Some("AudioEditor")),
        KeyBinding::new("cmd-z", Undo, Some("AudioEditor")),
        KeyBinding::new("cmd-shift-z", Redo, Some("AudioEditor")),
        KeyBinding::new("left", StepBack, Some("AudioEditor")),
        KeyBinding::new("right", StepForward, Some("AudioEditor")),
        KeyBinding::new("escape", CloseOverlay, Some("AudioEditor")),
    ]);
    // Text boxes inside the studio windows (text overlays, export bitrate): their keys are
    // typing / caret keys, not the editor's single-key shortcuts.
    for ctx in ["TextArea", "TextField"] {
        cx.bind_keys(["space", "s", "z", "m", "delete", "backspace", "left", "right"].map(|k| KeyBinding::new(k, NoAction, Some(ctx))));
    }
}

// ---- shell ↔ GPUI glue -------------------------------------------------------------------------

/// Requests that reach the GPUI thread from the shell thread, other threads and second launches.
pub enum UiCmd {
    OpenHub,
    OpenSettings(String),
    OpenTool(String),
    Recorder { audio: bool },
    Notify { title: String, text: String, important: bool },
    OpenPath(String),
    /// A settings key changed (from `settings::subscribe`).
    Setting(String),
    /// A combo recorded by `hotkeys::capture` for the Settings window.
    HotkeyCaptured(hotkeys::Combo),
    ExportSettings,
    ImportSettings,
    /// Restart as administrator, then open this tool (`"settings"`, `"game"`…).
    RestartElevated(&'static str),
    Quit,
}

static UI_TX: OnceLock<UnboundedSender<UiCmd>> = OnceLock::new();
static SHELL: parking_lot::Mutex<Option<ShellHandle>> = parking_lot::Mutex::new(None);

/// Send a command to the GPUI thread (any thread). The GPUI side awaits the channel, so
/// nothing polls while idle.
pub fn send(cmd: UiCmd) {
    if let Some(tx) = UI_TX.get() {
        let _ = tx.unbounded_send(cmd);
    }
}

#[cfg(windows)]
fn absolute(p: &str) -> String {
    match std::fs::canonicalize(p) {
        Ok(c) => {
            let s = c.display().to_string();
            s.strip_prefix(r"\\?\").map(str::to_owned).unwrap_or(s)
        }
        Err(_) => p.to_owned(),
    }
}

#[cfg(windows)]
fn install_services() {
    services::set_open_hub(|| send(UiCmd::OpenHub));
    services::set_open_settings(|page| send(UiCmd::OpenSettings(page.to_owned())));
    services::set_open_tool(|id| send(UiCmd::OpenTool(id.to_owned())));
    services::set_notify(|title, text, important| {
        if services::has_notch_toast() {
            // U+E7E7 = bell (Segoe Fluent Icons); a leading '!' marks it important.
            services::notch_toast(if important { "!\u{E7E7}" } else { "\u{E7E7}" }, title, text, 0);
        } else {
            send(UiCmd::Notify { title: title.to_owned(), text: text.to_owned(), important });
        }
    });
}

#[cfg(windows)]
fn install_tray() {
    tray::add_item("Open Kinora", services::open_hub);
    tray::add_item("Record screen", || send(UiCmd::Recorder { audio: false }));
    tray::add_item("Audio studio", || services::open_tool(hub::AUDIO_STUDIO));
    tray::add_item("Quick search", || services::open_tool("search-popup"));
    tray::add_item("Clean up now", services::run_cleaner);
    tray::add_separator();
    tray::add_item("Settings", || services::open_settings(""));
    if tray_enabled() {
        tray::show("Kinora");
    }
}

/// Forward every settings change to the GPUI thread (a blocked thread, no polling).
fn bridge_settings() {
    let rx = store::subscribe();
    let _ = std::thread::Builder::new().name("kinora-settings-ui".into()).spawn(move || {
        for key in rx.iter() {
            send(UiCmd::Setting(key));
        }
    });
}

pub fn tray_enabled() -> bool {
    store::get_bool("general.tray", true)
}

/// Make the Run entry match "Start with Windows" (first run: adopt what the registry says).
/// While "Run as administrator" is on, its logon task starts Kinora instead: no Run entry.
#[cfg(windows)]
fn sync_autostart() {
    if elevation::task_on() {
        instance::set_autostart(false);
    } else if !store::has("general.startup") {
        if instance::autostart_registered() {
            store::set_bool("general.startup", true);
        }
    } else {
        instance::set_autostart(store::get_bool("general.startup", false));
    }
}

/// Open a recording / audio project folder in its editor. False if it is neither.
/// Only one studio window exists at a time: the editors switch / reuse it (see `studio`).
pub fn open_project(p: &str, cx: &mut App) -> bool {
    // A `.pdf` path (command line, second launch, Explorer) opens the PDF reader.
    if kinora_pdf::is_pdf(p) {
        pdf::open_reader(p, cx);
        return true;
    }
    // An archive ("Open with → Kinora", command line) opens in the Archives tool.
    if kinora_archive::is_archive(p) && std::path::Path::new(p).is_file() {
        tools::archives::open_archive(cx, p);
        return true;
    }
    let dir = kinora_project::ProjectDir::new(p);
    if dir.file(kinora_project::RECORDING_FILE).exists() {
        editor::open_editor(dir, cx);
        true
    } else if dir.is_audio() {
        audio_editor::open_audio_editor(dir, cx);
        true
    } else {
        false
    }
}

#[cfg(windows)]
fn handle(cmd: UiCmd, cx: &mut App) {
    match cmd {
        UiCmd::OpenHub => hub::open(cx, None),
        UiCmd::OpenSettings(page) => settings_ui::open(cx, &page),
        UiCmd::OpenTool(id) => match id.as_str() {
            "record" | "recorder" | "screen" => launcher::open_recorder(cx, false),
            "settings" => settings_ui::open(cx, ""),
            "record-start" => launcher::start_recording(cx),
            "record-area" => launcher::pick_area_and_record(cx),
            "record-toggle" => launcher::toggle_recording(cx),
            "record-pause" => launcher::toggle_recording_pause(cx),
            "clipboard-popup" => tools::clipboard::open_popup(cx),
            kinora_update::RESTART_ROUTE => restart_after_update(cx),
            "search-popup" => tools::search::open_popup(cx),
            "snap-layouts" => tools::wintools::open_picker(cx),
            id if id.starts_with("pdf:") => pdf::open_reader(&id[4..], cx),
            // File tools (kinora-files): `rename:` / `images:` / `pdfmerge:` + `|`-joined paths.
            x if x.starts_with("rename:") => tools::rename::open_request(cx, x),
            x if x.starts_with("images:") => tools::images::open_request(cx, x),
            x if x.starts_with("compress:") => tools::compress::open_request(cx, x),
            x if x.starts_with("pdfmerge:") => tools::pdftools::open_request(cx, x),
            // Archives (kinora-archive): `archive-open:` / `-here:` / `-to:` / `-zip:` / `-7z:` / `-new:`.
            x if tools::archives::handles(x) => tools::archives::open_request(cx, x),
            // Screenshots / send to phone (kinora-shot, kinora-share).
            // From the hotkey the screen is already frozen; from a button (notch, tray, hub)
            // nothing is captured yet, so freeze it first (the grab calls back here).
            "shot-capture" => {
                if kinora_shot::has_pending() {
                    tools::shot::open_overlay(cx)
                } else {
                    kinora_shot::request(kinora_shot::capture::Mode::Shot, 120)
                }
            }
            x if x.starts_with("ocr:") => tools::shot::open_request(cx, x),
            // Browser screenshot saved by kinora-bridge: open it in the screenshot editor.
            x if x.starts_with("shot-edit:") => tools::shot::open_image_file(cx, std::path::PathBuf::from(&x["shot-edit:".len()..]), false),
            x if x.starts_with("send:") => tools::share::open_request(cx, x),
            // Downloads: `download:<url>` / `download-video:<url>` (`--download`, `--download-video`).
            // Silent downloads: `download-bg:<url>` / `download-video-bg:<url>` (notch suggestions,
            // the browser extension, `--download`): no window; the notch shows the progress.
            // Without the notch they open the Downloads page as before.
            x if kinora_downloads::quick::handles(x) => {
                if !kinora_downloads::quick::silent_ok() {
                    tools::downloads::open_request(cx, &kinora_downloads::quick::to_foreground(x));
                } else if let Err(e) = kinora_downloads::quick::start_route(x) {
                    log::warn!("downloads: {e}");
                }
            }
            x if x.starts_with(kinora_downloads::FILE_PREFIX) || x.starts_with(kinora_downloads::VIDEO_PREFIX) => tools::downloads::open_request(cx, x),
            // "Listen in Kinora": `listen:<url>` (`--listen` in a second launch, `open_tool`).
            x if x.starts_with(kinora_listen::PREFIX) => {
                kinora_listen::handle_request(x);
            }
            // "Kinora can help" → "Add captions" after a recording: `captions:<project dir>`.
            x if x.starts_with("captions:") => editor::open_with_captions(std::path::PathBuf::from(&x["captions:".len()..]), cx),
            // Right-click menu requests (`diskmap:<path>`, `clean-dev:<dir>`, tools still to come).
            x if tools::explorer_menu::handles(x) => tools::explorer_menu::open_request(cx, x),
            // AI agent: "Allow this AI action?" window (`agent-confirm:<id>`, kinora-agent).
            x if x.starts_with(kinora_agent::confirm::ROUTE) => agent_confirm::open(cx, x),
            _ => hub::open(cx, Some(&id)),
        },
        UiCmd::Recorder { audio } => launcher::open_recorder(cx, audio),
        UiCmd::Notify { title, text, important } => toast::show(cx, title, text, important),
        UiCmd::OpenPath(p) => {
            if !open_project(&p, cx) {
                hub::open(cx, None);
            }
        }
        UiCmd::Setting(key) => on_setting(&key, cx),
        UiCmd::HotkeyCaptured(c) => settings_ui::hotkey_captured(cx, c),
        UiCmd::ExportSettings => settings_ui::export_settings(cx),
        UiCmd::ImportSettings => settings_ui::import_settings(cx),
        UiCmd::RestartElevated(show) => elevation::restart_elevated(Some(show), cx),
        UiCmd::Quit => quit_app(cx),
    }
}

#[cfg(not(windows))]
fn handle(cmd: UiCmd, cx: &mut App) {
    match cmd {
        UiCmd::OpenHub => hub::open(cx, None),
        UiCmd::OpenSettings(page) => settings_ui::open(cx, &page),
        UiCmd::OpenTool(id) => match id.as_str() {
            "record" | "recorder" | "screen" => launcher::open_recorder(cx, false),
            "audio" | "audio-studio" => launcher::open_recorder(cx, true),
            "settings" => settings_ui::open(cx, ""),
            "record-start" => launcher::start_recording(cx),
            "record-area" => launcher::pick_area_and_record(cx),
            "record-toggle" => launcher::toggle_recording(cx),
            "record-pause" => launcher::toggle_recording_pause(cx),
            id if id.starts_with("pdf:") => pdf::open_reader(&id[4..], cx),
            // File tools (kinora-files): `rename:` / `images:` / `compress:` / `pdfmerge:` + `|`-joined paths.
            x if x.starts_with("rename:") => tools::rename::open_request(cx, x),
            x if x.starts_with("images:") => tools::images::open_request(cx, x),
            x if x.starts_with("compress:") => tools::compress::open_request(cx, x),
            x if x.starts_with("pdfmerge:") => tools::pdftools::open_request(cx, x),
            x if tools::archives::handles(x) => tools::archives::open_request(cx, x),
            x if x.starts_with("send:") => tools::share::open_request(cx, x),
            // Downloads: silent ones show their progress in the notch when it can, else the page.
            x if kinora_downloads::quick::handles(x) => {
                if !kinora_downloads::quick::silent_ok() {
                    tools::downloads::open_request(cx, &kinora_downloads::quick::to_foreground(x));
                } else if let Err(e) = kinora_downloads::quick::start_route(x) {
                    log::warn!("downloads: {e}");
                }
            }
            x if x.starts_with(kinora_downloads::FILE_PREFIX) || x.starts_with(kinora_downloads::VIDEO_PREFIX) => tools::downloads::open_request(cx, x),
            x if x.starts_with(kinora_listen::PREFIX) => {
                kinora_listen::handle_request(x);
            }
            x if x.starts_with("captions:") => editor::open_with_captions(std::path::PathBuf::from(&x["captions:".len()..]), cx),
            _ => hub::open(cx, Some(&id)),
        },
        UiCmd::Recorder { audio } => launcher::open_recorder(cx, audio),
        UiCmd::Notify { title, text, important } => {
            #[cfg(target_os = "macos")]
            if mac::notch_toast(&title, &text, important) {
                return;
            }
            toast::show(cx, title, text, important)
        }
        UiCmd::OpenPath(p) => {
            if !open_project(&p, cx) {
                hub::open(cx, None);
            }
        }
        UiCmd::Setting(key) => on_setting(&key, cx),
        UiCmd::HotkeyCaptured(c) => settings_ui::hotkey_captured(cx, c),
        UiCmd::ExportSettings => settings_ui::export_settings(cx),
        UiCmd::ImportSettings => settings_ui::import_settings(cx),
        UiCmd::RestartElevated(_) => {}
        UiCmd::Quit => quit_app(cx),
    }
}

fn on_setting(key: &str, cx: &mut App) {
    match key {
        #[cfg(windows)]
        "general.startup" => instance::set_autostart(store::get_bool(key, false) && !elevation::task_on()),
        #[cfg(windows)]
        elevation::KEY => elevation::toggled(cx),
        #[cfg(windows)]
        "general.tray" => {
            if tray_enabled() {
                tray::show("Kinora")
            } else {
                tray::hide()
            }
        }
        _ => {}
    }
    #[cfg(target_os = "macos")]
    mac::on_setting(key, cx);
    if key == "general.language" || key == store::ALL {
        // The store already reloaded i18n; redraw every window in the new language.
        cx.refresh_windows();
    }
    settings_ui::changed(cx, key);
}

/// The hub window closed: without a tray icon there is no way back, so quit (Windows; on macOS
/// the recorder, the menu bar and the Dock icon remain).
pub fn hub_closed(cx: &mut App) {
    if cfg!(windows) && !tray_enabled() {
        cx.defer(quit_app);
    }
}

/// The recorder window was sent away: quit when nothing else can bring Kinora back.
pub fn recorder_closed(cx: &mut App) {
    #[cfg(windows)]
    let hub_open = hub::is_open(cx);
    #[cfg(not(windows))]
    let hub_open = false;
    if !tray_enabled() && !hub_open {
        quit_app(cx);
    }
}

/// Stop the shell (modules restore Windows) and save settings. Idempotent.
fn shutdown_shell() {
    hotkeys::end_capture();
    #[cfg(target_os = "macos")]
    mac::shutdown();
    if let Some(h) = SHELL.lock().take() {
        h.stop();
    }
    store::save();
}

/// The update replaced Kinora's files: start the new `kinora.exe` (it waits for this one to
/// quit, keeping administrator rights when this one has them) and quit.
fn restart_after_update(cx: &mut App) {
    let exe = kinora_update::app_exe();
    let args = elevation::relaunch_args(std::process::id(), None);
    match std::process::Command::new(&exe).args(args.split_whitespace()).spawn() {
        Ok(_) => quit_app(cx),
        Err(e) => {
            log::warn!("update: could not start the new Kinora: {e}");
            services::notify_important(&kinora_shell_core::tr("Kinora is updated"), &kinora_shell_core::tr("Quit Kinora and start it again to use the new version."));
        }
    }
}

pub fn quit_app(cx: &mut App) {
    shutdown_shell();
    cx.quit();
}
