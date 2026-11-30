//! Mic & audio: microphone status + big mute button, hotkeys, mute-indicator options, output /
//! input devices (set default, favourite pins), per-app volume.
//!
//! Logic lives in `kinora-voice`; this view polls [`kinora_voice::snapshot`] on a background task
//! only while it is on screen (it stops once it has not been rendered for a few seconds).

use super::{Group, ToolInfo};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use crate::rtl_text::{self, t, tf};
use kinora_shell_core::{i18n, services, settings, tr, trf};
use kinora_voice::{keys, Device, Flow, Session, Snapshot};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const INFO: ToolInfo = ToolInfo { id: "audio", title: "Mic & audio", icon: "mic", group: Group::Audio };

pub fn view(_window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(AudioTool::new).into()
}

const RED: u32 = 0xe5484d;
const ICON_PX: u32 = 32;
/// Refresh period while visible.
const REFRESH: Duration = Duration::from_secs(2);
/// Not rendered for this long → treat the view as hidden and stop querying Windows.
const HIDDEN_AFTER: Duration = Duration::from_millis(3500);

type BoundsStore = Rc<RefCell<HashMap<String, Bounds<Pixels>>>>;

struct AudioTool {
    snap: Snapshot,
    loaded: bool,
    icons: HashMap<String, Option<Arc<RenderImage>>>,
    icon_pending: HashSet<String>,
    bounds: BoundsStore,
    /// Session key whose volume slider is being dragged.
    drag: Option<String>,
    /// Last local change (volume, mute, default…): skip snapshots briefly so values don't jump.
    last_set: Instant,
    last_render: Instant,
    last_probe: Instant,
    last_refresh: Instant,
    refreshing: bool,
    note: Option<(String, Instant)>,
    /// Noise-cancellation section (its own entity: it repaints meters while running).
    denoise: Entity<DenoiseCard>,
}

