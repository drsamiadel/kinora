//! Shell-thread module: the "Workspaces" Settings page (with one shortcut row per workspace),
//! the workspace shortcuts, the tray entries, and the restore when Kinora starts with Windows.
//!
//! Settings keys: `workspaces.toast` (true), `workspaces.timeout` (25 s), `workspaces.tray`
//! (true), `workspaces.startup` ("" = none, chosen in the view), `workspaces.startupDelay`
//! (10 s), `workspaces.hotkey.<id>` (no default).

use std::cell::RefCell;

use kinora_shell_core::hotkeys::{self, HotkeyId};
use kinora_shell_core::runtime::{self, ListenerId, Module, TimerId};
use kinora_shell_core::settings::{self, button, header, hotkey, note, slider, toggle};
use kinora_shell_core::tray::{self, TrayItemId};
use kinora_shell_core::{services, trf};

use crate::api::{self, KEY_STARTUP_DELAY, KEY_TRAY, PAGE};
use crate::restore::{self, Source, GLYPH, KEY_TIMEOUT, KEY_TOAST};
use crate::store;

/// Most workspaces listed in the tray menu.
const TRAY_MAX: usize = 9;

#[derive(Default)]
struct State {
    hotkeys: Vec<HotkeyId>,
    tray: Vec<TrayItemId>,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State::default());
}

fn register_page() {
    let mut items = vec![
        header("Workspaces"),
        button("Open Workspaces", || services::open_tool("workspaces")).hint("Save the apps you use together and bring them back in place with one click"),
        toggle(KEY_TOAST, "Show a notch message when a workspace is ready", true),
        toggle(KEY_TRAY, "List workspaces in the tray menu", true),
        slider(KEY_TIMEOUT, "Wait for apps to open", 5.0, 90.0, 5.0, 25.0).unit("s").hint("How long to wait for the window of an app that was just opened"),
        header("At startup"),
        note("Choose the workspace to restore when Kinora starts with Windows in Workspaces (the star on a workspace). It needs \"Start with Windows\" in General."),
        slider(KEY_STARTUP_DELAY, "Wait after signing in", 0.0, 60.0, 5.0, 10.0).unit("s").visible_if(|| api::startup_id() != 0),
        header("Shortcuts"),
        note("Give a workspace a shortcut to restore it from anywhere."),
    ];
    for ws in store::load().workspaces {
        let (id, name) = (ws.id, ws.name.clone());
        items.push(hotkey(&api::hotkey_key(id), &ws.name, "").hint("Restores this workspace").visible_if(move || store::name_of(id).as_deref() == Some(name.as_str())));
    }
    items.push(note("Windows of apps that run as administrator cannot be moved by Kinora; they are listed after a restore. Closing other apps is off unless you turn it on for a workspace, and it always asks first."));
    settings::page(PAGE, GLYPH, 45, items);
}

fn bind_hotkeys() {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        for id in s.hotkeys.drain(..) {
            hotkeys::unbind(id);
        }
        for ws in store::load().workspaces {
            let id = ws.id;
            s.hotkeys.push(hotkeys::bind(&api::hotkey_key(id), "", move || {
                restore::restore(id, Source::Hotkey);
            }));
        }
    });
}

fn build_tray() {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        for id in s.tray.drain(..) {
            tray::remove_item(id);
        }
        if !settings::get_bool(KEY_TRAY, true) {
            return;
        }
        let list = store::load().workspaces;
        if list.is_empty() {
            return;
        }
        s.tray.push(tray::add_separator());
        for ws in list.iter().take(TRAY_MAX) {
            let id = ws.id;
            // Labels are composed here (tray translates English labels only); rebuilt when the
            // language changes.
            s.tray.push(tray::add_item(&trf!("Workspace: %ls", ws.name), move || {
                restore::restore(id, Source::Tray);
            }));
        }
        s.tray.push(tray::add_item("Workspaces…", || services::open_tool("workspaces")));
    });
}

fn rebuild() {
    register_page();
    bind_hotkeys();
    build_tray();
}

/// The module.
#[derive(Default)]
pub struct WorkspacesModule {
    listener: Option<ListenerId>,
    startup: TimerId,
}

impl Module for WorkspacesModule {
    fn id(&self) -> &'static str {
        "workspaces"
    }
    fn order(&self) -> i32 {
        180
    }
    fn start(&mut self) {
        rebuild();
        self.listener = Some(runtime::on(store::CHANGED, |_| rebuild()));
        let id = api::startup_id();
        if id != 0 && store::get(id).is_some() && std::env::args().any(|a| a == "--startup") {
            let ms = (settings::get_num(KEY_STARTUP_DELAY, 10.0).clamp(0.0, 120.0) * 1000.0) as u32;
            self.startup = runtime::after(ms.max(500), move || {
                // Never shuffle windows around a game that is already running.
                if !services::game_active() {
                    restore::restore(id, Source::Startup);
                }
            });
        }
    }
    fn stop(&mut self) {
        restore::cancel();
        runtime::cancel(self.startup);
        if let Some(l) = self.listener.take() {
            runtime::off(l);
        }
        let _ = ST.try_with(|s| {
            let mut s = s.borrow_mut();
            for id in s.hotkeys.drain(..) {
                hotkeys::unbind(id);
            }
            for id in s.tray.drain(..) {
                tray::remove_item(id);
            }
        });
    }
    fn on_setting(&mut self, key: &str) {
        if key == KEY_TRAY || key == "general.language" || key == settings::ALL {
            build_tray();
        }
    }
}
