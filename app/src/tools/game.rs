//! Game Mode tool: live session (game, what was applied, stats), one switch per boost step,
//! detection lists, entrance effect, HUD options and the detected game libraries.
//! Logic lives in `kinora-game`; this view reads `kinora_game::api::status()` (polled only while
//! the view is open) and writes `game.*` settings.

use super::{Group, ToolInfo};
use crate::text_edit::{self, Buffer, KeyResult};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_game::{api, boost::AppliedInfo, lists, profiles::PriorityChoice};
use crate::rtl_text::{self, para, v};
use kinora_shell_core::{i18n, services, settings, tr, trf};
use std::time::{Duration, Instant};

pub const INFO: ToolInfo = ToolInfo { id: "game", title: "Game Mode", icon: "gamepad", group: Group::Performance };

pub fn view(window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| GameView::new(window, cx)).into()
}

// ---- small shared widgets (also used by profiles.rs) -----------------------------------------------------

/// Is the UI right-to-left?
pub(super) fn rtl() -> bool {
    i18n::rtl()
}

/// A horizontal row that mirrors in RTL.
pub(super) fn hrow() -> Div {
    div().flex().items_center().when(rtl(), |d| d.flex_row_reverse())
}

/// Card with an optional title.
pub(super) fn card(title: &str) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.))
        .p(px(SP_CARD))
        .rounded(px(R_CARD))
        .bg(rgb(PANEL))
        .border_1()
        .border_color(rgb(LINE))
        .when(!title.is_empty(), |d| d.child(label(tr(title))))
}

/// Switch row: label (+ hint) and a toggle; mirrors in RTL (shared [`label_row`]: the text wraps,
/// the toggle keeps its place).
pub(super) fn switch_row(id: impl Into<ElementId>, text: &str, hint: &str, on: bool) -> Stateful<Div> {
    let hint = if hint.is_empty() { String::new() } else { tr(hint) };
    label_row(id, tr(text), hint, toggle(on)).cursor_pointer()
}

/// Small muted text (may wrap). Pass logical text (`tr` / `trf!`).
pub(super) fn muted(text: impl Into<SharedString>) -> Div {
    div().w_full().min_w_0().text_size(px(11.5)).text_color(rgb(MUTED)).when(rtl(), |d| d.text_right()).child(para(text))
}

/// Single-line text input edited from the owner's `on_key_down` (typed characters come from the
/// keystroke), on the app-wide editing model ([`crate::text_edit`]): selection, Ctrl+A / C / X /
/// V, word moves, Backspace / Delete replacing the selection, Enter, Esc.
pub(super) struct Input {
    pub focus: FocusHandle,
    buf: Buffer,
}

pub(super) enum InputEvent {
    None,
    /// Caret / selection moved: redraw only.
    Moved,
    Changed,
    Submit,
    Cancel,
}

impl Input {
    pub fn new(cx: &mut App) -> Input {
        Input { focus: cx.focus_handle(), buf: Buffer::new(false) }
    }

    pub fn with_text(text: &str, cx: &mut App) -> Input {
        Input { focus: cx.focus_handle(), buf: text_edit::buffer(text, false) }
    }

    pub fn text(&self) -> &str {
        self.buf.text()
    }

    pub fn set_text(&mut self, text: &str) {
        self.buf.set_text(text);
    }

    pub fn clear(&mut self) {
        self.buf.set_text("");
    }

    /// The text, leaving the input empty.
    pub fn take(&mut self) -> String {
        let t = self.buf.text().to_owned();
        self.clear();
        t
    }

    pub fn key(&mut self, ev: &KeyDownEvent, cx: &mut App) -> InputEvent {
        match text_edit::apply_key(&mut self.buf, &ev.keystroke, false, true, cx) {
            KeyResult::Ignored => InputEvent::None,
            KeyResult::Handled => InputEvent::Moved,
            KeyResult::Changed => InputEvent::Changed,
            KeyResult::Submit => InputEvent::Submit,
            KeyResult::Cancel => InputEvent::Cancel,
        }
    }