impl AudioTool {
    fn new(cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(400)).await;
            let Ok(go) = this.update(cx, |t, cx| t.tick(cx)) else { break };
            if !go {
                continue;
            }
            let snap = cx.background_executor().spawn(async { kinora_voice::snapshot() }).await;
            if this.update(cx, |t, cx| t.apply(snap, cx)).is_err() {
                break;
            }
        })
        .detach();
        let long_ago = Instant::now() - Duration::from_secs(60);
        AudioTool {
            snap: Snapshot::default(),
            loaded: false,
            icons: HashMap::new(),
            icon_pending: HashSet::new(),
            bounds: Rc::new(RefCell::new(HashMap::new())),
            drag: None,
            last_set: long_ago,
            last_render: Instant::now(),
            last_probe: long_ago,
            last_refresh: long_ago,
            refreshing: false,
            note: None,
            denoise: cx.new(DenoiseCard::new),
        }
    }

    /// Timer tick: should a snapshot be taken now?
    fn tick(&mut self, cx: &mut Context<Self>) -> bool {
        if self.refreshing || self.drag.is_some() || self.last_set.elapsed() < Duration::from_millis(900) {
            return false;
        }
        if self.loaded && self.last_render.elapsed() > HIDDEN_AFTER {
            // Probably hidden: a cheap re-render probe every few seconds tells us when we are back.
            if self.last_probe.elapsed() > HIDDEN_AFTER {
                self.last_probe = Instant::now();
                cx.notify();
            }
            return false;
        }
        let due = !self.loaded || kinora_voice::changes() != self.snap.changes || self.last_refresh.elapsed() >= REFRESH;
        if due {
            self.refreshing = true;
        }
        due
    }

    fn apply(&mut self, snap: Snapshot, cx: &mut Context<Self>) {
        self.refreshing = false;
        self.last_refresh = Instant::now();
        self.loaded = true;
        if self.drag.is_none() && self.last_set.elapsed() >= Duration::from_millis(900) {
            self.snap = snap;
        }
        let missing: Vec<String> = self
            .snap
            .sessions
            .iter()
            .filter(|s| !s.exe.is_empty() && !self.icons.contains_key(&s.exe) && !self.icon_pending.contains(&s.exe))
            .map(|s| s.exe.clone())
            .collect();
        for exe in missing {
            self.load_icon(exe, cx);
        }
        cx.notify();
    }

    fn load_icon(&mut self, exe: String, cx: &mut Context<Self>) {
        self.icon_pending.insert(exe.clone());
        cx.spawn(async move |this, cx| {
            let path = exe.clone();
            let icon = cx.background_executor().spawn(async move { kinora_voice::app_icon(&path, ICON_PX) }).await;
            let img = icon
                .and_then(|i| image::RgbaImage::from_raw(i.width, i.height, i.bgra))
                .map(|b| Arc::new(RenderImage::new(vec![image::Frame::new(b)])));
            let _ = this.update(cx, |t, cx| {
                t.icon_pending.remove(&exe);
                t.icons.insert(exe, img);
                cx.notify();
            });
        })
        .detach();
    }

    fn touched(&mut self, cx: &mut Context<Self>) {
        self.last_set = Instant::now();
        cx.notify();
    }

    fn flash(&mut self, text: String, cx: &mut Context<Self>) {
        self.note = Some((text, Instant::now()));
        cx.notify();
    }

    // ---- actions --------------------------------------------------------------------------------

    fn toggle_mic(&mut self, cx: &mut Context<Self>) {
        kinora_voice::toggle_mute();
        if self.snap.mic.available {
            self.snap.mic.muted = !self.snap.mic.muted;
        }
        self.touched(cx);
    }

    fn set_default(&mut self, flow: Flow, id: String, cx: &mut Context<Self>) {
        kinora_voice::set_default_device(&id);
        let list = match flow {
            Flow::Output => &mut self.snap.outputs,
            Flow::Input => &mut self.snap.inputs,
        };
        for d in list.iter_mut() {
            d.default = d.id == id;
            d.comm_default = d.id == id;
        }
        self.touched(cx);
    }

    fn toggle_pin(&mut self, flow: Flow, id: String, cx: &mut Context<Self>) {
        if !kinora_voice::toggle_favourite(flow, &id) {
            self.flash(trf!("You can pin up to %d devices", kinora_voice::MAX_FAVOURITES), cx);
        } else {
            cx.notify();
        }
    }

    fn set_volume(&mut self, key: &str, v: f32, cx: &mut Context<Self>) {
        let v = v.clamp(0.0, 1.0);
        kinora_voice::set_session_volume(key, v);
        if let Some(s) = self.snap.sessions.iter_mut().find(|s| s.key == key) {
            s.volume = v;
            if v > 0.001 {
                s.muted = false;
            }
        }
        self.touched(cx);
    }

    fn toggle_session_mute(&mut self, key: &str, cx: &mut Context<Self>) {
        if let Some(s) = self.snap.sessions.iter_mut().find(|s| s.key == key) {
            s.muted = !s.muted;
            kinora_voice::set_session_muted(key, s.muted);
        }
        self.touched(cx);
    }

    fn slider_value(&self, key: &str, x: Pixels) -> Option<f32> {
        let b = *self.bounds.borrow().get(key)?;
        let f = (f32::from(x - b.origin.x) / f32::from(b.size.width).max(1.0)).clamp(0.0, 1.0);
        Some(if i18n::rtl() { 1.0 - f } else { f })
    }

    fn on_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(key) = self.drag.clone() else { return };
        if ev.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            cx.notify();
            return;
        }
        if let Some(v) = self.slider_value(&key, ev.position.x) {
            self.set_volume(&key, v, cx);
        }
    }

    // ---- pieces ---------------------------------------------------------------------------------

    fn mic_card(&self, rtl: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let m = &self.snap.mic;
        let muted = m.available && m.muted;
        let title = if !self.loaded {
            tr("Checking the microphone…")
        } else if !m.available {
            tr("No microphone found")
        } else if m.talking {
            tr("Talking (push to talk)")
        } else if muted {
            tr("Microphone is muted")
        } else {
            tr("Microphone is on")
        };
        let mute_hk = combo_text(keys::MUTE_HOTKEY, keys::DEF_MUTE_HOTKEY);
        let ptt_hk = settings::get_str(keys::PUSH_TO_TALK, "");
        let big = div()
            .id("mic-big")
            .relative()
            .flex_none()
            .size(px(88.))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .bg(rgb(if muted { RED } else { RAISE2 }))
            .hover(|s| s.opacity(0.9))
            .child(icon("mic", 36., 0xffffff))
            .when(muted, |d| {
                d.child(
                    div().absolute().inset_0().flex().items_center().justify_center().child(
                        icon("minus", 52., 0xffffff).with_transformation(Transformation::rotate(radians(std::f32::consts::FRAC_PI_4))),
                    ),
                )
            })
            .on_click(cx.listener(|t, _, _, cx| t.toggle_mic(cx)));
        let mut info = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .flex_1()
            .min_w_0()
            .when(rtl, |d| d.items_end())
            .child(div().text_size(px(17.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(if muted { RED } else { FG })).child(rtl_text::v(title)))
            .when(!m.device.is_empty(), |d| d.child(div().text_size(px(12.5)).text_color(rgb(MUTED)).child(rtl_text::v(m.device.clone()))));
        if let Some(hk) = mute_hk {
            info = info.child(div().text_size(px(12.)).text_color(rgb(FAINT)).child(tf!("Press %ls to mute or unmute", hk)));
        }
        if !ptt_hk.is_empty() {
            info = info.child(div().text_size(px(12.)).text_color(rgb(FAINT)).child(tf!("Push to talk: hold %ls", ptt_hk)));
        }
        let buttons = hrow(rtl)
            .gap(px(8.))
            .mt(px(6.))
            .child(
                primary_button("mic-toggle", if muted { t("Unmute") } else { t("Mute") })
                    .on_click(cx.listener(|t, _, _, cx| t.toggle_mic(cx))),
            )
            .child(
                button("mic-settings", t("Shortcuts…"))
                    .on_click(|_, _, _| services::open_settings(kinora_voice::SETTINGS_PAGE)),
            );
        card().child(hrow(rtl).gap(px(18.)).child(big).child(info.child(buttons)))
    }

    fn indicator_card(&self, rtl: bool) -> impl IntoElement {
        let on = settings::get_bool(keys::INDICATOR, true);
        let corner = settings::get_int(keys::INDICATOR_CORNER, 1);
        let corners = ["Top left", "Top right", "Bottom left", "Bottom right"];
        card()
            .child(setting_toggle("ind-on", rtl, "Show a badge while the mic is muted", keys::INDICATOR, true))
            .when(on, |d| {
                d.child(
                    label_row(
                        "ind-corner",
                        tr("Corner"),
                        "",
                        hrow(rtl).gap(px(6.)).children(corners.iter().enumerate().map(|(i, c)| {
                            chip(("corner", i), t(c), corner == i as i32).on_click(move |_, _, cx| {
                                settings::set_int(keys::INDICATOR_CORNER, i as i32);
                                cx.refresh_windows();
                            })
                        })),
                    ),
                )
                .child(setting_toggle("ind-games", rtl, "Also over full-screen games", keys::INDICATOR_OVER_GAMES, false))
            })
            .child(setting_toggle("mic-sounds", rtl, "Play a sound on mute / unmute", keys::SOUNDS, true))
            .child(setting_toggle("mic-all", rtl, "Mute every microphone, not only the default one", keys::MUTE_ALL, false))
            .child(setting_toggle("mic-restore", rtl, "Put microphones back as they were when Kinora closes", keys::RESTORE_ON_EXIT, true))
    }

    fn hotkeys_card(&self, rtl: bool) -> impl IntoElement {
        let rows: Vec<(&str, &str, &str)> = vec![
            ("Mute / unmute the microphone", keys::MUTE_HOTKEY, keys::DEF_MUTE_HOTKEY),
            ("Push to talk", keys::PUSH_TO_TALK, ""),
            ("Next output device", keys::NEXT_OUTPUT, keys::DEF_NEXT_OUTPUT),
            ("Next input device", keys::NEXT_INPUT, ""),
        ];
        card()
            .children(rows.into_iter().enumerate().map(move |(i, (label, key, def))| label_row(("hk-row", i), tr(label), "", kbd(combo_text(key, def)))))
            .child(
                hrow(rtl).pt(px(6.)).child(
                    button("hk-change", t("Change shortcuts in Settings"))
                        .on_click(|_, _, _| services::open_settings(kinora_voice::SETTINGS_PAGE)),
                ),
            )
    }

    fn devices_card(&self, flow: Flow, rtl: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let list: &[Device] = match flow {
            Flow::Output => &self.snap.outputs,
            Flow::Input => &self.snap.inputs,
        };
        let favs = kinora_voice::favourites(flow);
        let fav_keys = match flow {
            Flow::Output => keys::FAV_OUTPUT_HOTKEYS,
            Flow::Input => keys::FAV_INPUT_HOTKEYS,
        };
        let glyph = match flow {
            Flow::Output => "speaker",
            Flow::Input => "mic",
        };
        let tag = match flow {
            Flow::Output => "out",
            Flow::Input => "in",
        };
        let mut c = card();
        if self.loaded && list.is_empty() {
            c = c.child(div().text_size(px(12.5)).text_color(rgb(MUTED)).child(t("No device found")));
        }
        for (i, d) in list.iter().enumerate() {
            let slot = favs.iter().position(|f| f == &d.id);
            let id_pin = d.id.clone();
            let id_def = d.id.clone();
            let name = div().flex().flex_col().gap(px(2.)).flex_1().min_w_0().when(rtl, |x| x.items_end()).child(
                div().w_full().h(px(18.)).text_size(px(13.)).text_color(rgb(FG)).overflow_hidden().text_ellipsis().whitespace_nowrap().when(rtl, |x| x.text_right()).child(rtl_text::v(d.name.clone())),
            );
            let mut badges = vec![];
            if d.default {
                badges.push(tr("Default"));
            }
            if d.comm_default && !d.default {
                badges.push(tr("Communications"));
            }
            if let Some(s) = slot {
                let hk = combo_text(fav_keys[s], "").unwrap_or_else(|| tr("no shortcut"));
                badges.push(trf!("Favourite %d · %ls", s + 1, hk));
            }
            // The second line is always there (empty when no badge): rows keep one height.
            let name = name.child(
                div()
                    .w_full()
                    .h(px(15.))
                    .text_size(px(11.5))
                    .text_color(rgb(if d.default { OK } else { MUTED }))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .when(rtl, |x| x.text_right())
                    .child(rtl_text::v(badges.join(" · "))),
            );
            let pin = div()
                .id((SharedString::from(format!("pin-{tag}")), i))
                .flex()
                .items_center()
                .justify_center()
                .size(px(30.))
                .rounded(px(8.))
                .cursor_pointer()
                .when(slot.is_some(), |x| x.bg(rgb(RAISE2)))
                .hover(|s| s.bg(rgb(RAISE2)))
                .child(icon("flag", 15., if slot.is_some() { ZOOM } else { FAINT }))
                .on_click(cx.listener(move |t, _, _, cx| t.toggle_pin(flow, id_pin.clone(), cx)));
            // The "Set as default" button keeps its place (hidden on the default device), so
            // changing the default never moves the rows.
            let is_def = d.default && d.comm_default;
            let set_def = button((SharedString::from(format!("def-{tag}")), i), t("Set as default"));
            let set_def = if is_def {
                set_def.opacity(0.).cursor_default()
            } else {
                set_def.on_click(cx.listener(move |t, _, _, cx| t.set_default(flow, id_def.clone(), cx)))
            };
            let row = hrow(rtl)
                .w_full()
                .h(px(DEVICE_ROW_H))
                .gap(px(SP_ROW + 2.))
                .child(icon(glyph, 16., if d.default { FG } else { FAINT }))
                .child(name)
                .child(pin)
                .child(set_def);
            c = c.child(row);
        }
        // Pinned devices that are not connected right now.
        for (s, id) in favs.iter().enumerate() {
            if list.iter().any(|d| &d.id == id) || !self.loaded {
                continue;
            }
            let id_pin = id.clone();
            c = c.child(
                hrow(rtl)
                    .w_full()
                    .h(px(DEVICE_ROW_H))
                    .gap(px(SP_ROW + 2.))
                    .child(icon(glyph, 16., FAINT))
                    .child(
                        div()
                            .flex_1().min_w_0()
                            .text_size(px(12.5))
                            .text_color(rgb(FAINT))
                            .when(rtl, |x| x.text_right())
                            .child(tf!("Favourite %d · not connected", s + 1)),
                    )
                    .child(
                        button((SharedString::from(format!("unpin-{tag}")), s), t("Unpin"))
                            .on_click(cx.listener(move |t, _, _, cx| t.toggle_pin(flow, id_pin.clone(), cx))),
                    ),
            );
        }
        c
    }

    fn sessions_card(&self, rtl: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let mut c = card();
        if self.loaded && self.snap.sessions.is_empty() {
            c = c.child(div().text_size(px(12.5)).text_color(rgb(MUTED)).child(t("No app is playing sound right now")));
        }
        for (i, s) in self.snap.sessions.iter().enumerate() {
            c = c.child(self.session_row(i, s, rtl, cx));
        }
        c
    }

    fn session_row(&self, i: usize, s: &Session, rtl: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let name = if s.system { tr("System sounds") } else { s.name.clone() };
        let ic: AnyElement = match self.icons.get(&s.exe).cloned().flatten() {
            Some(img_src) => img(ImageSource::Render(img_src)).size(px(22.)).flex_none().into_any_element(),
            None if s.system => icon("speaker", 18., MUTED).into_any_element(),
            None => div()
                .size(px(22.))
                .flex_none()
                .rounded(px(6.))
                .bg(rgb(RAISE2))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.))
                .text_color(rgb(MUTED))
                .child(rtl_text::v(name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default()))
                .into_any_element(),
        };
        let key_down = s.key.clone();
        let key_mute = s.key.clone();
        let v = if s.muted { 0.0 } else { s.volume };
        let slider = div()
            .id(("vol", i))
            .relative()
            .flex_1()
            .min_w(px(80.))
            .cursor_pointer()
            .child(slider_rtl(v, rtl, s.muted))
            .child(measure(&self.bounds, s.key.clone()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |t, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    t.drag = Some(key_down.clone());
                    if let Some(v) = t.slider_value(&key_down, ev.position.x) {
                        t.set_volume(&key_down, v, cx);
                    }
                }),
            );
        let mute = div()
            .id(("smute", i))
            .relative()
            .flex()
            .items_center()
            .justify_center()
            .size(px(28.))
            .flex_none()
            .rounded(px(7.))
            .cursor_pointer()
            .hover(|x| x.bg(rgb(RAISE2)))
            .child(icon("speaker", 15., if s.muted { RED } else { MUTED }))
            .when(s.muted, |d| {
                d.child(
                    div().absolute().inset_0().flex().items_center().justify_center().child(
                        icon("minus", 20., RED).with_transformation(Transformation::rotate(radians(std::f32::consts::FRAC_PI_4))),
                    ),
                )
            })
            .on_click(cx.listener(move |t, _, _, cx| t.toggle_session_mute(&key_mute, cx)));
        hrow(rtl)
            .w_full()
            .h(px(SESSION_ROW_H))
            .gap(px(SP_ROW + 2.))
            .child(ic)
            .child(
                div()
                    .w(px(150.))
                    .flex_none()
                    .text_size(px(13.))
                    .text_color(rgb(FG))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .when(rtl, |x| x.text_right())
                    .child(rtl_text::v(name)),
            )
            .child(slider)
            .child(
                tabular(div())
                    .w(px(40.))
                    .flex_none()
                    .text_size(px(12.))
                    .text_color(rgb(MUTED))
                    .whitespace_nowrap()
                    .when(!rtl, |x| x.text_right())
                    .child(format!("{}%", (v * 100.0).round() as i32)),
            )
            .child(mute)
    }
}

