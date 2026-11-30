//! Built-in starting points: Development, Clinic, Gaming, Study. A template names apps by hints
//! (exe names, AUMID fragments, Start-menu names); [`instantiate`] resolves them against what is
//! installed and lays the windows out for one or two monitors.

use crate::model::{Item, Kind, MonitorSig, NRect, WinState, Workspace};

/// What a template slot opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// The default web browser.
    Browser,
    /// The first installed app matching the hints.
    App {
        /// Exe file names, in preference order.
        exes: &'static [&'static str],
        /// AUMID fragments.
        aumids: &'static [&'static str],
        /// Start-menu names.
        names: &'static [&'static str],
    },
    /// A known folder in File Explorer (`"Documents"`, `"Pictures"`, `"Downloads"`).
    Folder(&'static str),
}

/// One slot of a template.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    /// English label (shown when the app is missing).
    pub label: &'static str,
    /// What it opens.
    pub target: Target,
    /// Layout with two (or more) monitors: monitor (0 = primary, 1 = second), rect, state.
    pub two: (usize, NRect, WinState),
    /// Layout with a single monitor.
    pub one: (NRect, WinState),
    /// Focus it at the end.
    pub focus: bool,
}

/// A template.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Template {
    /// Stable key.
    pub key: &'static str,
    /// English name (becomes the workspace name, translated).
    pub name: &'static str,
    /// English one-line description.
    pub description: &'static str,
    /// Slots in launch order.
    pub slots: &'static [Slot],
}

/// An app / folder a slot resolved to.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Resolved {
    /// Display name.
    pub name: String,
    /// Item kind.
    pub kind: Kind,
    /// App id.
    pub app_id: String,
    /// Exe path ("" for Store apps).
    pub exe: String,
    /// Folder path for [`Kind::Folder`].
    pub target: String,
}

const FULL: NRect = NRect::new(0.0, 0.0, 1.0, 1.0);
const N: WinState = WinState::Normal;
const MAX: WinState = WinState::Maximized;

const CODE: Target = Target::App {
    exes: &["code.exe", "cursor.exe", "code - insiders.exe", "windsurf.exe", "vscodium.exe"],
    aumids: &["Microsoft.VisualStudioCode"],
    names: &["Visual Studio Code", "Cursor", "Windsurf"],
};
const TERMINAL: Target = Target::App { exes: &["wt.exe"], aumids: &["Microsoft.WindowsTerminal"], names: &["Terminal", "Windows Terminal", "Windows PowerShell"] };
const WHATSAPP: Target = Target::App { exes: &["whatsapp.exe"], aumids: &["WhatsAppDesktop", "WhatsApp"], names: &["WhatsApp"] };
const DISCORD: Target = Target::App { exes: &["discord.exe"], aumids: &["Discord"], names: &["Discord"] };
const LAUNCHER: Target = Target::App {
    exes: &["steam.exe", "riotclientservices.exe", "epicgameslauncher.exe", "battle.net launcher.exe", "battle.net.exe", "eadesktop.exe", "upc.exe"],
    aumids: &["Microsoft.GamingApp"],
    names: &["Steam", "Riot Client", "Epic Games Launcher", "Battle.net", "EA", "Ubisoft Connect", "Xbox"],
};
const NOTES: Target = Target::App {
    exes: &["obsidian.exe", "notion.exe", "onenote.exe"],
    aumids: &["Microsoft.Office.OneNote", "Microsoft.WindowsNotepad"],
    names: &["Obsidian", "Notion", "OneNote", "Notepad"],
};

/// The built-in templates.
pub const TEMPLATES: &[Template] = &[
    Template {
        key: "dev",
        name: "Development",
        description: "VS Code, a browser and a terminal across two monitors",
        slots: &[
            Slot { label: "VS Code", target: CODE, two: (0, FULL, MAX), one: (NRect::new(0.0, 0.0, 0.6, 1.0), N), focus: true },
            Slot { label: "Browser", target: Target::Browser, two: (1, NRect::new(0.0, 0.0, 1.0, 0.62), N), one: (NRect::new(0.6, 0.0, 0.4, 0.6), N), focus: false },
            Slot { label: "Terminal", target: TERMINAL, two: (1, NRect::new(0.0, 0.62, 1.0, 0.38), N), one: (NRect::new(0.6, 0.6, 0.4, 0.4), N), focus: false },
        ],
    },
    Template {
        key: "clinic",
        name: "Clinic",
        description: "The clinic system in the browser, patient photos and WhatsApp",
        slots: &[
            Slot { label: "Browser", target: Target::Browser, two: (0, FULL, MAX), one: (NRect::new(0.0, 0.0, 0.62, 1.0), N), focus: true },
            Slot { label: "Pictures", target: Target::Folder("Pictures"), two: (1, NRect::new(0.0, 0.0, 0.5, 1.0), N), one: (NRect::new(0.62, 0.0, 0.38, 0.5), N), focus: false },
            Slot { label: "WhatsApp", target: WHATSAPP, two: (1, NRect::new(0.5, 0.0, 0.5, 1.0), N), one: (NRect::new(0.62, 0.5, 0.38, 0.5), N), focus: false },
        ],
    },
    Template {
        key: "gaming",
        name: "Gaming",
        description: "Discord on the second monitor and your game launcher",
        slots: &[
            Slot { label: "Discord", target: DISCORD, two: (1, FULL, MAX), one: (NRect::new(0.65, 0.0, 0.35, 1.0), N), focus: false },
            Slot { label: "Game launcher", target: LAUNCHER, two: (0, NRect::new(0.15, 0.1, 0.7, 0.8), N), one: (NRect::new(0.0, 0.05, 0.63, 0.9), N), focus: true },
        ],
    },
    Template {
        key: "study",
        name: "Study",
        description: "Browser and notes side by side, your documents on the second monitor",
        slots: &[
            Slot { label: "Browser", target: Target::Browser, two: (0, NRect::new(0.0, 0.0, 0.5, 1.0), N), one: (NRect::new(0.0, 0.0, 0.5, 1.0), N), focus: false },
            Slot { label: "Notes", target: NOTES, two: (0, NRect::new(0.5, 0.0, 0.5, 1.0), N), one: (NRect::new(0.5, 0.0, 0.5, 1.0), N), focus: true },
            Slot {
                label: "Documents",
                target: Target::Folder("Documents"),
                two: (1, FULL, MAX),
                one: (NRect::new(0.15, 0.15, 0.7, 0.7), WinState::Minimized),
                focus: false,
            },
        ],
    },
];

