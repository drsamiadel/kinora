//! # kinora-workspaces
//!
//! Workspaces: save the apps you use together with their window positions on every monitor,
//! and bring them back with one click, a shortcut, the tray menu or at startup.
//!
//! | Module | What |
//! |---|---|
//! | [`model`] | `workspaces.json` data: workspaces, items, monitor signatures, normalised rects |
//! | [`geom`] | screen px ⇄ fractions of a work area, keeping windows on screen, presets |
//! | [`monitors`] | remapping saved monitors onto today's (device path → name → place → primary → order → nearest) |
//! | [`matching`] | which open window is which item (app id / exe, title patterns, strict items) |
//! | [`cmdline`] | command-line split / quote, launch arguments worth keeping, `file:` URIs |
//! | [`templates`] | built-in Development, Clinic, Gaming, Study |
//! | [`sys`] | Win32: windows, frames, DPI-aware placement, command lines, Explorer / editor folders |
//! | [`capture`] | "Save current layout as…" |
//! | [`restore`] | the restore worker, progress, close-other-apps confirmation |
//! | [`store`] | `workspaces.json` load / save / export / import |
//! | [`api`] | what the view calls |
//! | [`module`] | shell module: Settings page, shortcuts, tray entries, restore at startup |
//!
//! Nothing moves on screen except from a user action (restore click, shortcut, tray item, or the
//! startup restore the user chose). Windows of elevated apps are never touched; other apps are
//! only closed (`WM_CLOSE`) when the user ticked them and confirmed.
#![cfg(windows)]
#![warn(missing_docs)]

pub mod api;
pub mod capture;
pub mod cmdline;
pub mod geom;
pub mod matching;
pub mod model;
pub mod module;
pub mod monitors;
pub mod restore;
pub mod store;
pub mod sys;
pub mod templates;

use kinora_shell_core::Module;

/// Shell-thread modules of this crate, started by the app inside `runtime::spawn_with`.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(module::WorkspacesModule::default())]
}

#[cfg(test)]
mod tests {
    use crate::model::*;

    fn sample() -> Store {
        let mut ws = Workspace {
            id: 3,
            name: "تطوير".into(),
            monitors: vec![MonitorSig {
                device: r"\\.\DISPLAY1".into(),
                device_id: r"\\?\DISPLAY#GSM5B7F#5&1".into(),
                name: "LG".into(),
                rect: IRect::new(0, 0, 2560, 1440),
                work: IRect::new(0, 0, 2560, 1392),
                scale: 1.25,
                primary: true,
            }],
            close_others: true,
            close_apps: vec!["spotify.exe".into()],
            template: "dev".into(),
            created: 1_790_000_000,
            ..Workspace::default()
        };
        let a = ws.add(Item {
            kind: Kind::Project,
            name: "kinora".into(),
            app_id: r"c:\code\code.exe".into(),
            exe: r"C:\Code\Code.exe".into(),
            target: r"I:\kinora".into(),
            title_pattern: "*kinora - Visual Studio Code".into(),
            rect: NRect::new(0.0, 0.0, 0.5, 1.0),
            state: WinState::Maximized,
            desktop: "{5A1D}".into(),
            delay_ms: 1500,
            ..Item::default()
        });
        ws.add(Item { kind: Kind::Url, name: "clinic".into(), target: "https://example.com/?a=1&b=ü".into(), launch: false, enabled: false, ..Item::default() });
        ws.focus = Some(a);
        Store { version: VERSION, workspaces: vec![ws] }
    }

    #[test]
    fn store_json_round_trip() {
        let s = sample();
        let back = Store::from_json(&s.to_json()).unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn tolerant_of_missing_and_unknown_fields() {
        let s = Store::from_json(r#"{"workspaces":[{"id":1,"name":"x","items":[{"id":1,"name":"a","future":true}]}],"extra":1}"#).unwrap();
        let it = &s.workspaces[0].items[0];
        assert!(it.enabled && it.launch && it.place);
        assert_eq!(it.state, WinState::Normal);
        assert_eq!(s.version, VERSION);
        assert!(Store::from_json("not json").is_err());
    }

    #[test]
    fn export_import_round_trip() {
        let ws = sample().workspaces.remove(0);
        let text = export_json(&ws);
        assert!(text.contains(EXPORT_KIND));
        assert_eq!(import_json(&text).unwrap(), ws);
        // A whole workspaces.json with one workspace, or a bare workspace, also imports.
        assert_eq!(import_json(&sample().to_json()).unwrap(), ws);
        assert_eq!(import_json(&serde_json::to_string(&ws).unwrap()).unwrap(), ws);
        assert!(import_json(r#"{"hello":1}"#).is_err());
    }

    #[test]
    fn ids() {
        let mut s = sample();
        assert_eq!(s.next_id(), 4);
        let ws = &mut s.workspaces[0];
        assert_eq!(ws.next_item_id(), 3);
        assert_eq!(ws.enabled().count(), 1);
        assert!(s.get(3).is_some() && s.get(9).is_none());
    }
}
