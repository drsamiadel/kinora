//! Send to phone: the hub page (pick / drop files, receive from the phone, network and firewall
//! status) and the session window (QR code, address, countdown, files, received files). The
//! server lives in the window: closing it stops sharing. Logic in `kinora_share`.
//!
//! Tool id: `send:<path|path…>` (Explorer menu).

use super::{Group, ToolInfo};
use crate::rtl_text::{para, t, tf, v};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_share::firewall::{self, Verdict};
use kinora_share::http::human_size;
use kinora_share::net::{self, Category, Lan};
use kinora_share::{qr, server::StopReason, Server};
use kinora_shell_core::{i18n, services, settings, tr, trf};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub const INFO: ToolInfo = ToolInfo { id: "share", title: "Send to phone", icon: "phone", group: Group::Productivity };

pub fn view(_window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| ShareTool { checks: cx.new(ShareChecks::new) }).into()
}

fn rtl() -> bool {
    i18n::rtl()
}

fn hrow() -> Div {
    let d = div().flex().items_center();
    if rtl() {
        d.flex_row_reverse()
    } else {
        d.flex_row()
    }
}

fn section(title: SharedString) -> Div {
    panel_card()
        .gap(px(10.))
        .child(crate::anchor::mark(div(), &title).w_full().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).when(rtl(), |d| d.text_right()).child(title))
}

fn muted(text: String) -> Div {
    div().w_full().text_size(px(12.)).text_color(rgb(MUTED)).when(rtl(), |d| d.text_right()).child(para(text))
}

fn category_label(c: Option<Category>) -> String {
    match c {
        Some(Category::Public) => tr("Public network"),
        Some(Category::Private) => tr("Private network"),
        Some(Category::Domain) => tr("Work network"),
        None => tr("Unknown network type"),
    }
}

fn verdict_text(v: Verdict) -> (String, u32) {
    match v {
        Verdict::Open => (tr("Windows Firewall lets phones connect to Kinora."), OK),
        Verdict::NeedsRule => (tr("Windows Firewall will probably block the phone. Allow Kinora on private networks (one administrator prompt)."), 0xffb020),
        Verdict::Blocked => (tr("Windows Firewall blocks Kinora. Allow Kinora on private networks (one administrator prompt), or check the firewall's \"Block all incoming connections\" option."), REC),
        Verdict::Unknown => (tr("Could not read the Windows Firewall settings."), MUTED),
    }
}

/// Firewall verdict for a network (worker thread: COM).
fn check_firewall(lan: Option<&Lan>) -> (Verdict, bool) {
    let public = lan.is_some_and(Lan::is_public);
    (firewall::verdict(firewall::state(public).as_ref()), firewall::has_our_rule())
}

// ================================================================================================
// Hub page
// ================================================================================================

pub struct ShareTool {
    checks: Entity<ShareChecks>,
}

fn pick_files_and_share(cx: &mut App) {
    let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true, prompt: Some(t("Send to phone")) });
    cx.spawn(async move |cx| {
        if let Ok(Ok(Some(paths))) = rx.await {
            if !paths.is_empty() {
                let _ = cx.update(|cx| open_session(cx, paths, None));
            }
        }
    })
    .detach();
}