    /// The input box (the owner adds `.on_key_down` and `.on_click` → focus): the shared field
    /// look — full width, placeholder hidden as soon as the box is focused.
    pub fn render(&self, id: impl Into<ElementId>, placeholder: &str, window: &Window) -> Stateful<Div> {
        let focused = self.focus.is_focused(window);
        field_shell(focused).id(id).track_focus(&self.focus).child(text_edit::line_field(&self.buf, placeholder, focused, 12.5))
    }

    /// [`Input::render`] as a search box (magnifier, same size as every other search field).
    pub fn render_search(&self, id: impl Into<ElementId>, placeholder: &str, window: &Window) -> Stateful<Div> {
        let focused = self.focus.is_focused(window);
        text_edit::search_line(&self.buf, placeholder, focused).id(id).track_focus(&self.focus)
    }
}

pub(super) fn fmt_duration(secs: f64) -> String {
    let mins = (secs / 60.0) as i32;
    if mins >= 60 {
        trf!("%dh %dm played", mins / 60, mins % 60)
    } else {
        trf!("%d min played", mins.max(if secs > 0.0 { 1 } else { 0 }))
    }
}

pub(super) fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// Lines describing what a session / profile changed.
pub(super) fn applied_lines(a: &AppliedInfo) -> Vec<String> {
    let mut v = Vec::new();
    if !a.power.is_empty() {
        v.push(format!("{}: {}", tr("Power plan"), tr(&a.power)));
    }
    match a.priority {
        PriorityChoice::AboveNormal => v.push(tr("Priority raised to above normal")),
        PriorityChoice::BelowNormal => v.push(tr("Priority lowered to below normal")),
        PriorityChoice::Keep => {}
    }
    if a.dnd {
        v.push(tr("Do Not Disturb on"));
    }
    if a.notch_hidden {
        v.push(tr("Notch hidden"));
    }
    if a.timer {
        v.push(tr("Timer resolution 1 ms"));
    }
    if !a.closed.is_empty() {
        let names: Vec<String> = a.closed.iter().map(|p| lists::exe_name(p)).collect();
        v.push(format!("{}: {}", tr("Closed"), names.join(", ")));
    }
    if a.freed > 0 {
        v.push(trf!("Freed %ls", lists::fmt_mb(a.freed)));
    }
    v
}

// ---- the view ------------------------------------------------------------------------------------------------

const LISTS: [(&str, &str, &str); 3] = [
    ("game.list", "Extra games", "Exe name or folder, for example game.exe or D:\\Games\\Foo"),
    ("game.exclude", "Never treat as games", "Exe name or folder"),
    ("game.closeList", "Apps to close", "Exe name, for example OneDrive.exe"),
];