impl Render for AudioTool {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.last_render = Instant::now();
        let rtl = i18n::rtl();
        if self.note.as_ref().is_some_and(|(_, t)| t.elapsed() > Duration::from_secs(4)) {
            self.note = None;
        }
        div()
            .id("audio-tool")
            .size_full()
            .overflow_y_scroll()
            .font_family(ui_font())
            .on_mouse_move(cx.listener(|t, ev: &MouseMoveEvent, _, cx| t.on_move(ev, cx)))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|t, _: &MouseUpEvent, _, cx| {
                    if t.drag.take().is_some() {
                        t.touched(cx);
                    }
                }),
            )
            .p(px(SP_PAGE))
            .child(
                page_column(window)
                    .gap(px(SP_ROW))
                    .child(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).when(rtl, |d| d.text_right()).child(t("Mic & audio")))
                    .child(self.mic_card(rtl, cx))
                    .child(section(rtl, &tr("Mute indicator")))
                    .child(self.indicator_card(rtl))
                    .child(section(rtl, &tr("Shortcuts")))
                    .child(self.hotkeys_card(rtl))
                    .child(section(rtl, &tr("Output devices")))
                    .child(self.devices_card(Flow::Output, rtl, cx))
                    .child(section(rtl, &tr("Input devices")))
                    .child(self.devices_card(Flow::Input, rtl, cx))
                    .when_some(self.note.clone(), |d, (n, _)| d.child(div().text_size(px(12.)).text_color(rgb(RED)).when(rtl, |x| x.text_right()).child(rtl_text::v(n))))
                    .child(section(rtl, &tr("App volume")))
                    .child(self.sessions_card(rtl, cx))
                    .when(kinora_voice::denoise::available(), |d| d.child(section(rtl, &tr("Noise cancellation"))).child(self.denoise.clone())),
            )
    }
}