impl Render for ShareTool {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // Drop zone: inner padding on every side, content centred, never touching the dashed edge.
        let drop_zone = div()
            .id("share-drop")
            .w_full()
            .min_h(px(180.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(SP_GAP))
            .px(px(SP_PAGE))
            .py(px(SP_PAGE + 4.))
            .rounded(px(R_CARD))
            .border_2()
            .border_dashed()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .drag_over::<ExternalPaths>(|s, _, _, _| s.border_color(rgb(ZOOM)).bg(rgb(RAISE)))
            .on_drop(|paths: &ExternalPaths, _, cx| {
                let p: Vec<PathBuf> = paths.paths().to_vec();
                if !p.is_empty() {
                    open_session(cx, p, None);
                }
            })
            .child(icon("phone", 30., MUTED))
            .child(div().w_full().text_center().text_size(px(13.)).text_color(rgb(MUTED)).child(para(tr("Drop files here to send them to your phone"))))
            .child(
                hrow()
                    .flex_wrap()
                    .justify_center()
                    .gap(px(SP_ROW))
                    .child(primary_button("share-pick", t("Choose files…")).child(icon("folder", 13., BG)).on_click(|_, _, cx| pick_files_and_share(cx)))
                    .child(button("share-receive", t("Receive from phone")).on_click(|_, _, cx| open_session(cx, vec![], Some(true)))),
            );

        let page = page_column(window)
            .child(div().w_full().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).when(rtl(), |d| d.text_right()).child(t("Send to phone")))
            .child(muted(tr("Share files with a phone on the same Wi-Fi: scan the QR code and download them in the browser, no app or cable needed. Only the files you choose are shared, only on your local network, and sharing stops by itself.")))
            .child(drop_zone)
            .child(self.checks.clone())
            .child(muted(tr("The rule Kinora adds is narrow: kinora.exe only, TCP, devices on your local subnet, private networks only. You can remove it here at any time.")))
            .child(hrow().child(button("share-settings", t("Settings")).child(icon("gear", 13., FG)).on_click(|_, _, _| services::open_settings(kinora_share::PAGE))));
        div().id("share-tool").size_full().overflow_y_scroll().p(px(SP_PAGE)).font_family(ui_font()).child(page)
    }
}

// ================================================================================================
// Connection checklist (hub page and session window)
// ================================================================================================

/// State of one checklist line.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mark {
    Ok,
    Warn,
    Bad,
    Wait,
    Info,
}

/// Status icon of a checklist line: a dedicated, embedded status glyph per state (ok / warning /
/// failed / pending / info), coloured, 18 px. (The lines used to show generic tool icons in a
/// small grey disc — "phone" for info lines — which read as a letter at that size.)
fn mark_icon(m: Mark) -> AnyElement {
    let (name, color) = match m {
        Mark::Ok => ("status-ok", OK),
        Mark::Warn => ("status-warn", AMBER),
        Mark::Bad => ("status-fail", REC),
        Mark::Wait => ("status-pending", MUTED),
        Mark::Info => ("status-info", MUTED),
    };
    div().size(px(24.)).flex_none().flex().items_center().justify_center().child(icon(name, 18., color)).into_any_element()
}

const AMBER: u32 = 0xffb020;

/// Live checklist of what a phone needs to reach the share: (a) network type, (b) firewall,
/// (c) server listening + a test from this PC, (d) phone on the same network. Re-checked every
/// few seconds while shown, and after every fix.
pub struct ShareChecks {
    /// `None` = checking; `Some(None)` = no LAN.
    lan: Option<Option<Lan>>,
    fw: Option<Verdict>,
    has_rule: bool,
    loading: bool,
    /// An elevated helper is running.
    busy: bool,
    /// Result of the last fix (text, ok).
    note: Option<(String, bool)>,
    /// Session only: the address the server is bound to (checks follow that adapter).
    pin_ip: Option<std::net::Ipv4Addr>,
    /// Session only: share URL and the self-test result (`None` = testing).
    server: Option<(String, Option<Result<(), String>>)>,
    /// Session only: phones that opened the page.
    phones: Vec<std::net::Ipv4Addr>,
    last_render: std::time::Instant,
}

