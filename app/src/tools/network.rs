//! Network tool view: Overview (adapter, public IP, live throughput), Apps (connections per
//! program, traffic per app on request), Speed test, DNS switcher, Game ping. Logic and state live
//! in `kinora_net`; this view renders snapshots and re-renders when `kinora_net::SIGNAL` changes.
//! Samplers run only while their tab is drawn: `render` renews their lease (`keep()`), and a
//! hidden view stops renewing, so they stop by themselves within 3 s.
use super::{Group, ToolInfo};
use crate::rtl_text::{self, t, tf, v};
use crate::settings_ui::{TextEvent, TextField};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_net::apps::{self, Traffic};
use kinora_net::conns::{self, Proto};
use kinora_net::dns::{self, Config, PRESETS};
use kinora_net::overview::{self, PublicIp};
use kinora_net::ping::{self, Group as PGroup};
use kinora_net::speedtest::{self, Phase};
use kinora_net::{fmt, SIGNAL};
use kinora_shell_core::{i18n, tr, trf};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const INFO: ToolInfo = ToolInfo { id: "network", title: "Network", icon: "globe", group: Group::Performance };

pub fn view(window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| NetView::new(window, cx)).into()
}

const TABS: [&str; 5] = ["Overview", "Apps", "Speed test", "DNS", "Game ping"];
const SERIES_COLORS: [u32; 6] = [ZOOM, CLIP, OK, 0xf5a623, 0xff6b9a, 0x4dd0e1];
const ICON_PX: u32 = 32;

// ---- small helpers ---------------------------------------------------------------------------------

/// Horizontal row that mirrors in RTL.
fn hrow() -> Div {
    let d = div().flex().items_center();
    if i18n::rtl() {
        d.flex_row_reverse()
    } else {
        d
    }
}

fn section(text: impl Into<SharedString>) -> Div {
    div().pt(px(14.)).pb(px(6.)).child(label(text))
}

/// Muted paragraph (logical text: may wrap, RTL lines reordered after wrapping).
fn note(text: impl Into<SharedString>) -> Div {
    div().py(px(4.)).text_size(px(12.)).text_color(rgb(MUTED)).when(i18n::rtl(), |d| d.text_right()).child(rtl_text::para(text))
}

fn row_shell(id: impl Into<ElementId>) -> Stateful<Div> {
    let d = div().id(id).flex().items_center().gap(px(10.)).px(px(10.)).py(px(7.)).rounded(px(8.)).hover(|s| s.bg(rgb(RAISE)));
    if i18n::rtl() {
        d.flex_row_reverse()
    } else {
        d
    }
}

fn text_col(title: impl Into<SharedString>, detail: impl Into<SharedString>) -> Div {
    let d = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(1.))
        .child(div().text_size(px(13.)).text_color(rgb(FG)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(v(title)))
        .child(div().text_size(px(11.5)).text_color(rgb(MUTED)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(v(detail)));
    if i18n::rtl() {
        d.items_end()
    } else {
        d
    }
}

/// "Label …… value" row (value is dynamic text).
fn info_row(id: impl Into<ElementId>, english: &str, value: impl Into<SharedString>) -> Stateful<Div> {
    label_row(id, tr(english), "", div().text_size(px(12.5)).text_color(rgb(FG)).max_w(px(420.)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(v(value)))
}

fn card() -> Div {
    div().w_full().flex().flex_col().gap(px(2.)).p(px(SP_CARD)).rounded(px(R_CARD)).bg(rgb(RAISE)).border_1().border_color(rgb(LINE))
}

fn big_value(value: impl Into<SharedString>, caption: impl Into<SharedString>, color: u32) -> Div {
    // One line each, tabular digits: a changing rate never resizes or moves its neighbours.
    div()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.))
        .when(i18n::rtl(), |d| d.items_end())
        .child(value_text(value, 20., color).w_full().h(px(28.)).font_weight(FontWeight::SEMIBOLD).when(i18n::rtl(), |d| d.text_right()))
        .child(div().w_full().text_size(px(11.5)).text_color(rgb(MUTED)).whitespace_nowrap().overflow_hidden().text_ellipsis().when(i18n::rtl(), |d| d.text_right()).child(v(caption)))
}

fn tile(caption: impl Into<SharedString>, value: impl Into<SharedString>, color: u32) -> Div {
    div()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(4.))
        .p(px(12.))
        .rounded(px(10.))
        .bg(rgb(RAISE))
        .when(i18n::rtl(), |d| d.items_end())
        .child(div().text_size(px(11.5)).text_color(rgb(MUTED)).whitespace_nowrap().child(v(caption)))
        .child(value_text(value, 20., color).font_weight(FontWeight::SEMIBOLD))
}

fn bar(progress: f32, color: u32) -> Div {
    div()
        .relative()
        .h(px(6.))
        .w_full()
        .rounded_full()
        .bg(rgb(LINE))
        .child(div().absolute().top_0().when(i18n::rtl(), |d| d.right_0()).when(!i18n::rtl(), |d| d.left_0()).h_full().rounded_full().bg(rgb(color)).w(relative(progress.clamp(0.0, 1.0))))
}

fn dot(color: u32) -> Div {
    div().size(px(9.)).flex_none().rounded_full().bg(rgb(color))
}

fn disabled(d: Stateful<Div>, off: bool) -> Stateful<Div> {
    d.when(off, |d| d.opacity(0.4))
}