// ---- small widgets ------------------------------------------------------------------------------

/// Horizontal row, mirrored for right-to-left languages.
fn hrow(rtl: bool) -> Div {
    let d = div().flex().items_center();
    if rtl {
        d.flex_row_reverse()
    } else {
        d.flex_row()
    }
}

/// Height of a device row (two-line name, pin, "Set as default").
const DEVICE_ROW_H: f32 = 48.;
/// Height of an app-volume row.
const SESSION_ROW_H: f32 = 40.;

fn card() -> Div {
    panel_card().gap(px(2.))
}

fn section(rtl: bool, text: &str) -> impl IntoElement {
    label(text.to_owned()).mt(px(SP_SECTION - SP_ROW)).when(rtl, |d| d.text_right())
}

/// The stored combo of a hotkey setting, or None when it is off.
fn combo_text(key: &str, def: &str) -> Option<String> {
    let s = settings::get_str(key, def);
    (!s.trim().is_empty()).then_some(s)
}

fn kbd(combo: Option<String>) -> Div {
    let set = combo.is_some();
    div()
        .px(px(8.))
        .py(px(3.))
        .rounded(px(6.))
        .bg(rgb(if set { RAISE2 } else { RAISE }))
        .text_size(px(12.))
        .text_color(rgb(if set { FG } else { FAINT }))
        .child(rtl_text::v(combo.unwrap_or_else(|| tr("Not set"))))
}