pub struct GameView {
    status: api::Status,
    snap: Instant,
    ver: u64,
    libs: Vec<(&'static str, String)>,
    inputs: Vec<Input>,
    hex: Input,
}

impl GameView {
    fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let inputs = (0..LISTS.len()).map(|_| Input::new(cx)).collect();
        let hex = Input::with_text(&settings::get_str("game.introHex", "#7C5CFF"), cx);
        let me = GameView { status: api::status(), snap: Instant::now(), ver: api::version(), libs: api::libraries(), inputs, hex };
        let rx = settings::subscribe();
        // Poll only while the view exists: status version, settings changes, the session clock.
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            let mut changed = false;
            while let Ok(k) = rx.try_recv() {
                changed |= k.starts_with("game.") || k == settings::ALL || k == "general.language";
            }
            let r = this.update(cx, |v, cx| {
                let ver = api::version();
                if ver != v.ver {
                    v.ver = ver;
                    v.status = api::status();
                    v.snap = Instant::now();
                    v.libs = api::libraries();
                    changed = true;
                }
                if changed || v.status.game.is_some() {
                    cx.notify();
                }
            });
            if r.is_err() {
                break;
            }
        })
        .detach();
        me
    }

    fn flip(key: &str, def: bool) {
        settings::set_bool(key, !settings::get_bool(key, def));
    }

    fn add_entry(&mut self, i: usize, value: &str) {
        let v = value.trim().trim_matches('"').to_owned();
        if v.is_empty() {
            return;
        }
        let key = LISTS[i].0;
        let mut l = settings::get_list(key);
        if !l.iter().any(|e| e.eq_ignore_ascii_case(&v)) {
            l.push(v);
            settings::set_list(key, &l);
        }
    }

    fn browse(&mut self, i: usize, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: i != 2, multiple: false, prompt: Some(tr("Choose an app").into()) });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(p) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |v, cx| {
                let s = p.to_string_lossy().to_string();
                // The close list matches exe names only.
                let s = if i == 2 { lists::exe_name(&s) } else { s };
                v.add_entry(i, &s);
                cx.notify();
            });
        })
        .detach();
    }

    // ---- sections ----

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let on = settings::get_bool("game.enabled", true);
        let state = if self.status.game.is_some() {
            ("Playing", OK)
        } else if on {
            ("Waiting for a game", MUTED)
        } else {
            ("Off", FAINT)
        };
        hrow()
            .gap(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .when(rtl(), |d| d.items_end())
                    .child(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(rtl_text::t("Game Mode")))
                    .child(muted(tr("Boost the PC and show an entrance animation when a game starts"))),
            )
            .child(div().flex_none().px(px(10.)).py(px(4.)).rounded_full().bg(rgb(RAISE)).text_size(px(11.5)).text_color(rgb(state.1)).child(rtl_text::t(state.0)))
            .child(div().id("gm-on").flex_none().cursor_pointer().child(toggle(on)).on_click(cx.listener(|_, _, _, cx| {
                Self::flip("game.enabled", true);
                cx.notify();
            })))
    }

    fn session(&self) -> impl IntoElement {
        let st = &self.status;
        let mut c = card("Now");
        match &st.game {
            Some(g) => {
                let secs = g.secs + self.snap.elapsed().as_secs_f64();
                c = c
                    .child(
                        hrow()
                            .gap(px(10.))
                            .child(div().size(px(36.)).rounded(px(10.)).bg(rgb(0x123b2f)).flex().items_center().justify_center().child(icon("sparkle", 18., OK)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .when(rtl(), |d| d.items_end())
                                    .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(v(g.name.clone())))
                                    .child(muted(format!("{} · {}", tr(g.why), lists::exe_name(&g.exe)))),
                            )
                            .child(tabular(div()).flex_none().whitespace_nowrap().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(clock(secs))),
                    )
                    .children(
                        applied_lines(&st.game_applied)
                            .into_iter()
                            .map(|l| hrow().gap(px(6.)).child(icon("check", 12., OK)).child(div().text_size(px(12.5)).text_color(rgb(FG)).child(v(l)))),
                    )
                    .child(
                        hrow()
                            .gap(px(8.))
                            .pt(px(4.))
                            .child(button("gm-end", tr("End session")).child(icon("stop", 12., FG)).on_click(|_, _, _| api::end_session()))
                            .child(
                                button("gm-hud", tr(if st.hud { "Hide overlay" } else { "Show overlay" }))
                                    .child(icon(if st.hud { "eye-off" } else { "monitor" }, 12., FG))
                                    .on_click(|_, _, _| api::toggle_hud()),
                            ),
                    );
            }
            None => {
                let hk = settings::get_str("game.hotkey", "Ctrl+Alt+G");
                c = c
                    .child(div().text_size(px(13.)).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(rtl_text::t("No game is running")))
                    .child(muted(trf!("Start a game, or press %ls in any app to boost it", hk)))
                    .child(
                        hrow().pt(px(4.)).child(
                            button("gm-hud", tr(if st.hud { "Hide overlay" } else { "Show overlay" }))
                                .child(icon("monitor", 12., FG))
                                .on_click(|_, _, _| api::toggle_hud()),
                        ),
                    );
            }
        }
        if let Some(p) = &st.profile {
            c = c.child(muted(trf!("App profile in effect: %ls", p.name)));
        }
        c
    }

    fn stats(&self) -> impl IntoElement {
        let st = &self.status;
        let mut c = card("Sessions");
        match &st.last {
            Some(l) => {
                let mut parts = vec![fmt_duration(l.secs)];
                if let Some(f) = l.avg_fps {
                    parts.push(trf!("avg %.0f FPS", f));
                }
                if l.freed > 0 {
                    parts.push(trf!("%ls freed", lists::fmt_mb(l.freed)));
                }
                c = c
                    .child(
                        hrow()
                            .gap(px(6.))
                            .child(div().text_size(px(13.)).text_color(rgb(FG)).child(rtl_text::t("Last game:")))
                            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(v(l.name.clone()))),
                    )
                    .child(muted(parts.join(" · ")));
            }
            None => c = c.child(muted(tr("No sessions yet"))),
        }
        if st.sessions > 0 {
            c = c.child(muted(trf!("%d sessions since Kinora started, %ls", st.sessions, fmt_duration(st.played_secs))));
        }
        if !st.power_plan.is_empty() {
            c = c.child(muted(format!("{}: {}", tr("Current power plan"), st.power_plan)));
        }
        c
    }

    fn boost(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let items: [(&'static str, &'static str, &'static str, bool); 7] = [
            ("game.highPriority", "Raise game priority (above normal)", "Launchers and anti-cheat are never touched", true),
            ("game.powerPlan", "High performance power plan", "Ultimate or High performance plan, or the Best performance power mode; restored afterwards", true),
            ("game.dnd", "Do Not Disturb while playing", "", true),
            ("game.hideShell", "Hide the notch while playing", "", true),
            ("game.timer", "Higher timer resolution", "", true),
            ("game.closeApps", "Close selected apps while playing", "", false),
            ("game.reopenApps", "Reopen them after the game", "", true),
        ];
        let closing = settings::get_bool("game.closeApps", false);
        let mut c = card("Boost");
        for (i, (key, text, hint, def)) in items.into_iter().enumerate() {
            if key == "game.reopenApps" && !closing {
                continue;
            }
            c = c.child(switch_row(("gm-boost", i), text, hint, settings::get_bool(key, def)).on_click(cx.listener(move |_, _, _, cx| {
                Self::flip(key, def);
                cx.notify();
            })));
            if key == "game.closeApps" && closing {
                c = c.child(self.list_editor(2, window, cx));
            }
        }
        let admin = self.status.elevated;
        c.child(div().h(px(1.)).bg(rgb(LINE)).my(px(4.)))
            .child(label(tr("Memory (off by default)")))
            .child(
                switch_row(
                    "gm-trim",
                    "Free RAM from background apps",
                    "Only apps with no visible window, slowly in the background. The game, anti-cheat, launchers, Windows shell, audio and voice chat are never touched",
                    settings::get_bool("game.trimRam", false),
                )
                .on_click(cx.listener(|_, _, _, cx| {
                    Self::flip("game.trimRam", false);
                    cx.notify();
                })),
            )
            .child(
                switch_row("gm-purge", "Clear the standby memory list", "Only when Kinora runs as administrator", settings::get_bool("game.purgeStandby", false))
                    .when(!admin, |d| d.opacity(0.6))
                    .on_click(cx.listener(|_, _, _, cx| {
                        Self::flip("game.purgeStandby", false);
                        cx.notify();
                    })),
            )
    }

    fn list_editor(&self, i: usize, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (key, _, placeholder) = LISTS[i];
        let entries = settings::get_list(key);
        let chips = div().flex().flex_wrap().gap(px(6.)).when(rtl(), |d| d.flex_row_reverse()).children(entries.into_iter().enumerate().map(move |(j, e)| {
            hrow()
                .gap(px(4.))
                .pl(px(9.))
                .pr(px(4.))
                .py(px(3.))
                .rounded(px(7.))
                .bg(rgb(RAISE))
                .text_size(px(12.))
                .text_color(rgb(FG))
                .child(v(e.clone()))
                .child(
                    div()
                        .id(SharedString::from(format!("{key}-x-{j}")))
                        .cursor_pointer()
                        .rounded(px(5.))
                        .hover(|s| s.bg(rgb(RAISE2)))
                        .child(icon("x", 11., MUTED))
                        .on_click(move |_, _, _| {
                            let l: Vec<String> = settings::get_list(key).into_iter().filter(|x| x != &e).collect();
                            settings::set_list(key, &l);
                        }),
                )
        }));
        let input = self.inputs[i]
            .render(SharedString::from(format!("{key}-in")), placeholder, window)
            .on_click(cx.listener(move |v, _, window, _| window.focus(&v.inputs[i].focus)))
            .on_key_down(cx.listener(move |v, ev: &KeyDownEvent, _, cx| {
                match v.inputs[i].key(ev, cx) {
                    InputEvent::Submit => {
                        let t = v.inputs[i].take();
                        v.add_entry(i, &t);
                    }
                    InputEvent::Cancel => v.inputs[i].clear(),
                    InputEvent::Changed | InputEvent::Moved | InputEvent::None => {}
                }
                cx.stop_propagation();
                cx.notify();
            }));
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(chips)
            .child(
                hrow()
                    .gap(px(6.))
                    .child(input)
                    .child(icon_button(SharedString::from(format!("{key}-add")), "plus", 13.).on_click(cx.listener(move |v, _, _, cx| {
                        let t = v.inputs[i].take();
                        v.add_entry(i, &t);
                        cx.notify();
                    })))
                    .child(icon_button(SharedString::from(format!("{key}-browse")), "folder", 13.).on_click(cx.listener(move |v, _, _, cx| v.browse(i, cx)))),
            )
    }

    fn detection(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        card("Detection")
            .child(
                switch_row("gm-auto", "Detect games automatically", "Steam, Epic, Xbox / Game Pass, GOG, Ubisoft and EA libraries", settings::get_bool("game.autoDetect", true))
                    .on_click(cx.listener(|_, _, _, cx| {
                        Self::flip("game.autoDetect", true);
                        cx.notify();
                    })),
            )
            .child(
                switch_row(
                    "gm-fs",
                    "Treat other full-screen apps as games",
                    "Browsers, video players and File Explorer are never treated as games",
                    settings::get_bool("game.detectFullscreen", true),
                )
                .on_click(cx.listener(|_, _, _, cx| {
                    Self::flip("game.detectFullscreen", true);
                    cx.notify();
                })),
            )
            .child(label(tr(LISTS[0].1)).pt(px(6.)))
            .child(self.list_editor(0, window, cx))
            .child(label(tr(LISTS[1].1)).pt(px(6.)))
            .child(self.list_editor(1, window, cx))
    }

    fn chips_for(&self, prefix: &'static str, key: &'static str, choices: &[&'static str], def: i32, cx: &mut Context<Self>) -> Div {
        let cur = settings::get_int(key, def);
        hrow().gap(px(6.)).flex_wrap().children(choices.iter().enumerate().map(|(i, c)| {
            chip((prefix, i), tr(c), cur == i as i32).on_click(cx.listener(move |_, _, _, cx| {
                settings::set_int(key, i as i32);
                cx.notify();
            }))
        }))
    }

    fn intro(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let custom = settings::get_int("game.introColor", 0) == 2;
        let hex_box = self
            .hex
            .render("gm-hex", "Hex colour, for example #FF3366", window)
            .on_click(cx.listener(|v, _, window, _| window.focus(&v.hex.focus)))
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, _, cx| {
                match v.hex.key(ev, cx) {
                    InputEvent::Submit | InputEvent::Changed => {
                        let t = v.hex.text().trim().to_owned();
                        let h = t.trim_start_matches('#');
                        if h.len() == 6 && u32::from_str_radix(h, 16).is_ok() {
                            settings::set_str("game.introHex", &t);
                        }
                    }
                    InputEvent::Cancel => v.hex.set_text(&settings::get_str("game.introHex", "#7C5CFF")),
                    InputEvent::Moved | InputEvent::None => {}
                }
                cx.stop_propagation();
                cx.notify();
            }));
        card("Entrance animation")
            .child(muted(tr("Shown for about a second, only on screens the game does not cover")))
            .child(label(tr("Style")).pt(px(4.)))
            .child(self.chips_for("gm-style", "game.introStyle", &["Sweep", "Pulse", "Off"], 0, cx))
            .child(label(tr("Colour")).pt(px(4.)))
            .child(self.chips_for("gm-color", "game.introColor", &["Accent", "Rainbow", "Custom"], 0, cx))
            .when(custom, |d| d.child(hrow().gap(px(8.)).child(hex_box)))
    }

    fn overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let admin = self.status.elevated;
        let ohk = settings::get_str("game.overlayHotkey", "Ctrl+Shift+O");
        let ghk = settings::get_str("game.hotkey", "Ctrl+Alt+G");
        let opacity = settings::get_num("game.overlayOpacity", 0.9);
        let ops = [0.4, 0.6, 0.8, 0.9, 1.0];
        card("Overlay")
            .child(
                switch_row("gm-oauto", "Show the overlay when a game starts", "", settings::get_bool("game.overlayAuto", false)).on_click(cx.listener(|_, _, _, cx| {
                    Self::flip("game.overlayAuto", false);
                    cx.notify();
                })),
            )
            .child(
                switch_row("gm-fps", "Measure FPS", if admin { "" } else { "Needs Kinora to run as administrator (DirectX games)" }, settings::get_bool("game.fps", true))
                    .on_click(cx.listener(|_, _, _, cx| {
                        Self::flip("game.fps", true);
                        cx.notify();
                    })),
            )
            // One UAC prompt; this Kinora quits only once the elevated one started.
            .when(!admin, |d| {
                d.child(
                    hrow().gap(px(8.)).child(
                        button("gm-elevate", tr("Restart as administrator"))
                            .on_click(|_, _, cx| crate::elevation::restart_elevated(Some("game"), cx)),
                    ),
                )
            })
            .child(label(tr("Corner")).pt(px(4.)))
            .child(self.chips_for("gm-corner", "game.overlayCorner", &["Top left", "Top right", "Bottom left", "Bottom right"], 0, cx))
            .child(label(tr("Layout")).pt(px(4.)))
            .child(self.chips_for("gm-layout", "game.overlayLayout", &["Compact", "Detailed"], 1, cx))
            .child(label(tr("Opacity")).pt(px(4.)))
            .child(hrow().gap(px(6.)).flex_wrap().children(ops.iter().enumerate().map(|(i, o)| {
                let o = *o;
                chip(("gm-op", i), format!("{:.0}%", o * 100.0), (opacity - o).abs() < 0.026).on_click(cx.listener(move |_, _, _, cx| {
                    settings::set_num("game.overlayOpacity", o);
                    cx.notify();
                }))
            })))
            .child(muted(tr("Overlays can't draw over exclusive full-screen games. Choose Borderless or Windowed full screen in the game's display settings.")))
            .child(div().h(px(1.)).bg(rgb(LINE)).my(px(4.)))
            .child(
                hrow()
                    .gap(px(8.))
                    .child(icon("keyboard", 14., MUTED))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(12.5))
                            .text_color(rgb(FG))
                            .when(rtl(), |d| d.text_right())
                            .min_w_0()
                            .child(para(format!("{}: {ghk}   ·   {}: {ohk}", tr("Turn Game Mode on / off"), tr("Show / hide overlay")))),
                    )
                    .child(button("gm-keys", tr("Change")).on_click(|_, _, _| services::open_settings("Game Mode"))),
            )
    }

    fn libraries(&self) -> impl IntoElement {
        let mut c = card("Detected game libraries");
        if self.libs.is_empty() {
            c = c.child(muted(tr("No game libraries found")));
        }
        c = c.children(self.libs.iter().map(|(kind, path)| {
            hrow()
                .gap(px(8.))
                .py(px(2.))
                .child(div().w(px(110.)).flex_none().text_size(px(12.)).text_color(rgb(MUTED)).when(rtl(), |d| d.text_right()).child(rtl_text::t(kind)))
                .child(div().flex_1().min_w_0().text_size(px(12.)).text_color(rgb(FG)).overflow_hidden().whitespace_nowrap().child(v(path.clone())))
        }));
        c.child(hrow().pt(px(4.)).child(button("gm-libs", tr("Scan again")).child(icon("refresh", 12., FG)).on_click(|_, _, _| api::refresh_libraries())))
    }
}

impl Render for GameView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().bg(rgb(BG)).font_family(ui_font()).child(
            div()
                .id("game-scroll")
                .size_full()
                .overflow_y_scroll()
                .p(px(SP_PAGE))
                .flex()
                .flex_col()
                .gap(px(SP_GAP))
                .child(self.header(cx))
                .child(self.session())
                .child(self.stats())
                .child(self.boost(window, cx))
                .child(self.detection(window, cx))
                .child(self.intro(window, cx))
                .child(self.overlay(cx))
                .child(self.libraries()),
        )
    }
}