impl ShareChecks {
    fn new(cx: &mut Context<Self>) -> Self {
        let mut c = ShareChecks {
            lan: None,
            fw: None,
            has_rule: false,
            loading: false,
            busy: false,
            note: None,
            pin_ip: None,
            server: None,
            phones: Vec::new(),
            last_render: std::time::Instant::now(),
        };
        c.reload(cx);
        // Live: re-check every 6 s while the checklist is on screen.
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(6)).await;
            let alive = this.update(cx, |c, cx| {
                if c.last_render.elapsed() < Duration::from_secs(3) && !c.busy {
                    c.reload(cx);
                }
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();
        c
    }

    /// The adapter in use (after the first check).
    fn lan(&self) -> Option<&Lan> {
        self.lan.as_ref().and_then(Option::as_ref)
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        let pin = self.pin_ip;
        cx.spawn(async move |this, cx| {
            let (lan, fw, rule) = cx
                .background_executor()
                .spawn(async move {
                    let lan = match pin {
                        Some(ip) => net::adapters().into_iter().find(|l| l.ip == ip),
                        None => net::best(),
                    };
                    let (fw, rule) = check_firewall(lan.as_ref());
                    (lan, fw, rule)
                })
                .await;
            let _ = this.update(cx, |c, cx| {
                c.lan = Some(lan);
                c.fw = Some(fw);
                c.has_rule = rule;
                c.loading = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// Session: the server runs at `url` on `ip`; test it from this PC.
    fn set_server(&mut self, ip: std::net::Ipv4Addr, url: String, cx: &mut Context<Self>) {
        self.pin_ip = Some(ip);
        self.server = Some((url, None));
        self.self_test(cx);
        self.reload(cx);
    }

    fn self_test(&mut self, cx: &mut Context<Self>) {
        let Some((url, res)) = self.server.as_mut() else { return };
        *res = None;
        let url = url.clone();
        cx.spawn(async move |this, cx| {
            let r = cx.background_executor().spawn(async move { kinora_share::server::self_test(&url) }).await;
            let _ = this.update(cx, |c, cx| {
                if let Some((_, res)) = c.server.as_mut() {
                    *res = Some(r);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn set_phones(&mut self, phones: Vec<std::net::Ipv4Addr>, cx: &mut Context<Self>) {
        let me = self.pin_ip;
        let phones: Vec<_> = phones.into_iter().filter(|p| !p.is_loopback() && Some(*p) != me).collect();
        if phones != self.phones {
            self.phones = phones;
            cx.notify();
        }
    }

    /// Run an elevated helper on a worker, show its result, re-check.
    fn run_helper(&mut self, ok_text: &'static str, job: impl FnOnce() -> Result<(), String> + Send + 'static, cx: &mut Context<Self>) {
        self.busy = true;
        self.note = None;
        cx.spawn(async move |this, cx| {
            let r = cx.background_executor().spawn(async move { job() }).await;
            // Windows applies a network-type change a moment later.
            cx.background_executor().timer(Duration::from_millis(800)).await;
            let _ = this.update(cx, |c, cx| {
                c.busy = false;
                c.note = Some(match r {
                    Ok(()) => (tr(ok_text), true),
                    Err(e) => (tr(&e), false),
                });
                c.reload(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Ask in a Windows dialog, then run `then` on "yes".
    fn confirm(&self, window: &mut Window, cx: &mut Context<Self>, msg: String, detail: String, yes: String, then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static) {
        let rx = window.prompt(PromptLevel::Warning, &msg, Some(&detail), &[PromptButton::ok(yes), PromptButton::cancel(tr("Cancel"))], cx);
        cx.spawn(async move |this, cx| {
            if let Ok(0) = rx.await {
                let _ = this.update(cx, |c, cx| then(c, cx));
            }
        })
        .detach();
    }

    fn make_private(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(l) = self.lan().cloned() else { return };
        self.confirm(
            window,
            cx,
            trf!("Make \"%ls\" a Private network?", l.name),
            tr("Do this only for your home or another network you trust. Windows then lets devices on it find this PC and connect to apps you allow. One administrator prompt follows."),
            tr("Make it Private"),
            move |c, cx| {
                let guid = l.guid.clone();
                c.run_helper("This network is now Private.", move || firewall::request_private(&guid), cx);
            },
        );
    }

    fn allow_public(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm(
            window,
            cx,
            tr("Allow Kinora on public networks too?"),
            tr("Phones on a Public network (café, hotel, airport) could then reach a running share if they get its link. The rule stays limited to kinora.exe and your local subnet; remove it here when you are done. One administrator prompt follows."),
            tr("Allow on public networks"),
            |c, cx| c.run_helper("Firewall rule added for private and public networks.", firewall::request_public, cx),
        );
    }

    fn line(id: &'static str, mark: Mark, title: &str, detail: impl Into<SharedString>, actions: Option<Div>) -> Stateful<Div> {
        let r = rtl();
        let detail: SharedString = detail.into();
        hrow()
            .id(id)
            .w_full()
            .items_start()
            .gap(px(SP_GAP))
            .py(px(6.))
            .child(mark_icon(mark))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .when(r, |d| d.items_end())
                    .child(div().w_full().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(rgb(FG)).when(r, |d| d.text_right()).child(t(title)))
                    .when(!detail.is_empty(), |d| {
                        d.child(div().w_full().text_size(px(12.)).text_color(rgb(if mark == Mark::Bad { REC } else { MUTED })).when(r, |d| d.text_right()).child(para(detail)))
                    })
                    .when_some(actions, |d, a| d.child(a.pt(px(2.)))),
            )
    }
}

impl Render for ShareChecks {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.last_render = std::time::Instant::now();
        let busy = self.busy;
        let actions = || hrow().flex_wrap().gap(px(SP_ROW));
        let lan = self.lan().cloned();
        let public = lan.as_ref().is_some_and(Lan::is_public);

        // (a) network type
        let net_line = match &self.lan {
            None => Self::line("chk-net", Mark::Wait, "Network type", tr("Checking the network…"), None),
            Some(None) => Self::line("chk-net", Mark::Bad, "Network type", tr("No local network found. Connect this PC to the same Wi-Fi as your phone."), None),
            Some(Some(l)) => {
                let head = format!("{} · {} · {}", l.name, l.ip, category_label(l.category));
                if l.is_public() {
                    let uri = l.settings_uri();
                    Self::line(
                        "chk-net",
                        Mark::Warn,
                        "Network type",
                        format!("{head}\n{}", tr("Windows treats this network as Public and blocks phones from connecting. If this is your home or another trusted network, make it Private.")),
                        Some(
                            actions()
                                .child(primary_button("chk-private", t("Make this network Private")).when(busy, |b| b.opacity(0.5)).on_click(cx.listener(move |c, _, window, cx| {
                                    if !c.busy {
                                        c.make_private(window, cx);
                                    }
                                })))
                                .child(button("chk-net-settings", t("Open network settings")).on_click(move |_, _, cx| cx.open_url(uri))),
                        ),
                    )
                } else {
                    Self::line("chk-net", Mark::Ok, "Network type", head, None)
                }
            }
        };

        // (b) firewall
        let fw_line = match self.fw {
            None => Self::line("chk-fw", Mark::Wait, "Windows Firewall", tr("Checking the firewall…"), None),
            Some(v) => {
                let (text, _) = verdict_text(v);
                let mark = match v {
                    Verdict::Open => Mark::Ok,
                    Verdict::NeedsRule => Mark::Warn,
                    Verdict::Blocked => Mark::Bad,
                    Verdict::Unknown => Mark::Info,
                };
                let text = if public && v != Verdict::Open {
                    format!(
                        "{text}\n{}",
                        tr("The rule Kinora adds is for private networks, so it does not help on a Public network: make the network Private (above), or allow Kinora on public networks too.")
                    )
                } else {
                    text
                };
                let mut a = actions();
                let mut any = false;
                if v != Verdict::Open {
                    any = true;
                    a = a.child(button("chk-fw-add", t("Allow Kinora on private networks")).when(busy, |b| b.opacity(0.5)).on_click(cx.listener(|c, _, _, cx| {
                        if !c.busy {
                            c.run_helper("Firewall rule added: phones on your private network can connect.", || firewall::request(true), cx);
                        }
                    })));
                    if public {
                        a = a.child(button("chk-fw-public", t("Allow on public networks too…")).when(busy, |b| b.opacity(0.5)).on_click(cx.listener(|c, _, window, cx| {
                            if !c.busy {
                                c.allow_public(window, cx);
                            }
                        })));
                    }
                }
                if self.has_rule {
                    any = true;
                    a = a.child(button("chk-fw-remove", t("Remove Kinora's firewall rule")).when(busy, |b| b.opacity(0.5)).on_click(cx.listener(|c, _, _, cx| {
                        if !c.busy {
                            c.run_helper("Kinora's firewall rule was removed.", || firewall::request(false), cx);
                        }
                    })));
                }
                Self::line("chk-fw", mark, "Windows Firewall", text, any.then_some(a))
            }
        };

        // (c) server
        let srv_line = match &self.server {
            None => Self::line(
                "chk-srv",
                Mark::Info,
                "Kinora's share server",
                tr("Starts when you share or receive files; Kinora then checks from this PC that it answers on the network address."),
                None,
            ),
            Some((url, None)) => Self::line("chk-srv", Mark::Wait, "Kinora's share server", tf!("Testing %ls …", url.clone()), None),
            Some((url, Some(Ok(())))) => Self::line("chk-srv", Mark::Ok, "Kinora's share server", tf!("Listening and answering at %ls", url.clone()), None),
            Some((_, Some(Err(e)))) => Self::line(
                "chk-srv",
                Mark::Bad,
                "Kinora's share server",
                tr(e),
                Some(actions().child(button("chk-srv-test", t("Test again")).on_click(cx.listener(|c, _, _, cx| c.self_test(cx))))),
            ),
        };

        // (d) phone
        let net_name = lan.as_ref().map(|l| l.name.clone()).unwrap_or_default();
        let phone_line = if !self.phones.is_empty() {
            let ips: Vec<String> = self.phones.iter().map(|p| p.to_string()).collect();
            Self::line("chk-phone", Mark::Ok, "Phone on the same network", tf!("Connected: %ls", ips.join(", ")), None)
        } else {
            Self::line(
                "chk-phone",
                Mark::Info,
                "Phone on the same network",
                trf!("Connect the phone to the same router as this PC (\"%ls\"), with mobile data off if the page does not open, then scan the code.", net_name),
                None,
            )
        };

        panel_card()
            .gap(px(2.))
            .child(
                hrow()
                    .w_full()
                    .gap(px(SP_ROW))
                    .pb(px(4.))
                    .child(div().flex_1().min_w_0().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(t("Before the phone can connect")))
                    .when(self.loading || busy, |d| d.child(div().flex_none().text_size(px(11.5)).text_color(rgb(FAINT)).child(t("Checking…"))))
                    .child(button("chk-again", t("Check again")).on_click(cx.listener(|c, _, _, cx| {
                        c.reload(cx);
                        c.self_test(cx);
                    }))),
            )
            .child(net_line)
            .child(fw_line)
            .child(srv_line)
            .child(phone_line)
            .when_some(self.note.clone(), |d, (n, ok)| {
                d.child(div().mt(px(4.)).px(px(12.)).py(px(8.)).rounded(px(8.)).bg(rgb(RAISE)).text_size(px(12.)).text_color(rgb(if ok { OK } else { REC })).when(rtl(), |d| d.text_right()).child(para(n)))
            })
    }
}

// ================================================================================================
// Session window
// ================================================================================================

struct Sessions(Option<WindowHandle<ShareWindow>>);
impl Global for Sessions {}

/// Share `paths` (and/or receive files when `upload` is `Some(true)`; `None` = the Settings
/// default). Reuses the open session window: new files are added to it.
pub fn open_session(cx: &mut App, paths: Vec<PathBuf>, upload: Option<bool>) {
    if let Some(h) = cx.try_global::<Sessions>().and_then(|s| s.0) {
        let ok = h
            .update(cx, |w, window, cx| {
                w.add(paths.clone(), cx);
                if upload == Some(true) {
                    w.set_upload(true, cx);
                }
                window.activate_window();
            })
            .is_ok();
        if ok {
            return;
        }
    }
    let upload = upload.unwrap_or_else(|| settings::get_bool(kinora_share::keys::UPLOAD, false));
    let bounds = Bounds::centered(None, size(px(460.), px(760.)), cx);
    let r = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions { title: Some(tr("Send to phone").into()), appears_transparent: true, traffic_light_position: NATIVE_WINDOW_BUTTONS.then(|| point(px(16.), px(16.))) }),
            window_min_size: Some(size(px(380.), px(520.))),
            app_id: Some("kinora".into()),
            ..Default::default()
        },
        move |window, cx| cx.new(|cx| ShareWindow::new(paths, upload, window, cx)),
    );
    match r {
        Ok(h) => {
            let _ = h.update(cx, |_, window, _| window.activate_window());
            cx.set_global(Sessions(Some(h)));
        }
        Err(e) => log::error!("share window: {e:#}"),
    }
}

/// `send:<path|path…>` from the Explorer menu.
pub fn open_request(cx: &mut App, id: &str) {
    let Some((_, paths)) = kinora_explorer::actions::split_tool_id(id) else { return };
    let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    if paths.is_empty() {
        crate::hub::open(cx, Some(INFO.id));
    } else {
        open_session(cx, paths, None);
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Phase {
    /// Looking for the network.
    Starting,
    /// The network is public: waiting for "share anyway".
    ConfirmPublic,
    /// Serving.
    Running,
    /// Stopped (time up) or failed.
    Stopped,
}

pub struct ShareWindow {
    phase: Phase,
    pending: Vec<PathBuf>,
    upload: bool,
    lan: Option<Lan>,
    server: Option<Server>,
    status: Option<kinora_share::Status>,
    qr: Option<Arc<RenderImage>>,
    error: Option<String>,
    note: Option<String>,
    checks: Entity<ShareChecks>,
}

impl ShareWindow {
    fn new(paths: Vec<PathBuf>, upload: bool, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let checks = cx.new(ShareChecks::new);
        let w = ShareWindow { phase: Phase::Starting, pending: paths, upload, lan: None, server: None, status: None, qr: None, error: None, note: None, checks };
        cx.spawn(async move |this, cx| {
            let lan = cx.background_executor().spawn(async move { net::best() }).await;
            let _ = this.update(cx, |w, cx| {
                match lan {
                    None => {
                        w.phase = Phase::Stopped;
                        w.error = Some(tr("No local network found. Connect this PC to the same Wi-Fi as your phone."));
                    }
                    Some(l) => {
                        let public = l.is_public();
                        w.lan = Some(l);
                        if public {
                            w.phase = Phase::ConfirmPublic;
                        } else {
                            w.start(cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        // Live status, once a second, only while this window exists.
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(1000)).await;
            let alive = this.update(cx, |w, cx| {
                if let Some(s) = &w.server {
                    let st = s.status();
                    if s.is_stopped() && w.phase == Phase::Running {
                        w.phase = Phase::Stopped;
                    }
                    let peers = st.peers.clone();
                    w.checks.update(cx, |c, cx| c.set_phones(peers, cx));
                    w.status = Some(st);
                    cx.notify();
                }
                // Waiting on a Public network and the user made it Private in the checklist:
                // start right away.
                if w.phase == Phase::ConfirmPublic {
                    let now = w.checks.read(cx).lan().cloned();
                    if let Some(l) = now.filter(|l| !l.is_public() && Some(l.ip) == w.lan.as_ref().map(|x| x.ip)) {
                        w.lan = Some(l);
                        w.start(cx);
                    }
                }
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();
        w
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let Some(lan) = self.lan.clone() else { return };
        let mut files = std::mem::take(&mut self.pending);
        if let Some(old) = self.server.take() {
            files.extend(old.files().into_iter().map(|f| f.path));
        }
        match Server::start(kinora_share::options(files, &lan, self.upload)) {
            Ok(s) => {
                self.qr = qr::render(s.url(), 8).and_then(|q| {
                    let buf = image::RgbaImage::from_raw(q.size, q.size, q.bgra)?;
                    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
                });
                self.status = Some(s.status());
                let (ip, url) = (lan.ip, s.url().to_owned());
                self.checks.update(cx, |c, cx| c.set_server(ip, url, cx));
                self.server = Some(s);
                self.phase = Phase::Running;
                self.error = None;
            }
            Err(e) => {
                self.phase = Phase::Stopped;
                self.error = Some(e);
            }
        }
        cx.notify();
    }

    fn add(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        match (&self.server, self.phase) {
            (Some(s), Phase::Running) => {
                s.add_files(&paths);
            }
            _ => self.pending.extend(paths),
        }
        cx.notify();
    }

    fn set_upload(&mut self, on: bool, cx: &mut Context<Self>) {
        self.upload = on;
        if let Some(s) = &self.server {
            s.set_upload(on);
        }
        cx.notify();
    }

    fn pick_more(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true, prompt: Some(t("Add files")) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |w, cx| w.add(paths, cx));
            }
        })
        .detach();
    }

    fn titlebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::titlebar::TitleDrag;
        hrow()
            .h(px(42.))
            .flex_none()
            .px(px(4.))
            .bg(rgb(PANEL))
            .child(
                hrow()
                    .gap(px(10.))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .px(px(12.))
                    .when(NATIVE_WINDOW_BUTTONS && !rtl(), |d| d.pl(px(TITLEBAR_PAD_LEFT)))
                    .title_drag()
                    .child(img(logo()).size(px(20.)))
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t("Send to phone"))),
            )
            .when(!NATIVE_WINDOW_BUTTONS, |d| {
                d.child(icon_button("sw-min", "minus", 14.).window_control_area(WindowControlArea::Min).on_click(cx.listener(|_, _, w, _| w.minimize_window())))
                    .child(icon_button("sw-close", "x", 14.).window_control_area(WindowControlArea::Close).on_click(cx.listener(|_, _, w, _| w.remove_window())))
            })
    }
}

fn clock(secs: u64) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}

impl Render for ShareWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = div().id("sw-body").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().gap(px(SP_GAP)).p(px(SP_PAGE));

        match self.phase {
            Phase::Starting => body = body.child(muted(tr("Starting…"))),
            Phase::ConfirmPublic => {
                let name = self.lan.as_ref().map(|l| l.name.clone()).unwrap_or_default();
                body = body
                    .child(
                        section(t("This is a public network"))
                            .child(div().w_full().text_size(px(12.5)).text_color(rgb(AMBER)).when(rtl(), |d| d.text_right()).child(para(trf!("Windows marks \"%ls\" as a Public network (café, hotel, airport). While sharing runs, anyone on this network who gets the link could download the files. Share only if you trust this network.", name))))
                            .child(muted(tr("At home, make the network Private below: sharing then starts by itself. \"Share anyway\" keeps it Public; Windows Firewall will then block the phone unless you also allow Kinora on public networks.")))
                            .child(
                                hrow()
                                    .gap(px(SP_ROW))
                                    .child(button("sw-public-cancel", t("Cancel")).on_click(cx.listener(|_, _, w, _| w.remove_window())))
                                    .child(primary_button("sw-public-ok", t("Share anyway")).on_click(cx.listener(|w, _, _, cx| w.start(cx)))),
                            ),
                    )
                    .child(self.checks.clone());
            }
            Phase::Stopped => {
                let msg = self.error.clone().unwrap_or_else(|| match self.status.as_ref().map(|s| s.reason) {
                    Some(StopReason::Expired) => tr("Sharing stopped: the time is up. The link no longer works."),
                    _ => tr("Sharing stopped."),
                });
                body = body.child(section(t("Not sharing")).child(muted(msg)).when(self.lan.is_some(), |d| {
                    d.child(hrow().child(primary_button("sw-restart", t("Share again")).on_click(cx.listener(|w, _, _, cx| w.start(cx)))))
                }));
            }
            Phase::Running => {}
        }

        if let (Phase::Running, Some(s)) = (self.phase, &self.server) {
            let st = self.status.clone().unwrap_or_default();
            let url = s.url().to_owned();
            let lan = self.lan.clone();
            let qr_box = div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(10.))
                .child(div().p(px(10.)).rounded(px(14.)).bg(rgb(0xffffff)).when_some(self.qr.clone(), |d, q| d.child(img(ImageSource::Render(q)).size(px(240.)))))
                .child(div().text_size(px(12.5)).text_color(rgb(MUTED)).child(t("Scan with the phone's camera")))
                .child(
                    hrow()
                        .gap(px(6.))
                        .child(div().px(px(10.)).py(px(6.)).rounded(px(8.)).bg(rgb(RAISE)).text_size(px(12.)).text_color(rgb(FG)).child(url.clone()))
                        .child(icon_button("sw-copy-url", "copy", 13.).on_click(cx.listener(move |w, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                            w.note = Some(tr("Address copied"));
                            cx.notify();
                        }))),
                )
                .when_some(lan, |d, l| d.child(div().text_size(px(11.5)).text_color(rgb(FAINT)).child(v(format!("{} · {}", l.name, category_label(l.category))))));
            body = body.child(qr_box);

            // Time left
            body = body.child(
                hrow()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(px(10.))
                    .bg(rgb(RAISE))
                    .child(tabular(div()).flex_1().min_w_0().whitespace_nowrap().text_size(px(12.5)).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(tf!("Stops in %ls", clock(st.seconds_left))))
                    .child(button("sw-more-time", t("+10 min")).on_click(cx.listener(|w, _, _, cx| {
                        if let Some(s) = &w.server {
                            s.extend(10);
                            w.status = Some(s.status());
                        }
                        cx.notify();
                    }))),
            );

            // What the phone needs (live): network type, firewall, server self-test, phone.
            body = body.child(self.checks.clone());

            // Activity
            let activity = if !st.peers.is_empty() {
                let peers: Vec<String> = st.peers.iter().map(|p| p.to_string()).collect();
                tf!("Connected: %ls · %d downloads · %ls sent", peers.join(", "), st.downloads, human_size(st.bytes_sent))
            } else {
                t("Waiting for the phone…")
            };
            body = body.child(tabular(div()).w_full().text_size(px(12.)).text_color(rgb(MUTED)).when(rtl(), |d| d.text_right()).child(activity));

            // Files
            let files = s.files();
            let mut list = section(tf!("Files (%d)", files.len()));
            if files.is_empty() {
                list = list.child(muted(tr("No files: the phone can only send files to this PC.")));
            }
            for (i, f) in files.iter().enumerate() {
                let path = f.path.clone();
                list = list.child(
                    hrow()
                        .id(("sw-file", i))
                        .gap(px(8.))
                        .child(icon("file", 15., MUTED))
                        .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_size(px(12.5)).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(v(f.name.clone())))
                        .child(tabular(div()).flex_none().whitespace_nowrap().text_size(px(11.5)).text_color(rgb(MUTED)).child(human_size(f.size)))
                        .child(icon_button(("sw-file-x", i), "x", 11.).on_click(cx.listener(move |w, _, _, cx| {
                            if let Some(s) = &w.server {
                                s.remove_file(&path);
                            }
                            cx.notify();
                        }))),
                );
            }
            list = list.child(hrow().child(button("sw-add", t("Add files…")).child(icon("plus", 12., FG)).on_click(cx.listener(|w, _, _, cx| w.pick_more(cx)))));
            body = body.child(list);

            // Receive
            let upload = self.upload;
            let dir = s.upload_dir().to_path_buf();
            let mut recv = section(t("Receive from phone")).child(
                toggle_row("sw-upload", tr("Let the phone send files to this PC"), upload).on_click(cx.listener(move |w, _, _, cx| w.set_upload(!upload, cx))),
            );
            if upload {
                recv = recv.child(muted(trf!("Files are saved in %ls (up to %ls each).", dir.display(), human_size(kinora_share::max_upload()))));
            }
            for (i, r) in st.received.iter().enumerate() {
                let p = r.path.clone();
                recv = recv.child(
                    hrow()
                        .id(("sw-recv", i))
                        .gap(px(8.))
                        .cursor_pointer()
                        .child(icon("check", 13., OK))
                        .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_size(px(12.5)).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(v(r.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())))
                        .child(tabular(div()).flex_none().whitespace_nowrap().text_size(px(11.5)).text_color(rgb(MUTED)).child(human_size(r.size)))
                        .on_click(move |_, _, _cx| { let _ = kinora_shell_core::util::reveal(&p); }),
                );
            }
            if upload || !st.received.is_empty() {
                recv = recv.child(hrow().child(button("sw-open-dir", t("Open folder")).child(icon("folder", 12., FG)).on_click(move |_, _, _cx| {
                    let _ = std::fs::create_dir_all(&dir);
                    { let _ = kinora_shell_core::util::reveal(&dir); };
                })));
            }
            body = body.child(recv);
        }

        if let Some(n) = &self.note {
            body = body.child(div().px(px(12.)).py(px(8.)).rounded(px(8.)).bg(rgb(RAISE)).text_size(px(12.)).text_color(rgb(FG)).child(v(n.clone())));
        }
        body = body.child(muted(tr("Only the files listed here are shared, only on this network, and only while this window is open.")));

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .font_family(ui_font())
            .drag_over::<ExternalPaths>(|s, _, _, _| s.bg(rgb(RAISE)))
            .on_drop(cx.listener(|w, paths: &ExternalPaths, _, cx| w.add(paths.paths().to_vec(), cx)))
            .child(self.titlebar(cx))
            .child(body)
            .child(
                hrow()
                    .flex_none()
                    .gap(px(8.))
                    .p(px(12.))
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .child(div().flex_1())
                    .child(button("sw-stop", t("Stop sharing")).child(icon("stop", 12., FG)).on_click(cx.listener(|_, _, w, _| w.remove_window()))),
            )
    }
}