/// Toggle row bound to a bool setting (label + switch, mirrored in RTL).
fn setting_toggle(id: &'static str, rtl: bool, label: &'static str, key: &'static str, def: bool) -> Stateful<Div> {
    let _ = rtl; // label_row mirrors itself
    let on = settings::get_bool(key, def);
    toggle_row(id, tr(label), on)
        .on_click(move |_, _, cx| {
            settings::set_bool(key, !settings::get_bool(key, def));
            cx.refresh_windows();
        })
}

/// Volume slider visual (0..1), filling from the right in RTL.
fn slider_rtl(value: f32, rtl: bool, dim: bool) -> Div {
    let v = value.clamp(0.0, 1.0);
    let fill = div().absolute().top_0().h_full().w(relative(v)).rounded_full().bg(rgb(if dim { FAINT } else { ZOOM }));
    let knob = div().absolute().size(px(14.)).rounded_full().bg(rgb(0xffffff)).shadow_sm();
    div()
        .relative()
        .h(px(18.))
        .w_full()
        .flex()
        .items_center()
        .child(div().relative().w_full().h(px(4.)).rounded_full().bg(rgb(LINE)).child(if rtl { fill.right_0() } else { fill.left_0() }))
        .child(if rtl { knob.right(relative(v)).mr(px(-7.)) } else { knob.left(relative(v)).ml(px(-7.)) })
}