/// Template by key.
pub fn find(key: &str) -> Option<&'static Template> {
    TEMPLATES.iter().find(|t| t.key == key)
}

/// Build a workspace from a template for the `current` monitors (primary first). `resolve`
/// finds each slot's app; returns the workspace (id 0, unsaved) and the labels of slots
/// nothing was found for.
pub fn instantiate(t: &Template, name: &str, current: &[MonitorSig], resolve: &dyn Fn(&Target) -> Option<Resolved>) -> (Workspace, Vec<&'static str>) {
    let mut ws = Workspace { name: name.to_owned(), monitors: current.to_vec(), template: t.key.to_owned(), ..Workspace::default() };
    let two = current.len() >= 2;
    let mut missing = Vec::new();
    for s in t.slots {
        let Some(r) = resolve(&s.target) else {
            missing.push(s.label);
            continue;
        };
        let (monitor, rect, state) = if two { (s.two.0.min(current.len() - 1), s.two.1, s.two.2) } else { (0, s.one.0, s.one.1) };
        let pattern = if r.kind == Kind::Folder { format!("{}*", r.name) } else { String::new() };
        let id = ws.add(Item {
            kind: r.kind,
            name: r.name,
            app_id: r.app_id,
            exe: r.exe,
            target: r.target.clone(),
            title_pattern: pattern,
            monitor,
            rect,
            state,
            ..Item::default()
        });
        if s.focus {
            ws.focus = Some(id);
        }
    }
    (ws, missing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::IRect;

    fn mon(l: i32, primary: bool) -> MonitorSig {
        MonitorSig { rect: IRect::new(l, 0, l + 1920, 1080), work: IRect::new(l, 0, l + 1920, 1040), primary, scale: 1.0, ..MonitorSig::default() }
    }

    fn all(t: &Target) -> Option<Resolved> {
        Some(match t {
            Target::Browser => Resolved { name: "Edge".into(), app_id: r"c:\edge\msedge.exe".into(), exe: r"C:\Edge\msedge.exe".into(), ..Resolved::default() },
            Target::Folder(f) => Resolved { name: (*f).into(), kind: Kind::Folder, app_id: "Microsoft.Windows.Explorer".into(), target: format!(r"C:\Users\s\{f}"), ..Resolved::default() },
            Target::App { names, .. } => Resolved { name: names[0].into(), app_id: format!("app.{}", names[0]), ..Resolved::default() },
        })
    }

    #[test]
    fn every_template_builds_on_one_and_two_monitors() {
        for t in TEMPLATES {
            for mons in [vec![mon(0, true)], vec![mon(0, true), mon(1920, false)]] {
                let (ws, missing) = instantiate(t, t.name, &mons, &all);
                assert!(missing.is_empty());
                assert_eq!(ws.items.len(), t.slots.len());
                assert!(ws.focus.is_some(), "{} focuses something", t.key);
                assert!(ws.items.iter().all(|i| i.monitor < mons.len()));
                assert!(ws.items.iter().all(|i| i.rect.x >= 0.0 && i.rect.x + i.rect.w <= 1.0 + 1e-9 && i.rect.y + i.rect.h <= 1.0 + 1e-9));
            }
        }
    }

    #[test]
    fn development_spreads_over_two_monitors_and_skips_missing_apps() {
        let t = find("dev").unwrap();
        let two = vec![mon(0, true), mon(1920, false)];
        let (ws, _) = instantiate(t, "Development", &two, &all);
        assert_eq!(ws.items.iter().map(|i| i.monitor).collect::<Vec<_>>(), vec![0, 1, 1]);
        assert_eq!(ws.items[0].state, WinState::Maximized);
        let no_terminal = |x: &Target| if *x == TERMINAL { None } else { all(x) };
        let (ws, missing) = instantiate(t, "Development", &two, &no_terminal);
        assert_eq!(ws.items.len(), 2);
        assert_eq!(missing, vec!["Terminal"]);
    }

    #[test]
    fn gaming_puts_discord_on_the_second_monitor() {
        let t = find("gaming").unwrap();
        let (ws, _) = instantiate(t, "Gaming", &[mon(0, true), mon(-1920, false)], &all);
        assert_eq!(ws.items[0].name, "Discord");
        assert_eq!(ws.items[0].monitor, 1);
        assert_eq!(ws.items[0].state, WinState::Maximized);
    }

    #[test]
    fn folders_get_a_title_pattern() {
        let (ws, _) = instantiate(find("study").unwrap(), "Study", &[mon(0, true)], &all);
        let f = ws.items.iter().find(|i| i.kind == Kind::Folder).unwrap();
        assert_eq!(f.title_pattern, "Documents*");
        assert!(f.strict());
    }
}