/// Ask before a system change; run `then` on "yes".
fn confirm<V: 'static>(window: &mut Window, cx: &mut Context<V>, msg: String, detail: String, yes: String, then: impl FnOnce() + 'static) {
    let rx = window.prompt(PromptLevel::Warning, &msg, Some(&detail), &[PromptButton::ok(yes), PromptButton::cancel(tr("Cancel"))], cx);
    cx.spawn(async move |_, _| {
        if let Ok(0) = rx.await {
            then();
        }
    })
    .detach();
}

/// Line chart. `series`: (samples oldest first, `None` = gap / lost, color). The y axis starts at
/// 0 and tops at the largest sample (at least `min_top`). `cap` = samples across the width.
/// Losses are marked with a red tick at the top. Time runs left to right in every language.
fn chart(series: Vec<(Vec<Option<f32>>, u32)>, cap: usize, min_top: f32, top_label: impl Fn(f32) -> String, height: f32) -> Div {
    let top = series.iter().flat_map(|(s, _)| s.iter().flatten().copied()).fold(min_top, f32::max) * 1.1;
    let label_top = top_label(top);
    let label_mid = top_label(top / 2.0);
    let cap = cap.max(2);
    let paint = canvas(
        |_, _, _| {},
        move |b: Bounds<Pixels>, _, window: &mut Window, _| {
            let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
            let (ox, oy) = (f32::from(b.origin.x), f32::from(b.origin.y));
            for f in [0.0, 0.5] {
                window.paint_quad(fill(Bounds::new(point(b.origin.x, px(oy + h * f)), size(b.size.width, px(1.))), rgba(0x2a293380)));
            }
            window.paint_quad(fill(Bounds::new(point(b.origin.x, px(oy + h - 1.0)), size(b.size.width, px(1.))), rgb(LINE)));
            let step = w / (cap - 1) as f32;
            for (samples, color) in &series {
                let start = cap.saturating_sub(samples.len());
                let mut pb = PathBuilder::stroke(px(1.6));
                let mut pen = false;
                let mut any = false;
                for (i, s) in samples.iter().enumerate() {
                    let x = ox + (start + i) as f32 * step;
                    match s {
                        Some(val) => {
                            let y = oy + h - (val / top).clamp(0.0, 1.0) * (h - 2.0) - 1.0;
                            if pen {
                                pb.line_to(point(px(x), px(y)));
                            } else {
                                pb.move_to(point(px(x), px(y)));
                                pen = true;
                            }
                            any = true;
                        }
                        None => {
                            pen = false;
                            window.paint_quad(fill(Bounds::new(point(px(x - 1.0), px(oy)), size(px(2.), px(6.))), rgb(REC)));
                        }
                    }
                }
                if any {
                    if let Ok(path) = pb.build() {
                        window.paint_path(path, rgb(*color));
                    }
                }
            }
        },
    )
    .size_full();
    div()
        .relative()
        .w_full()
        .h(px(height))
        .rounded(px(8.))
        .bg(rgb(BG))
        .px(px(6.))
        .py(px(6.))
        .child(div().relative().size_full().child(paint))
        .child(div().absolute().top(px(4.)).left(px(8.)).text_size(px(10.)).text_color(rgb(FAINT)).child(label_top))
        .child(div().absolute().top(px(height / 2.0 - 2.0)).left(px(8.)).text_size(px(10.)).text_color(rgb(FAINT)).child(label_mid))
}

// ---- the view ----------------------------------------------------------------------------------------

pub struct NetView {
    tab: usize,
    last_render: Instant,
    /// Columns of the 4-tile grids at the current width (2 or 4).
    cols4: u16,
    // apps
    expanded: HashSet<u32>,
    icons: HashMap<String, Option<Arc<RenderImage>>>,
    icon_pending: HashSet<String>,
    // dns
    dns_luid: Option<u64>,
    dns_choice: &'static str,
    dns_loaded: Option<u64>,
    dns4: Entity<TextField>,
    dns6: Entity<TextField>,
    dns_error: String,
    // ping
    host: Entity<TextField>,
    host_error: bool,
    procs: Vec<(u32, String, String)>,
    procs_loading: bool,
    proc_sel: Option<(u32, String)>,
    endpoints: Option<(Vec<SocketAddr>, usize)>,
    _subs: Vec<Subscription>,
}