/// Invisible canvas that records its bounds under `key` (for slider hit-testing).
fn measure(store: &BoundsStore, key: String) -> impl IntoElement {
    let s = store.clone();
    canvas(
        move |b, _, _| {
            s.borrow_mut().insert(key, b);
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

// ================================================================================================
// Noise cancellation (physical mic → RNNoise → VB-CABLE). Logic: `kinora_voice::denoise`.
// ================================================================================================

use kinora_voice::denoise::{self as dn, State as DnState};

/// Meter range (dBFS) shown by the level bars.
const METER_FLOOR_DB: f32 = -60.0;

struct DenoiseCard {
    status: dn::Status,
    scan: Option<dn::Scan>,
    scanning: bool,
    scan_changes: u64,
    last_scan: Instant,
    last_render: Instant,
    last_probe: Instant,
}

impl DenoiseCard {
    fn new(cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| loop {
            // Meters repaint ~8×/s while running and visible; otherwise a slow heartbeat.
            let Ok((scan, delay)) = this.update(cx, |t, cx| t.tick(cx)) else { break };
            if scan {
                let s = cx.background_executor().spawn(async { dn::scan() }).await;
                let done = this.update(cx, |t, cx| {
                    t.scan = Some(s);
                    t.scanning = false;
                    t.last_scan = Instant::now();
                    cx.notify();
                });
                if done.is_err() {
                    break;
                }
            }
            cx.background_executor().timer(Duration::from_millis(delay)).await;
        })
        .detach();
        let long_ago = Instant::now() - Duration::from_secs(60);
        DenoiseCard {
            status: dn::status(),
            scan: None,
            scanning: false,
            scan_changes: 0,
            last_scan: long_ago,
            last_render: Instant::now(),
            last_probe: long_ago,
        }
    }

    /// Timer tick: `(take a device scan now?, next delay in ms)`.
    fn tick(&mut self, cx: &mut Context<Self>) -> (bool, u64) {
        if self.last_render.elapsed() > HIDDEN_AFTER {
            if self.last_probe.elapsed() > HIDDEN_AFTER {
                self.last_probe = Instant::now();
                cx.notify();
            }
            return (false, 500);
        }
        let st = dn::status();
        let live = matches!(st.state, DnState::Running | DnState::Starting);
        if live || st.state != self.status.state || st.detail != self.status.detail {
            self.status = st;
            cx.notify();
        }
        let changes = kinora_voice::changes();
        let due = self.scan.is_none() || changes != self.scan_changes || self.last_scan.elapsed() >= Duration::from_secs(4);
        let scan = due && !self.scanning;
        if scan {
            self.scanning = true;
            self.scan_changes = changes;
        }
        (scan, if live { 125 } else { 400 })
    }

    /// Rescan devices on the next tick.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.last_scan -= Duration::from_secs(60);
        cx.notify();
    }

    fn status_text(&self, on: bool) -> (String, u32) {
        let s = &self.status;
        if !on {
            return (tr("Off"), MUTED);
        }
        match s.state {
            DnState::Off | DnState::Starting => (tr("Starting…"), MUTED),
            DnState::Running if s.muted => (tr("Microphone muted: apps hear silence"), RED),
            DnState::Running => (tr("On: apps hear your cleaned-up mic through CABLE Output"), OK),
            DnState::NoCable => (tr("VB-CABLE is not installed"), RED),
            DnState::NoMic => (tr("No microphone found"), RED),
            DnState::Waiting => (tr("Paused: waiting for the device to come back"), RED),
            DnState::Failed => (tr("Could not start the audio devices, retrying…"), RED),
        }
    }

    fn cable_missing(&self, rtl: bool, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(12.))
            .rounded(px(10.))
            .bg(rgb(RAISE))
            .when(rtl, |d| d.text_right())
            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t("VB-CABLE is needed")))
            .child(div().text_size(px(12.5)).text_color(rgb(MUTED)).child(rtl_text::tpara(
                "Noise cancellation sends your cleaned-up voice to VB-CABLE, a free virtual audio driver made by VB-Audio (a third-party company). Kinora never downloads or installs drivers.",
            )))
            .child(div().text_size(px(12.5)).text_color(rgb(MUTED)).child(rtl_text::tpara(
                "Install it yourself from the official website (or ask whoever manages this PC), restart Windows if the installer asks, then come back here.",
            )))
            .child(
                hrow(rtl)
                    .gap(px(8.))
                    .child(primary_button("dn-site", t("Open the VB-CABLE website")).on_click(|_, _, _| dn::open_cable_site()))
                    .child(button("dn-rescan", t("Check again")).on_click(cx.listener(|t, _, _, cx| t.refresh(cx)))),
            )
    }

    fn meters(&self, rtl: bool) -> Div {
        let s = &self.status;
        let voice = s.voice && !s.muted;
        let voice_dot = div().size(px(10.)).flex_none().rounded_full().bg(rgb(if voice { OK } else { RAISE2 }));
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .py(px(6.))
            .child(meter_row(rtl, &tr("Microphone"), s.in_db))
            .child(meter_row(rtl, &tr("Sent to apps"), if s.muted { -100.0 } else { s.out_db }))
            .child(
                hrow(rtl)
                    .gap(px(8.))
                    .child(voice_dot)
                    .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(if voice { t("Voice detected") } else { t("No voice") }))
                    .child(div().flex_1())
                    .child(tabular(div()).flex_none().whitespace_nowrap().text_size(px(12.)).text_color(rgb(FAINT)).child(tf!("CPU %.1f%% · added latency %d ms", s.cpu, s.latency_ms.round() as i32))),
            )
            .child(
                tabular(div())
                    .text_size(px(11.5))
                    .text_color(rgb(FAINT))
                    .when(rtl, |x| x.text_right())
                    .child(tf!("%.1f%% of one CPU core · microphone at %d Hz", s.cpu_core, s.mic_rate)),
            )
    }

    fn device_chips(&self, rtl: bool, key: &'static str, first: &str, list: &[Device], tag: &'static str) -> Div {
        let cur = settings::get_str(key, "");
        let mut chips: Vec<AnyElement> = vec![chip(SharedString::from(format!("{tag}-auto")), t(first), cur.is_empty())
            .on_click(move |_, _, cx| {
                settings::set_str(key, "");
                cx.refresh_windows();
            })
            .into_any_element()];
        for (i, d) in list.iter().enumerate() {
            let id = d.id.clone();
            chips.push(
                chip((SharedString::from(tag), i), rtl_text::v(d.name.clone()), cur == d.id)
                    .on_click(move |_, _, cx| {
                        settings::set_str(key, &id);
                        cx.refresh_windows();
                    })
                    .into_any_element(),
            );
        }
        div().flex().flex_wrap().gap(px(6.)).when(rtl, |d| d.flex_row_reverse()).children(chips)
    }

    fn comm_row(&self, scan: &dn::Scan, on: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        scan.cable_output.as_ref()?;
        let wanted = settings::get_bool(dn::keys::COMM_DEFAULT, false);
        let (text, button_text) = if scan.comm_is_cable && scan.can_undo {
            (tr("CABLE Output is the default communications mic (your previous mic comes back when noise cancellation stops)"), Some("Undo"))
        } else if scan.comm_is_cable {
            (tr("CABLE Output is the default communications mic"), None)
        } else if wanted && !on {
            (tr("CABLE Output becomes the default communications mic while noise cancellation runs"), Some("Undo"))
        } else {
            (
                tr("Apps that follow the Windows default (Teams, Zoom, Discord set to Default) can then use the cleaned-up mic automatically"),
                Some("Make CABLE Output the default communications mic"),
            )
        };
        let undo = button_text == Some("Undo");
        let control: AnyElement = match button_text {
            Some(b) => button("dn-comm-btn", t(b))
                .on_click(cx.listener(move |t, _, _, cx| {
                    if undo {
                        dn::undo_comm_default();
                    } else {
                        dn::make_cable_comm_default();
                    }
                    t.refresh(cx);
                }))
                .into_any_element(),
            None => div().into_any_element(),
        };
        Some(label_row("dn-comm", text, "", control).into_any_element())
    }
}

impl Render for DenoiseCard {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.last_render = Instant::now();
        let rtl = i18n::rtl();
        let on = settings::get_bool(dn::keys::DENOISE, false);
        let (status, color) = self.status_text(on);
        let scan = self.scan.clone();
        let cable_missing = scan.as_ref().is_some_and(|s| s.cable_input.is_none());
        let detail = (on && matches!(self.status.state, DnState::Failed | DnState::Waiting)).then(|| self.status.detail.clone()).filter(|d| !d.is_empty());

        let head = hrow(rtl)
            .gap(px(12.))
            .child(
                div()
                    .size(px(36.))
                    .flex_none()
                    .rounded(px(10.))
                    .bg(rgb(if on { ZOOM } else { RAISE2 }))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon("wave", 18., 0xffffff)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .when(rtl, |d| d.items_end())
                    .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t("Noise cancellation")))
                    .child(div().text_size(px(12.)).text_color(rgb(color)).child(rtl_text::v(status)))
                    .when_some(detail, |d, x| d.child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(rtl_text::v(x)))),
            )
            .child(div().id("dn-switch").flex_none().cursor_pointer().child(toggle(on)).on_click(cx.listener(move |t, _, _, cx| {
                dn::set_enabled(!on);
                t.refresh(cx);
            })));

        let mut c = card().gap(px(8.)).child(head);
        if cable_missing {
            c = c.child(self.cable_missing(rtl, cx));
        }
        if on && self.status.state == DnState::Running {
            c = c.child(self.meters(rtl)).child(
                toggle_row("dn-bypass", tr("Bypass: send the original mic (A/B compare)"), dn::bypass()).on_click(cx.listener(|_, _, _, cx| {
                    dn::set_bypass(!dn::bypass());
                    cx.notify();
                })),
            );
        }
        if let Some(scan) = scan.as_ref() {
            c = c
                .child(section(rtl, &tr("Microphone to clean up")))
                .child(self.device_chips(rtl, dn::keys::SOURCE, "Default microphone", &scan.mics, "dn-mic"));
            if scan.outputs.len() > 1 {
                c = c.child(section(rtl, &tr("Send to"))).child(self.device_chips(rtl, dn::keys::OUTPUT, "Automatic (VB-CABLE)", &scan.outputs, "dn-out"));
            }
        }
        let num = |k: &str, def: f64| settings::get_num(k, def).round() as i32;
        c = c
            .child(label_row("dn-strength", tr("Strength"), "", num_chips("dn-str", rtl, dn::keys::STRENGTH, num(dn::keys::STRENGTH, 100.0), &[50, 75, 100], "%")))
            .child(setting_toggle("dn-hp", rtl, "Cut low rumble (high-pass 80 Hz)", dn::keys::HIGHPASS, true))
            .child(setting_toggle("dn-gate", rtl, "Noise gate", dn::keys::GATE, true))
            .when(settings::get_bool(dn::keys::GATE, true), |d| {
                d.child(label_row("dn-gate-db", tr("Gate threshold"), "", num_chips("dn-gdb", rtl, dn::keys::GATE_DB, num(dn::keys::GATE_DB, -50.0), &[-60, -50, -40], " dB")))
            })
            .child(setting_toggle("dn-agc", rtl, "Automatic gain", dn::keys::AGC, false))
            .child(label_row("dn-gain", tr("Extra gain"), "", num_chips("dn-gn", rtl, dn::keys::GAIN, num(dn::keys::GAIN, 0.0), &[0, 6, 12], " dB")));
        if !cable_missing {
            c = c.child(
                div()
                    .mt(px(4.))
                    .text_size(px(12.))
                    .text_color(rgb(MUTED))
                    .when(rtl, |d| d.text_right())
                    .child(rtl_text::tpara("In Discord, Valorant, OBS or any other app, choose \"CABLE Output (VB-Audio Virtual Cable)\" as the microphone.")),
            );
            if let Some(row) = scan.as_ref().and_then(|s| self.comm_row(s, on, cx)) {
                c = c.child(row);
            }
        }
        c
    }
}