impl NetView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let dns4 = cx.new(|cx| TextField::new(String::new(), "1.1.1.1, 1.0.0.1", window, cx));
        let dns6 = cx.new(|cx| TextField::new(String::new(), "2606:4700:4700::1111", window, cx));
        let host = cx.new(|cx| TextField::new(String::new(), "Host name or IP address", window, cx));
        let sub = cx.subscribe_in(&host, window, |v: &mut NetView, _, ev: &TextEvent, _, cx| {
            if *ev == TextEvent::Submit {
                v.add_host(cx);
            }
        });
        // Re-render on changes, only while the view is drawn.
        cx.spawn(async move |this, cx| {
            let mut seen = SIGNAL.generation();
            loop {
                SIGNAL.changed(seen).await;
                cx.background_executor().timer(Duration::from_millis(100)).await;
                seen = SIGNAL.generation();
                let alive = this.update(cx, |v, cx| {
                    if v.last_render.elapsed() < Duration::from_millis(2500) {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        NetView {
            cols4: 4,
            tab: 0,
            last_render: Instant::now(),
            expanded: HashSet::new(),
            icons: HashMap::new(),
            icon_pending: HashSet::new(),
            dns_luid: None,
            dns_choice: "",
            dns_loaded: None,
            dns4,
            dns6,
            dns_error: String::new(),
            host,
            host_error: false,
            procs: Vec::new(),
            procs_loading: false,
            proc_sel: None,
            endpoints: None,
            _subs: vec![sub],
        }
    }

    fn icon_for(&mut self, exe: &str, cx: &mut Context<Self>) -> Option<Arc<RenderImage>> {
        if exe.is_empty() {
            return None;
        }
        if let Some(i) = self.icons.get(exe) {
            return i.clone();
        }
        if self.icon_pending.insert(exe.to_owned()) {
            let exe = exe.to_owned();
            cx.spawn(async move |this, cx| {
                let path = exe.clone();
                let icon = cx.background_executor().spawn(async move { kinora_voice::app_icon(&path, ICON_PX) }).await;
                let img = icon.and_then(|i| image::RgbaImage::from_raw(i.width, i.height, i.bgra)).map(|b| Arc::new(RenderImage::new(vec![image::Frame::new(b)])));
                let _ = this.update(cx, |v, cx| {
                    v.icon_pending.remove(&exe);
                    v.icons.insert(exe, img);
                    cx.notify();
                });
            })
            .detach();
        }
        None
    }

    // ---- Overview ---------------------------------------------------------------------------------

    fn overview(&mut self, _cx: &mut Context<Self>) -> Div {
        overview::keep();
        let o = overview::snapshot();
        let mut d = div().flex().flex_col().gap(px(10.));
        match o.active_adapter() {
            None => {
                d = d.child(note(if o.adapters.is_empty() { tr("Reading adapters…") } else { tr("No active network connection") }));
            }
            Some(a) => {
                let speed = if a.rx_speed != a.tx_speed && a.rx_speed > 0 && a.tx_speed > 0 {
                    format!("↓ {}  ↑ {}", fmt::link(a.rx_speed), fmt::link(a.tx_speed))
                } else {
                    fmt::link(a.rx_speed.max(a.tx_speed))
                };
                let public = match &o.public_ip {
                    PublicIp::Idle => None,
                    PublicIp::Loading => Some(tr("Looking up…")),
                    PublicIp::Ok { ip, loc, colo } => Some(if loc.is_empty() { ip.clone() } else { format!("{ip}  ·  {loc}  ·  {colo}") }),
                    PublicIp::Failed(e) => Some(tr(e)),
                };
                let mut c = card()
                    .child(
                        hrow()
                            .gap(px(10.))
                            .pb(px(6.))
                            .child(icon(if a.kind == kinora_net::adapters::Kind::WiFi { "wave" } else { "link" }, 18., FG))
                            .child(text_col(a.name.clone(), format!("{}  ·  {}", tr(a.kind.label()), a.desc))),
                    )
                    .child(info_row("ov-speed", "Link speed", speed))
                    .child(info_row("ov-ip4", "Local IP", a.ipv4.join(", ")));
                if !a.ipv6.is_empty() {
                    c = c.child(info_row("ov-ip6", "IPv6", a.ipv6.first().cloned().unwrap_or_default()));
                }
                c = c.child(info_row("ov-gw", "Gateway", a.gateways.join(", "))).child(info_row("ov-dns", "DNS servers", a.dns.join(", ")));
                if !a.mac.is_empty() {
                    c = c.child(info_row("ov-mac", "MAC address", a.mac.clone()));
                }
                c = c.child(match public {
                    Some(p) => info_row("ov-pub", "Public IP", p),
                    None => label_row(
                        "ov-pub",
                        tr("Public IP"),
                        tr("Asks Cloudflare which address the internet sees"),
                        button("ov-pub-btn", tr("Show")).on_click(|_, _, _| overview::fetch_public_ip()),
                    ),
                });
                d = d.child(c);
            }
        }
        // throughput
        let down = o.down.back().copied().unwrap_or(0.0);
        let up = o.up.back().copied().unwrap_or(0.0);
        let to_mbit = |q: &std::collections::VecDeque<f64>| q.iter().map(|x| Some((*x / 1e6) as f32)).collect::<Vec<_>>();
        d = d
            .child(section(tr("Live traffic")))
            .child(
                even_grid(3)
                    .child(big_value(format!("↓ {}", fmt::bps(down)), tr("Download"), ZOOM))
                    .child(big_value(format!("↑ {}", fmt::bps(up)), tr("Upload"), CLIP))
                    .child(big_value(format!("↓ {}  ↑ {}", fmt::bytes(o.session.0), fmt::bytes(o.session.1)), tr("Since this tab opened"), FG)),
            )
            .child(chart(vec![(to_mbit(&o.down), ZOOM), (to_mbit(&o.up), CLIP)], overview::HISTORY, 1.0, |m| fmt::bps(m as f64 * 1e6), 150.));
        // other adapters
        let others: Vec<_> = o.adapters.iter().enumerate().filter(|(i, a)| Some(*i) != o.active && a.up && !a.desc.to_lowercase().contains("loopback")).map(|(_, a)| a.clone()).collect();
        if !others.is_empty() {
            d = d.child(section(tr("Other adapters")));
            for (i, a) in others.iter().enumerate() {
                let detail = [a.ipv4.join(", "), fmt::link(a.rx_speed.max(a.tx_speed)), a.desc.clone()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("  ·  ");
                d = d.child(row_shell(SharedString::from(format!("ad-{i}"))).child(text_col(a.name.clone(), detail)));
            }
        }
        d
    }

    // ---- Apps -------------------------------------------------------------------------------------

    fn apps(&mut self, cx: &mut Context<Self>) -> Div {
        apps::keep();
        let s = apps::snapshot();
        let elevated = kinora_net::sys::elevated();
        let mut d = div().flex().flex_col().gap(px(4.));
        let (btn_label, hint) = match s.traffic {
            Traffic::On => (tr("Stop counting traffic"), String::new()),
            Traffic::Starting => (tr("Waiting for permission…"), String::new()),
            _ if elevated => (tr("Show traffic per app"), String::new()),
            _ => (tr("Show traffic per app (needs admin)"), tr("Starts a small helper with one administrator prompt; it stops when you leave this tab.")),
        };
        let on = s.traffic == Traffic::On;
        let starting = s.traffic == Traffic::Starting;
        d = d.child(label_row(
            "apps-traffic",
            tr("Traffic per app"),
            if hint.is_empty() { tr("Counts TCP bytes per program (UDP, used by most games for gameplay, cannot be counted per app).") } else { hint },
            disabled(button("apps-traffic-btn", btn_label), starting).on_click(move |_, _, _| {
                if on {
                    apps::disable_traffic();
                } else if !starting {
                    apps::enable_traffic();
                }
            }),
        ));
        match s.traffic {
            Traffic::Declined => d = d.child(note(tr("Administrator permission was declined; showing connections only."))),
            Traffic::Failed => d = d.child(note(tr("Traffic per app could not be started; showing connections only."))),
            _ => {}
        }
        if !s.sampled {
            return d.child(note(tr("Reading connections…")));
        }
        if s.apps.is_empty() {
            return d.child(note(tr("No program is using the network right now.")));
        }
        d = d.child(section(trf!("%d programs using the network", s.apps.len())));
        for a in s.apps.iter().take(80) {
            let pid = a.pid;
            let open = self.expanded.contains(&pid);
            let mut parts = Vec::new();
            if a.tcp > 0 {
                parts.push(trf!("%d connections", a.tcp));
            }
            if a.udp > 0 {
                parts.push(trf!("%d UDP", a.udp));
            }
            if !a.file.is_empty() && !a.name.eq_ignore_ascii_case(a.file.trim_end_matches(".exe")) {
                parts.push(a.file.clone());
            }
            let detail = parts.join("  ·  ");
            let ic = self.icon_for(&a.exe, cx);
            let icon_el = match ic {
                Some(img_src) => img(ImageSource::Render(img_src)).size(px(20.)).flex_none().into_any_element(),
                None => div().size(px(20.)).flex_none().flex().items_center().justify_center().child(icon("globe", 14., MUTED)).into_any_element(),
            };
            let right = match a.rate {
                // Fixed-width column: the name column never jumps when a rate changes.
                Some((rx, tx)) => div()
                    .w(px(176.))
                    .flex_none()
                    .flex()
                    .flex_col()
                    .items_end()
                    .child(value_text(format!("↓ {}  ↑ {}", fmt::rate(rx), fmt::rate(tx)), 12.5, FG))
                    .child(value_text(tf!("Total %ls", fmt::bytes((a.total.0 + a.total.1) as u64)), 11., MUTED)),
                None => div().w(px(176.)).flex_none(),
            };
            d = d.child(
                row_shell(SharedString::from(format!("app-{pid}")))
                    .cursor_pointer()
                    .child(icon_el)
                    .child(text_col(a.name.clone(), detail))
                    .child(right)
                    .child(icon("chevron", 12., MUTED))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if !v.expanded.remove(&pid) {
                            v.expanded.insert(pid);
                        }
                        cx.notify();
                    })),
            );
            if open {
                let mut list = div().flex().flex_col().pb(px(6.)).when(i18n::rtl(), |d| d.pr(px(40.))).when(!i18n::rtl(), |d| d.pl(px(40.)));
                for (i, c) in a.conns.iter().take(40).enumerate() {
                    let (title, detail) = match (c.proto, c.remote) {
                        (Proto::Tcp, Some(r)) => {
                            let host = conns::host_name(r.ip());
                            let title = host.unwrap_or_else(|| r.ip().to_string());
                            (title, format!("TCP  ·  {}  ·  {}", r, tr(conns::state_name(c.state))))
                        }
                        _ => (trf!("UDP port %d", c.local.port()), format!("UDP  ·  {}", c.local)),
                    };
                    list = list.child(
                        hrow()
                            .id(SharedString::from(format!("conn-{pid}-{i}")))
                            .gap(px(8.))
                            .py(px(3.))
                            .child(div().flex_1().min_w_0().child(text_col(title, detail))),
                    );
                }
                if a.conns.len() > 40 {
                    list = list.child(note(trf!("and %d more", a.conns.len() - 40)));
                }
                d = d.child(list);
            }
        }
        d.child(note(tr("UDP endpoints have no remote address in Windows, so only TCP connections show who a program talks to.")))
    }

    // ---- Speed test -----------------------------------------------------------------------------

    fn speed(&mut self, cx: &mut Context<Self>) -> Div {
        let s = speedtest::snapshot();
        let running = s.running();
        let cur = s.current.clone().unwrap_or_default();
        let val = |x: f64, live: bool| if live { "…".to_string() } else if x > 0.0 { fmt::mbps(x) } else { "—".into() };
        let has = s.current.is_some();
        let lat = if cur.latency > 0.0 { fmt::ms(cur.latency) } else if s.phase == Phase::Latency && s.live > 0.0 { fmt::ms(s.live) } else { "—".into() };
        let jit = if cur.latency > 0.0 { fmt::ms(cur.jitter) } else { "—".into() };
        let down = if s.phase == Phase::Download { fmt::mbps(s.live) } else { val(cur.down, false) };
        let up = if s.phase == Phase::Upload { fmt::mbps(s.live) } else { val(cur.up, false) };
        let mut d = div().flex().flex_col().gap(px(10.));
        let status = if running {
            tr(s.phase.label())
        } else if !s.error.is_empty() {
            tr(&s.error)
        } else if has {
            if cur.colo.is_empty() {
                tr("Done")
            } else {
                trf!("Done  ·  Cloudflare server %ls", cur.colo)
            }
        } else {
            tr("Measures download, upload, latency and jitter against Cloudflare in about 10 seconds.")
        };
        d = d
            .child(
                card()
                    .gap(px(10.))
                    .child(
                        hrow()
                            .gap(px(10.))
                            .child(div().flex_1().min_w_0().text_size(px(12.5)).text_color(rgb(if s.error.is_empty() || running { FG } else { REC })).child(v(status)))
                            .child(if running {
                                button("sp-cancel", tr("Cancel")).on_click(|_, _, _| speedtest::cancel())
                            } else {
                                primary_button("sp-start", if has { tr("Run again") } else { tr("Start") }).on_click(cx.listener(|_, _, _, cx| {
                                    let o = overview::snapshot();
                                    let name = o.active_adapter().map(|a| a.name.clone()).unwrap_or_default();
                                    speedtest::start(name);
                                    cx.notify();
                                }))
                            }),
                    )
                    .child(bar(s.progress, ZOOM)),
            )
            .child(
                even_grid(self.cols4)
                    .child(tile(tr("Download"), down, ZOOM))
                    .child(tile(tr("Upload"), up, CLIP))
                    .child(tile(tr("Latency"), lat, FG))
                    .child(tile(tr("Jitter"), jit, FG)),
            )
            .child(note(tr("Uses a few hundred megabytes on fast connections. Results depend on Wi-Fi signal and other programs downloading at the same time.")));
        d = d.child(
            hrow()
                .justify_between()
                .child(section(tr("History")))
                .when(!s.history.is_empty() && !running, |r| r.child(button("sp-clear", tr("Clear history")).on_click(|_, _, _| speedtest::clear_history()))),
        );
        if s.history.is_empty() {
            d = d.child(note(tr("No tests yet.")));
        }
        for (i, h) in s.history.iter().take(20).enumerate() {
            let detail = [fmt::local_time(h.time), h.adapter.clone(), h.colo.clone()].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("  ·  ");
            d = d.child(
                row_shell(SharedString::from(format!("hist-{i}")))
                    .child(text_col(format!("↓ {}   ↑ {}", fmt::mbps(h.down), fmt::mbps(h.up)), detail))
                    .child(tabular(div()).flex_none().whitespace_nowrap().text_size(px(12.)).text_color(rgb(MUTED)).child(v(format!("{}  ±{}", fmt::ms(h.latency), fmt::ms(h.jitter))))),
            );
        }
        d
    }

    // ---- DNS ------------------------------------------------------------------------------------

    fn custom_config(&mut self, cx: &mut Context<Self>) -> Result<Config, String> {
        let t4 = self.dns4.read(cx).text().to_owned();
        let t6 = self.dns6.read(cx).text().to_owned();
        let v4 = dns::parse_list(&t4, false).map_err(|bad| trf!("Not an IPv4 address: %ls", bad))?;
        let v6 = dns::parse_list(&t6, true).map_err(|bad| trf!("Not an IPv6 address: %ls", bad))?;
        if v4.is_none() && v6.is_none() {
            return Err(tr("Type at least one DNS server"));
        }
        Ok(Config { v4, v6 })
    }

    fn dns(&mut self, cx: &mut Context<Self>) -> Div {
        overview::keep();
        let o = overview::snapshot();
        let st = dns::snapshot();
        let pick = kinora_net::adapters::pickable(&o.adapters);
        let mut d = div().flex().flex_col().gap(px(6.));
        if pick.is_empty() {
            return d.child(note(tr("Reading adapters…")));
        }
        let luid = self.dns_luid.filter(|l| pick.iter().any(|&i| o.adapters[i].luid == *l)).or_else(|| o.active_adapter().map(|a| a.luid)).unwrap_or(o.adapters[pick[0]].luid);
        if self.dns_loaded != Some(luid) {
            self.dns_loaded = Some(luid);
            dns::load(luid);
        }
        let Some(adapter) = o.adapters.iter().find(|a| a.luid == luid).cloned() else { return d };
        // adapter chips
        let mut chips = hrow().gap(px(6.)).flex_wrap();
        for &i in &pick {
            let a = &o.adapters[i];
            let l = a.luid;
            chips = chips.child(chip(SharedString::from(format!("dns-ad-{l}")), a.name.clone(), l == luid).on_click(cx.listener(move |v, _, _, cx| {
                v.dns_luid = Some(l);
                v.dns_choice = "";
                cx.notify();
            })));
        }
        d = d.child(section(tr("Adapter"))).child(chips);
        // current
        let configured = st.current.as_ref().filter(|(l, _)| *l == luid).map(|(_, c)| c.clone());
        let now_text = match &configured {
            None => tr("Reading…"),
            Some(c) if c.v4.is_none() && c.v6.is_none() => tr("Automatic (DHCP)"),
            Some(c) => c.describe().replace("IPv4 automatic", &tr("IPv4 automatic")),
        };
        d = d.child(card().mt(px(8.)).child(info_row("dns-now", "Configured", now_text)).child(info_row("dns-use", "In use", adapter.dns.join(", "))));
        // presets
        let cur_id = configured.as_ref().map(|c| c.preset_id()).unwrap_or("");
        let choice = if self.dns_choice.is_empty() { cur_id } else { self.dns_choice };
        d = d.child(section(tr("DNS servers")));
        for p in PRESETS {
            let id = p.id;
            let sel = choice == id;
            let servers = if p.v4.is_empty() { tr(p.hint) } else { format!("{}  ·  {}", tr(p.hint), p.v4.join(", ")) };
            let name = if id == "auto" { tr(p.name) } else { p.name.to_string() };
            d = d.child(
                row_shell(SharedString::from(format!("dns-p-{id}")))
                    .cursor_pointer()
                    .when(sel, |r| r.bg(rgb(RAISE2)))
                    .child(radio(sel))
                    .child(text_col(name, servers))
                    .when(cur_id == id, |r| r.child(div().flex_none().text_size(px(11.)).text_color(rgb(OK)).child(t("Current"))))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.dns_choice = id;
                        v.dns_error.clear();
                        cx.notify();
                    })),
            );
        }
        let custom_sel = choice == "custom";
        d = d.child(
            row_shell("dns-p-custom")
                .cursor_pointer()
                .when(custom_sel, |r| r.bg(rgb(RAISE2)))
                .child(radio(custom_sel))
                .child(text_col(tr("Custom"), tr("Your own servers")))
                .when(cur_id == "custom", |r| r.child(div().flex_none().text_size(px(11.)).text_color(rgb(OK)).child(t("Current"))))
                .on_click(cx.listener(|v, _, _, cx| {
                    v.dns_choice = "custom";
                    cx.notify();
                })),
        );
        if custom_sel {
            if self.dns4.read(cx).text().is_empty() && self.dns6.read(cx).text().is_empty() {
                if let Some(c) = configured.as_ref().filter(|c| c.preset_id() == "custom") {
                    let (a, b) = (c.v4.clone().unwrap_or_default().join(", "), c.v6.clone().unwrap_or_default().join(", "));
                    self.dns4.update(cx, |f, cx| f.set_text(a, cx));
                    self.dns6.update(cx, |f, cx| f.set_text(b, cx));
                }
            }
            d = d
                .child(label_row("dns-c4", tr("IPv4"), "", div().w(px(260.)).child(self.dns4.clone())))
                .child(label_row("dns-c6", tr("IPv6 (optional)"), "", div().w(px(260.)).child(self.dns6.clone())));
        }
        if !self.dns_error.is_empty() {
            d = d.child(div().text_size(px(12.)).text_color(rgb(REC)).child(v(self.dns_error.clone())));
        }
        // actions
        let busy = st.busy;
        let changed = !choice.is_empty() && (choice != cur_id || choice == "custom");
        let last = dns::last_change(luid);
        let mut actions = hrow().gap(px(8.)).pt(px(8.)).flex_wrap();
        let name = adapter.name.clone();
        let before = configured.clone().unwrap_or_default();
        actions = actions.child(disabled(primary_button("dns-apply", tr("Apply")), busy || !changed).on_click(cx.listener(move |v, _, window, cx| {
            if busy || !changed {
                return;
            }
            let cfg = if choice == "custom" {
                match v.custom_config(cx) {
                    Ok(c) => c,
                    Err(e) => {
                        v.dns_error = e;
                        cx.notify();
                        return;
                    }
                }
            } else {
                match PRESETS.iter().find(|p| p.id == choice) {
                    Some(p) => Config::from_preset(p),
                    None => return,
                }
            };
            v.dns_error.clear();
            let detail = format!(
                "{}\n{}\n\n{}",
                trf!("Now: %ls", describe(&before)),
                trf!("New: %ls", describe(&cfg)),
                tr("Needs one administrator prompt. The change is recorded and can be undone here.")
            );
            let (name2, l) = (name.clone(), luid);
            confirm(window, cx, trf!("Change the DNS servers of %ls?", name), detail, tr("Change"), move || dns::apply(l, name2, cfg));
        })));
        if let Some(ch) = last.clone() {
            let name = adapter.name.clone();
            actions = actions.child(disabled(button("dns-revert", tr("Undo last change")), busy).on_click(cx.listener(move |_, _, window, cx| {
                if busy {
                    return;
                }
                let detail = format!("{}\n\n{}", trf!("Back to: %ls", describe(&ch.before)), tr("Needs one administrator prompt."));
                let l = luid;
                confirm(window, cx, trf!("Undo the DNS change on %ls?", name), detail, tr("Undo"), move || dns::revert(l));
            })));
        }
        actions = actions.child(div().flex_1()).child(button("dns-flush", tr("Flush DNS cache")).on_click(|_, _, _| dns::flush_ui()));
        d = d.child(actions);
        if busy {
            d = d.child(note(tr("Waiting for the administrator prompt…")));
        } else if !st.status.is_empty() {
            d = d.child(div().pt(px(4.)).text_size(px(12.)).text_color(rgb(if st.failed { REC } else { OK })).child(t(&st.status)));
        }
        // journal
        let j: Vec<_> = dns::journal().into_iter().rev().take(6).collect();
        if !j.is_empty() {
            d = d.child(section(tr("Recorded changes")));
            for (i, c) in j.iter().enumerate() {
                let title = format!("{}  →  {}", describe(&c.before), describe(&c.after));
                let mut detail = format!("{}  ·  {}", fmt::local_time(c.time), c.adapter);
                if c.reverted {
                    detail = format!("{detail}  ·  {}", tr("undone"));
                }
                d = d.child(row_shell(SharedString::from(format!("dns-j-{i}"))).when(c.reverted, |r| r.opacity(0.55)).child(text_col(title, detail)));
            }
        }
        d
    }

    // ---- Game ping --------------------------------------------------------------------------------

    fn add_host(&mut self, cx: &mut Context<Self>) {
        let text = self.host.read(cx).text().trim().to_owned();
        if text.is_empty() {
            return;
        }
        if ping::add_custom(&text) {
            self.host_error = false;
            self.host.update(cx, |f, cx| f.set_text(String::new(), cx));
        } else {
            self.host_error = true;
        }
        cx.notify();
    }

    fn load_procs(&mut self, cx: &mut Context<Self>) {
        if self.procs_loading {
            return;
        }
        self.procs_loading = true;
        cx.spawn(async move |this, cx| {
            let list = cx.background_executor().spawn(async move { apps::processes() }).await;
            let _ = this.update(cx, |v, cx| {
                v.procs = list;
                v.procs_loading = false;
                // Pre-select the game Game Mode is running, if any.
                if v.proc_sel.is_none() {
                    if let Some(g) = kinora_game::api::status().game {
                        if let Some(p) = v.procs.iter().find(|p| p.0 == g.pid) {
                            let sel = (p.0, p.1.clone());
                            v.select_proc(sel, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn select_proc(&mut self, sel: (u32, String), cx: &mut Context<Self>) {
        let pid = sel.0;
        self.proc_sel = Some(sel);
        self.endpoints = None;
        cx.spawn(async move |this, cx| {
            let e = cx.background_executor().spawn(async move { apps::endpoints_of(pid) }).await;
            let _ = this.update(cx, |v, cx| {
                if v.proc_sel.as_ref().map(|p| p.0) == Some(pid) {
                    v.endpoints = Some(e);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn ping(&mut self, cx: &mut Context<Self>) -> Div {
        ping::keep();
        let sel = ping::selected();
        let series = ping::series();
        let mut d = div().flex().flex_col().gap(px(6.));
        // targets
        let all = ping::targets();
        for (group, title) in [(PGroup::Riot, "Valorant / Riot regions (approximate)"), (PGroup::Reference, "Reference"), (PGroup::Custom, "Custom")] {
            let items: Vec<_> = all.iter().filter(|t| t.group == group).collect();
            if items.is_empty() {
                continue;
            }
            let mut chips = hrow().gap(px(6.)).flex_wrap();
            for tg in items {
                let id = tg.id.clone();
                let on = sel.contains(&id);
                let label = if group == PGroup::Custom { tg.label.clone() } else { tr(&tg.label) };
                let ci = series.iter().position(|s| s.target.id == id);
                let mut c = chip(SharedString::from(format!("pt-{id}")), label, on).on_click(move |_, _, _| ping::toggle(&id));
                if let (true, Some(i)) = (on, ci) {
                    c = c.child(dot(SERIES_COLORS[i % SERIES_COLORS.len()]));
                }
                chips = chips.child(c.flex().gap(px(6.)).items_center());
                if group == PGroup::Custom {
                    let h = tg.host.clone();
                    chips = chips.child(icon_button(SharedString::from(format!("pt-x-{}", tg.id)), "x", 10.).on_click(move |_, _, _| ping::remove_custom(&h)));
                }
            }
            d = d.child(section(tr(title))).child(chips);
        }
        d = d.child(
            hrow()
                .gap(px(8.))
                .pt(px(6.))
                .child(div().w(px(260.)).child(self.host.clone()))
                .child(button("pt-add", tr("Add host")).on_click(cx.listener(|v, _, _, cx| v.add_host(cx)))),
        );
        if self.host_error {
            d = d.child(div().text_size(px(12.)).text_color(rgb(REC)).child(t("Not a valid host name or IP address")));
        }
        // graph + stats
        let lines: Vec<(Vec<Option<f32>>, u32)> = series.iter().enumerate().map(|(i, s)| (s.samples.iter().copied().collect(), SERIES_COLORS[i % SERIES_COLORS.len()])).collect();
        d = d.child(div().pt(px(10.)).child(chart(lines, ping::HISTORY, 50.0, |m| format!("{m:.0} ms"), 170.)));
        if series.is_empty() {
            d = d.child(note(if sel.is_empty() { tr("Pick one or more targets above.") } else { tr("Starting…") }));
        }
        let head = |s: &str| div().w(px(62.)).flex_none().text_size(px(11.)).text_color(rgb(MUTED)).child(t(s));
        if !series.is_empty() {
            d = d.child(
                hrow()
                    .gap(px(6.))
                    .px(px(10.))
                    .pt(px(8.))
                    .child(div().flex_1())
                    .child(head("Now"))
                    .child(head("Average"))
                    .child(head("Min"))
                    .child(head("Max"))
                    .child(head("Jitter"))
                    .child(head("Loss")),
            );
        }
        for (i, s) in series.iter().enumerate() {
            let st = s.stats();
            let cell = |x: String| tabular(div()).w(px(62.)).flex_none().whitespace_nowrap().overflow_hidden().text_size(px(12.5)).text_color(rgb(FG)).child(x);
            let ms = |x: f32| if st.received > 0 { fmt::ms(x as f64) } else { "—".into() };
            let label = if s.target.group == PGroup::Custom { s.target.label.clone() } else { tr(&s.target.label) };
            let mut detail = s.pinger.addr.map(|a| a.to_string()).unwrap_or_default();
            if s.pinger.tcp {
                detail = format!("{detail}  ·  {}", tr("TCP (host ignores ping)"));
            }
            if s.unresolved {
                detail = tr("Host not found");
            }
            let now = match st.last {
                Some(x) => fmt::ms(x as f64),
                None if st.sent > 0 => tr("lost"),
                None => "…".into(),
            };
            d = d.child(
                row_shell(SharedString::from(format!("ps-{i}")))
                    .gap(px(6.))
                    .child(dot(SERIES_COLORS[i % SERIES_COLORS.len()]))
                    .child(text_col(label, detail))
                    .child(cell(now))
                    .child(cell(ms(st.avg)))
                    .child(cell(ms(st.min)))
                    .child(cell(ms(st.max)))
                    .child(cell(if st.received > 1 { fmt::ms(st.jitter as f64) } else { "—".into() }))
                    .child(tabular(div()).w(px(62.)).flex_none().whitespace_nowrap().text_size(px(12.5)).text_color(rgb(if st.loss > 0.0 { REC } else { FG })).child(format!("{:.0}%", st.loss))),
            );
        }
        if !series.is_empty() {
            d = d.child(hrow().child(div().flex_1()).child(button("ps-reset", tr("Reset")).on_click(|_, _, _| ping::reset())));
        }
        // game server
        d = d.child(section(tr("Current game server")));
        d = d.child(note(tr(
            "Games send their gameplay over UDP, and Windows does not record where UDP packets go, so Kinora cannot see the game server itself. Pick the game below to see the servers it talks to over TCP (lobby, matchmaking, chat) and ping them.",
        )));
        if self.procs.is_empty() {
            d = d.child(hrow().child(button("gs-load", if self.procs_loading { tr("Loading…") } else { tr("Choose the game") }).on_click(cx.listener(|v, _, _, cx| v.load_procs(cx)))));
        } else {
            let mut chips = hrow().gap(px(6.)).flex_wrap();
            for (pid, name, _) in self.procs.iter().take(24) {
                let sel = (*pid, name.clone());
                let on = self.proc_sel.as_ref().map(|p| p.0) == Some(*pid);
                chips = chips.child(chip(SharedString::from(format!("gs-p-{pid}")), name.clone(), on).on_click(cx.listener(move |v, _, _, cx| {
                    v.select_proc(sel.clone(), cx);
                    cx.notify();
                })));
            }
            chips = chips.child(icon_button("gs-refresh", "refresh", 12.).on_click(cx.listener(|v, _, _, cx| {
                v.procs.clear();
                v.load_procs(cx);
                if let Some(sel) = v.proc_sel.clone() {
                    v.select_proc(sel, cx);
                }
            })));
            d = d.child(chips);
        }
        if let (Some((_, name)), Some((tcp, udp))) = (self.proc_sel.clone(), self.endpoints.clone()) {
            d = d.child(note(trf!("%ls: %d TCP servers, %d UDP endpoints (remote address unknown)", name, tcp.len(), udp)));
            for (i, r) in tcp.iter().take(16).enumerate() {
                let ip = r.ip();
                let host = conns::host_name(ip).unwrap_or_default();
                let title = if host.is_empty() { r.to_string() } else { host };
                let ip_s = ip.to_string();
                d = d.child(
                    row_shell(SharedString::from(format!("gs-e-{i}")))
                        .child(text_col(title, r.to_string()))
                        .child(button(SharedString::from(format!("gs-ping-{i}")), tr("Ping")).on_click(move |_, _, _| {
                            ping::add_custom(&ip_s);
                        })),
                );
            }
        }
        d
    }
}

fn radio(on: bool) -> Div {
    div()
        .size(px(16.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(rgb(if on { ZOOM } else { FAINT }))
        .when(on, |d| d.child(div().size(px(8.)).rounded_full().bg(rgb(ZOOM))))
}

/// Translated description of a DNS configuration.
fn describe(c: &Config) -> String {
    if c.v4.is_none() && c.v6.is_none() {
        return tr("Automatic (DHCP)");
    }
    let name = match c.preset_id() {
        "custom" | "auto" => String::new(),
        id => PRESETS.iter().find(|p| p.id == id).map(|p| format!("{} — ", p.name)).unwrap_or_default(),
    };
    format!("{name}{}", c.describe().replace("IPv4 automatic", &tr("IPv4 automatic")))
}

impl Render for NetView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.last_render = Instant::now();
        self.cols4 = grid_cols_for(content_width(window), 130., 4);
        let mut tab_row = hrow().gap(px(6.)).flex_wrap();
        for (i, name) in TABS.iter().enumerate() {
            tab_row = tab_row.child(chip(SharedString::from(format!("tab-{i}")), tr(name), self.tab == i).on_click(cx.listener(move |v, _, _, cx| {
                v.tab = i;
                cx.notify();
            })));
        }
        let body = match self.tab {
            0 => self.overview(cx),
            1 => self.apps(cx),
            2 => self.speed(cx),
            3 => self.dns(cx),
            _ => self.ping(cx),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(SP_GAP))
            .p(px(SP_PAGE))
            .font_family(ui_font())
            .child(
                hrow()
                    .justify_between()
                    .gap(px(10.))
                    .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t("Network")))
                    .child(tab_row),
            )
            .child(div().id("net-body").flex_1().min_h_0().overflow_y_scroll().child(body))
    }
}