/// Label + level bar (green, red near clipping), filling from the right in RTL.
fn meter_row(rtl: bool, text: &str, db: f32) -> Div {
    let f = ((db - METER_FLOOR_DB) / -METER_FLOOR_DB).clamp(0.0, 1.0);
    let fill = div().absolute().top_0().h_full().w(relative(f)).rounded_full().bg(rgb(if db > -3.0 { RED } else { OK }));
    hrow(rtl)
        .gap(px(10.))
        .child(div().w(px(110.)).flex_none().text_size(px(12.)).text_color(rgb(MUTED)).when(rtl, |d| d.text_right()).child(rtl_text::v(text.to_owned())))
        .child(div().relative().flex_1().h(px(6.)).rounded_full().bg(rgb(LINE)).child(if rtl { fill.right_0() } else { fill.left_0() }))
}

/// A row of chips for a number setting.
fn num_chips(id: &'static str, rtl: bool, key: &'static str, cur: i32, values: &[i32], unit: &'static str) -> Div {
    hrow(rtl).gap(px(6.)).children(values.iter().enumerate().map(|(i, &v)| {
        let text = if unit == "%" {
            format!("{v}%")
        } else if v > 0 {
            format!("+{v}{unit}")
        } else {
            format!("{v}{unit}")
        };
        chip((id, i), text, cur == v).on_click(move |_, _, cx| {
            settings::set_num(key, v as f64);
            cx.refresh_windows();
        })
    }))
}
