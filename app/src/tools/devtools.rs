//! Developer tools: listening ports with their program (filter, open in the browser, stop:
//! politely first, by force after a confirm), a dev-servers quick view (Next.js, Vite, Django,
//! .NET… with ports and project folder), the hosts file editor and the environment variables
//! editor (user + system, PATH as rows). Hosts / system variables are saved through the elevated
//! helper, with a backup and undo. Logic: `kinora_devtools`.
//!
//! The port table refreshes every 3 s only while this view is drawn.

use super::clean::{hrow, row_shell};
use super::startup::{icon_or, Icons};
use super::{Group, ToolInfo};
use crate::rtl_text::{para, t, tf, v};
use crate::settings_ui::{TextEvent, TextField};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_devtools::changes;
use kinora_devtools::envvars::{self, Scope, Value, Var};
use kinora_devtools::hosts::{self, Entry, Hosts};
use kinora_devtools::module::{KEY_CONFIRM, KEY_FLUSH, KEY_QUICK, KEY_UDP, QUICK_DEFAULT};
use kinora_devtools::ports::{self, DevServer, PortRow};
use kinora_devtools::stop::{self, Asked};
use kinora_net::conns::Proto;
use kinora_shell_core::{i18n, settings, tr, trf};
use kinora_startup::util::{fmt_local, reveal};
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const INFO: ToolInfo = ToolInfo { id: "devtools", title: "Developer tools", icon: "code", group: Group::Developer };

pub fn view(window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| DevView::new(window, cx)).into()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Ports,
    Dev,
    Hosts,
    Env,
}

const TABS: [(Tab, &str); 4] = [(Tab::Ports, "Ports"), (Tab::Dev, "Dev servers"), (Tab::Hosts, "Hosts file"), (Tab::Env, "Environment variables")];

fn rtl() -> bool {
    i18n::rtl()
}

fn col() -> Div {
    let d = div().flex().flex_col();
    if rtl() {
        d.items_end()
    } else {
        d
    }
}

fn muted(text: impl Into<SharedString>) -> Div {
    div().text_size(px(12.)).text_color(rgb(MUTED)).when(rtl(), |d| d.text_right()).child(para(text))
}

fn field_box(f: &Entity<TextField>) -> Div {
    div().flex_1().min_w(px(120.)).child(f.clone())
}

fn small_btn(id: impl Into<ElementId>, text: &str) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .px(px(7.))
        .py(px(2.))
        .rounded(px(6.))
        .text_size(px(12.))
        .text_color(rgb(MUTED))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(RAISE2)).text_color(rgb(FG)))
        .child(v(text.to_owned()))
}

pub struct DevView {
    tab: Tab,
    // ports
    rows: Vec<PortRow>,
    scanned: bool,
    scanning: bool,
    open: Option<(u16, u32, bool)>,
    filter: Entity<TextField>,
    icons: Icons,
    last_render: Option<Instant>,
    polling: bool,
    note: Option<(String, Instant)>,
    // hosts
    hosts: Option<Hosts>,
    hosts_disk: String,
    hosts_err: Option<String>,
    host_ip: Entity<TextField>,
    host_name: Entity<TextField>,
    busy: bool,
    // environment
    scope: Scope,
    vars: Option<Vec<Var>>,
    path: Vec<String>,
    path_ok: Vec<bool>,
    path_orig: Vec<String>,
    path_expand: bool,
    path_new: Entity<TextField>,
    var_name: Entity<TextField>,
    var_value: Entity<TextField>,
    editing: Option<String>,
    _subs: Vec<Subscription>,
}

impl DevView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| TextField::new_search("Filter: port, program or folder", window, cx));
        let host_ip = cx.new(|cx| TextField::new("127.0.0.1".into(), "IP address", window, cx));
        let host_name = cx.new(|cx| TextField::new(String::new(), "Host name, e.g. myapp.test", window, cx));
        let path_new = cx.new(|cx| TextField::new(String::new(), "Folder to add to PATH", window, cx));
        let var_name = cx.new(|cx| TextField::new(String::new(), "Name", window, cx));
        let var_value = cx.new(|cx| TextField::new(String::new(), "Value", window, cx));
        let mut subs = Vec::new();
        for f in [&filter, &host_ip, &host_name, &path_new, &var_name, &var_value] {
            subs.push(cx.subscribe(f, |this: &mut Self, f, ev: &TextEvent, cx| {
                match ev {
                    TextEvent::Cancel => f.update(cx, |f, cx| f.set_text(String::new(), cx)),
                    TextEvent::Submit => this.submit(&f, cx),
                    _ => {}
                }
                cx.notify();
            }));
        }
        DevView {
            tab: Tab::Ports,
            rows: Vec::new(),
            scanned: false,
            scanning: false,
            open: None,
            filter,
            icons: Icons::default(),
            last_render: None,
            polling: false,
            note: None,
            hosts: None,
            hosts_disk: String::new(),
            hosts_err: None,
            host_ip,
            host_name,
            busy: false,
            scope: Scope::User,
            vars: None,
            path: Vec::new(),
            path_ok: Vec::new(),
            path_orig: Vec::new(),
            path_expand: true,
            path_new,
            var_name,
            var_value,
            editing: None,
            _subs: subs,
        }
    }

    fn flash(&mut self, text: String, cx: &mut Context<Self>) {
        self.note = Some((text, Instant::now()));
        cx.notify();
    }

    /// Enter in one of the fields.
    fn submit(&mut self, f: &Entity<TextField>, cx: &mut Context<Self>) {
        if *f == self.host_name || *f == self.host_ip {
            self.add_host(cx);
        } else if *f == self.path_new {
            self.add_path(cx);
        } else if *f == self.var_value || *f == self.var_name {
            self.save_var(cx);
        }
    }

    // ---- ports ---------------------------------------------------------------------------------

    fn scan(&mut self, cx: &mut Context<Self>) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        let udp = settings::get_bool(KEY_UDP, false);
        cx.spawn(async move |this, cx| {
            let rows = cx.background_executor().spawn(async move { ports::scan(udp) }).await;
            let _ = this.update(cx, |v, cx| {
                v.rows = rows;
                v.scanned = true;
                v.scanning = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// Refresh the ports every 3 s while the view is drawn.
    fn poll(&mut self, cx: &mut Context<Self>) {
        if self.polling {
            return;
        }
        self.polling = true;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            let go = this.update(cx, |v: &mut DevView, cx| {
                let shown = v.last_render.is_some_and(|t| t.elapsed() < Duration::from_secs(4));
                if !shown {
                    v.polling = false;
                    return false;
                }
                if matches!(v.tab, Tab::Ports | Tab::Dev) {
                    v.scan(cx);
                }
                true
            });
            if !matches!(go, Ok(true)) {
                break;
            }
        })
        .detach();
    }

    fn stop_row(&mut self, r: PortRow, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(lock) = r.lock {
            self.flash(tr(lock.reason()), cx);
            return;
        }
        let name = if r.name.is_empty() { trf!("Process %d", r.pid) } else { r.name.clone() };
        let rx = settings::get_bool(KEY_CONFIRM, true).then(|| {
            window.prompt(
                PromptLevel::Warning,
                &trf!("Stop %ls?", name),
                Some(&trf!("Port %d. Kinora asks it to close first (Ctrl+C for a dev server), so it can save its work.", r.port)),
                &[PromptButton::ok(tr("Stop")), PromptButton::cancel(tr("Cancel"))],
                cx,
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Some(rx) = rx {
                if rx.await != Ok(0) {
                    return;
                }
            }
            stop_flow(this, cx, r, name).await;
        })
        .detach();
    }

    fn port_row(&mut self, i: usize, r: &PortRow, cx: &mut Context<Self>) -> AnyElement {
        let key = (r.port, r.pid, r.proto == Proto::Tcp);
        let open = self.open == Some(key);
        let ic = self.icons.get(&r.exe, cx, |v: &mut DevView| &mut v.icons);
        let locked = r.lock.is_some();
        let proto = if r.proto == Proto::Tcp { "TCP" } else { "UDP" };
        let name = if r.name.is_empty() { trf!("Process %d", r.pid) } else { r.name.clone() };
        let sub = match (r.dev, r.project.is_empty()) {
            (Some(d), false) => format!("{d} · {}", r.project),
            (Some(d), true) => d.to_owned(),
            _ => r.exe.clone(),
        };
        let row = row_shell(("port", i))
            .py(px(5.))
            .cursor_pointer()
            .when(open, |d| d.bg(rgb(RAISE)))
            .child(div().w(px(64.)).flex_none().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(r.port.to_string()))
            .child(div().w(px(34.)).flex_none().text_size(px(10.5)).text_color(rgb(FAINT)).child(proto))
            .child(icon_or(ic, "window", 18.))
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        hrow()
                            .gap(px(6.))
                            .child(div().min_w_0().text_size(px(12.5)).text_color(rgb(if locked { MUTED } else { FG })).overflow_hidden().whitespace_nowrap().text_ellipsis().child(v(name)))
                            .when(locked, |d| d.child(icon("lock", 11., FAINT)))
                            .when(r.public(), |d| d.child(div().px(px(5.)).rounded(px(4.)).bg(rgb(RAISE2)).text_size(px(10.)).text_color(rgb(MUTED)).child(t("Network")))),
                    )
                    .when(!sub.is_empty(), |d| d.child(div().w_full().text_size(px(11.)).text_color(rgb(FAINT)).overflow_hidden().whitespace_nowrap().text_ellipsis().when(rtl(), |d| d.text_right()).child(v(sub)))),
            )
            .child(div().w(px(60.)).flex_none().text_size(px(11.5)).text_color(rgb(MUTED)).when(!rtl(), |d| d.text_right()).child(r.pid.to_string()))
            .on_click(cx.listener(move |v, _, _, cx| {
                v.open = if v.open == Some(key) { None } else { Some(key) };
                cx.notify();
            }));
        let mut c = div().flex().flex_col().child(row);
        if open {
            c = c.child(self.port_details(i, r, cx));
        }
        c.into_any_element()
    }

    fn port_details(&self, i: usize, r: &PortRow, cx: &mut Context<Self>) -> Div {
        let mut d = col().gap(px(6.)).px(px(46.)).pb(px(10.)).pt(px(2.));
        let addrs: Vec<String> = r.addrs.iter().map(|a| a.to_string()).collect();
        let mut facts = vec![trf!("Listening on %ls", addrs.join(", "))];
        if r.started > 0 {
            facts.push(trf!("Started %ls", fmt_local(r.started)));
        }
        if !r.project.is_empty() {
            facts.push(trf!("Project: %ls", r.project));
        }
        for f in facts {
            d = d.child(div().text_size(px(11.5)).text_color(rgb(MUTED)).child(v(f)));
        }
        if !r.cmdline.is_empty() {
            d = d.child(div().w_full().p(px(8.)).rounded(px(6.)).bg(rgb(BG)).text_size(px(11.)).text_color(rgb(MUTED)).font_family("Consolas").child(v(r.cmdline.clone())));
        }
        if let Some(lock) = r.lock {
            return d.child(hrow().gap(px(6.)).child(icon("lock", 12., MUTED)).child(muted(tr(lock.reason()))));
        }
        let mut b = hrow().gap(px(8.)).flex_wrap();
        if r.openable() {
            let port = r.port;
            b = b.child(primary_button(("p-open", i), t("Open in browser")).on_click(move |_, _, _| ports::open_in_browser(port)));
        }
        {
            let row = r.clone();
            b = b.child(button(("p-stop", i), t("Stop")).on_click(cx.listener(move |v, _, window, cx| v.stop_row(row.clone(), window, cx))));
        }
        if !r.project.is_empty() {
            let p = r.project.clone();
            b = b.child(button(("p-proj", i), t("Open project folder")).on_click(move |_, _, _| {
                kinora_shell_core::util::open(&p, "", false);
            }));
        }
        if !r.exe.is_empty() {
            let p = PathBuf::from(&r.exe);
            b = b.child(button(("p-loc", i), t("Open file location")).on_click(move |_, _, _| reveal(&p)));
        }
        if !r.cmdline.is_empty() {
            let c = r.cmdline.clone();
            b = b.child(button(("p-copy", i), t("Copy command line")).on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(c.clone()))));
        }
        d.child(b)
    }

    fn ports_tab(&mut self, cx: &mut Context<Self>) -> Div {
        let q = self.filter.read(cx).text().to_owned();
        let quick = settings::get_str(KEY_QUICK, QUICK_DEFAULT);
        let mut chips = hrow().gap(px(6.)).flex_wrap();
        for (k, p) in quick.split([' ', ',']).filter(|p| !p.is_empty()).enumerate() {
            let p = p.to_owned();
            let sel = q.trim() == p;
            chips = chips.child(chip(("quick", k), p.clone(), sel).on_click(cx.listener(move |v, _, _, cx| {
                let next = if v.filter.read(cx).text().trim() == p { String::new() } else { p.clone() };
                v.filter.update(cx, |f, cx| f.set_text(next, cx));
                cx.notify();
            })));
        }
        let udp = settings::get_bool(KEY_UDP, false);
        chips = chips.child(chip("udp", t("UDP"), udp).on_click(cx.listener(|v, _, _, cx| {
            settings::set_bool(KEY_UDP, !settings::get_bool(KEY_UDP, false));
            v.scan(cx);
        })));
        let rows: Vec<PortRow> = self.rows.iter().filter(|r| ports::matches(r, &q)).cloned().collect();
        let mut list = div().flex().flex_col();
        if !self.scanned {
            list = list.child(muted(tr("Looking for listening ports…")));
        } else if rows.is_empty() {
            list = list.child(muted(if q.is_empty() { tr("Nothing is listening right now.") } else { tr("No matching ports") }));
        }
        for (i, r) in rows.iter().take(300).enumerate() {
            list = list.child(self.port_row(i, r, cx));
        }
        let head = hrow()
            .gap(px(10.))
            .px(px(10.))
            .pb(px(4.))
            .border_b_1()
            .border_color(rgb(LINE))
            .text_size(px(11.))
            .text_color(rgb(MUTED))
            .child(div().w(px(64.)).flex_none().child(t("Port")))
            .child(div().w(px(34.)).flex_none())
            .child(div().w(px(18.)).flex_none())
            .child(div().flex_1().min_w_0().when(rtl(), |d| d.text_right()).child(t("Program")))
            .child(div().w(px(60.)).flex_none().when(!rtl(), |d| d.text_right()).child(t("PID")));
        col()
            .flex_1()
            .min_h_0()
            .w_full()
            .gap(px(8.))
            .child(hrow().w_full().gap(px(8.)).child(field_box(&self.filter)).child(icon_button("p-refresh", "refresh", 13.).on_click(cx.listener(|v, _, _, cx| v.scan(cx)))))
            .child(chips)
            .child(head)
            .child(div().id("ports-body").w_full().flex_1().min_h_0().overflow_y_scroll().child(list))
    }

    fn dev_tab(&mut self, cx: &mut Context<Self>) -> Div {
        let servers: Vec<DevServer> = ports::dev_servers(&self.rows);
        let mut list = col().w_full().gap(px(8.));
        if !self.scanned {
            list = list.child(muted(tr("Looking for dev servers…")));
        } else if servers.is_empty() {
            list = list.child(muted(tr("No dev server is running. Start one (npm run dev, python manage.py runserver, dotnet watch…) and it shows up here.")));
        }
        for (i, s) in servers.iter().enumerate() {
            let r = &s.row;
            let ic = self.icons.get(&r.exe, cx, |v: &mut DevView| &mut v.icons);
            let title = if r.project.is_empty() { r.name.clone() } else { r.project.rsplit('\\').next().unwrap_or(&r.project).to_owned() };
            let mut ports_row = hrow().gap(px(6.)).flex_wrap();
            for (k, p) in s.ports.iter().enumerate() {
                let p = *p;
                ports_row = ports_row.child(chip(("dp", i * 64 + k), format!(":{p}"), false).on_click(move |_, _, _| ports::open_in_browser(p)));
            }
            let mut facts = vec![trf!("PID %d", r.pid)];
            if r.started > 0 {
                facts.push(trf!("Started %ls", fmt_local(r.started)));
            }
            let mut actions = hrow().gap(px(8.)).flex_wrap();
            if let Some(&p) = s.ports.first() {
                actions = actions.child(primary_button(("d-open", i), t("Open in browser")).on_click(move |_, _, _| ports::open_in_browser(p)));
            }
            if !r.project.is_empty() {
                let p = r.project.clone();
                actions = actions.child(button(("d-folder", i), t("Open project folder")).on_click(move |_, _, _| {
                    kinora_shell_core::util::open(&p, "", false);
                }));
            }
            if r.lock.is_none() {
                let row = r.clone();
                actions = actions.child(button(("d-stop", i), t("Stop")).on_click(cx.listener(move |v, _, window, cx| v.stop_row(row.clone(), window, cx))));
            }
            list = list.child(
                col()
                    .w_full()
                    .gap(px(6.))
                    .p(px(12.))
                    .rounded(px(10.))
                    .bg(rgb(PANEL))
                    .border_1()
                    .border_color(rgb(LINE))
                    .child(
                        hrow()
                            .w_full()
                            .gap(px(10.))
                            .child(icon_or(ic, "code", 22.))
                            .child(col().flex_1().min_w_0().child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(v(title))).when(!r.project.is_empty(), |d| {
                                d.child(div().w_full().text_size(px(11.)).text_color(rgb(FAINT)).overflow_hidden().whitespace_nowrap().text_ellipsis().when(rtl(), |d| d.text_right()).child(v(r.project.clone())))
                            }))
                            .child(div().px(px(8.)).py(px(2.)).rounded(px(6.)).bg(rgb(RAISE2)).text_size(px(11.)).text_color(rgb(FG)).child(v(s.kind))),
                    )
                    .child(ports_row)
                    .child(div().text_size(px(11.)).text_color(rgb(MUTED)).child(v(facts.join("  ·  "))))
                    .child(actions),
            );
        }
        col().flex_1().min_h_0().w_full().child(div().id("dev-body").w_full().flex_1().min_h_0().overflow_y_scroll().child(list))
    }

    // ---- hosts ---------------------------------------------------------------------------------

    fn load_hosts(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx.background_executor().spawn(async move { hosts::read() }).await;
            let _ = this.update(cx, |v, cx| {
                match r {
                    Ok(text) => {
                        v.hosts = Some(Hosts::parse(&text));
                        v.hosts_disk = text;
                        v.hosts_err = None;
                    }
                    Err(e) => v.hosts_err = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn hosts_dirty(&self) -> bool {
        self.hosts.as_ref().is_some_and(|h| h.serialize() != self.hosts_disk)
    }

    fn add_host(&mut self, cx: &mut Context<Self>) {
        let ip = self.host_ip.read(cx).text().trim().to_owned();
        let names: Vec<String> = self.host_name.read(cx).text().split_whitespace().map(str::to_owned).collect();
        if !hosts::valid_ip(&ip) {
            self.flash(tr("That is not a valid IP address"), cx);
            return;
        }
        if names.is_empty() || !names.iter().all(|n| hosts::valid_host(n)) {
            self.flash(tr("Type a valid host name"), cx);
            return;
        }
        let Some(h) = self.hosts.as_mut() else { return };
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        h.add(Entry::new(&ip, &refs));
        self.host_name.update(cx, |f, cx| f.set_text(String::new(), cx));
        cx.notify();
    }

    fn run_change(&mut self, what: &'static str, job: impl FnOnce() -> Result<String, String> + Send + 'static, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let r = cx.background_executor().spawn(async move { job() }).await;
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                let msg = match r {
                    Ok(s) if s.is_empty() => tr(what),
                    Ok(s) => trf!("Undone: %ls", tr(&s)),
                    Err(e) if e == "Cancelled" => tr("Cancelled"),
                    Err(e) => trf!("Could not save: %ls", tr(&e)),
                };
                v.flash(msg, cx);
                v.load_hosts(cx);
                v.load_env(cx);
            });
        })
        .detach();
    }

    fn hosts_tab(&mut self, cx: &mut Context<Self>) -> Div {
        if self.hosts.is_none() && self.hosts_err.is_none() {
            return col().child(muted(tr("Reading the hosts file…")));
        }
        if let Some(e) = &self.hosts_err {
            return col().child(muted(trf!("Could not read the hosts file: %ls", e)));
        }
        let h = self.hosts.clone().unwrap_or_default();
        let mut list = col().w_full().gap(px(2.));
        let idx = h.entries();
        if idx.is_empty() {
            list = list.child(muted(tr("No entries yet. Add one below.")));
        }
        for (k, &li) in idx.iter().enumerate() {
            let Some(e) = h.lines[li].entry.clone() else { continue };
            let on = e.enabled;
            let names = e.names.join(" ");
            list = list.child(
                row_shell(("h", k))
                    .py(px(4.))
                    .child(div().id(("h-on", k)).cursor_pointer().child(toggle(on)).on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(h) = v.hosts.as_mut() {
                            h.set_enabled(li, !on);
                        }
                        cx.notify();
                    })))
                    .child(div().w(px(130.)).flex_none().text_size(px(12.5)).font_family("Consolas").text_color(rgb(if on { FG } else { FAINT })).child(v(e.ip.clone())))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .child(div().w_full().text_size(px(12.5)).text_color(rgb(if on { FG } else { FAINT })).overflow_hidden().whitespace_nowrap().text_ellipsis().when(rtl(), |d| d.text_right()).child(v(names)))
                            .when(!e.comment.is_empty(), |d| d.child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(v(e.comment.clone())))),
                    )
                    .child(icon_button(("h-del", k), "x", 11.).on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(h) = v.hosts.as_mut() {
                            h.remove(li);
                        }
                        cx.notify();
                    }))),
            );
        }
        let dirty = self.hosts_dirty();
        let busy = self.busy;
        let flush = settings::get_bool(KEY_FLUSH, true);
        let add = hrow()
            .w_full()
            .gap(px(8.))
            .child(div().w(px(150.)).flex_none().child(self.host_ip.clone()))
            .child(field_box(&self.host_name))
            .child(button("h-add", t("Add")).on_click(cx.listener(|v, _, _, cx| v.add_host(cx))));
        let mut actions = hrow().gap(px(8.)).flex_wrap();
        if dirty {
            let text = h.serialize();
            actions = actions
                .child(primary_button("h-save", t(if busy { "Saving…" } else { "Save" })).on_click(cx.listener(move |v, _, _, cx| {
                    let text = text.clone();
                    v.run_change("Hosts file saved", move || changes::save_hosts(&text, flush).map(|_| String::new()), cx);
                })))
                .child(button("h-revert", t("Discard changes")).on_click(cx.listener(|v, _, _, cx| {
                    v.hosts = Some(Hosts::parse(&v.hosts_disk));
                    cx.notify();
                })));
        }
        actions = actions
            .child(button("h-flush", t("Flush DNS cache")).on_click(cx.listener(|v, _, _, cx| {
                let ok = kinora_net::dns::flush();
                v.flash(tr(if ok { "DNS cache flushed" } else { "Could not flush the DNS cache" }), cx);
            })))
            .child(button("h-open", t("Open in Notepad")).on_click(|_, _, _| {
                kinora_shell_core::util::open("notepad.exe", &hosts::path().to_string_lossy(), true);
            }));
        actions = actions.child(self.undo_button(cx));
        col()
            .flex_1()
            .min_h_0()
            .w_full()
            .gap(px(10.))
            .child(muted(tr("Entries send a host name to an address on this PC only. Switch one off to keep it in the file without using it. Saving asks for administrator rights; a backup is kept and Undo puts it back.")))
            .child(div().id("hosts-body").w_full().flex_1().min_h_0().overflow_y_scroll().child(list))
            .child(add)
            .child(actions)
    }

    fn undo_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let last = changes::journal().last().map(|c| c.what.clone());
        let flush = settings::get_bool(KEY_FLUSH, true);
        let label = match &last {
            Some(w) => trf!("Undo: %ls", tr(w)),
            None => tr("Nothing to undo"),
        };
        button("undo-last", v(label)).when(last.is_some(), |b| b.on_click(cx.listener(move |v, _, _, cx| v.run_change("Undone", move || changes::undo_last(flush), cx))))
    }

    // ---- environment ---------------------------------------------------------------------------

    fn load_env(&mut self, cx: &mut Context<Self>) {
        let scope = self.scope;
        cx.spawn(async move |this, cx| {
            let (vars, ok) = cx
                .background_executor()
                .spawn(async move {
                    let vars = envvars::read_all(scope);
                    let path = vars.iter().find(|v| envvars::is_path_name(&v.name)).map(|v| envvars::split_path(&v.value.text)).unwrap_or_default();
                    let ok: Vec<bool> = path.iter().map(|p| envvars::entry_exists(p)).collect();
                    (vars, ok)
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                let pv = vars.iter().find(|x| envvars::is_path_name(&x.name));
                v.path = pv.map(|x| envvars::split_path(&x.value.text)).unwrap_or_default();
                v.path_expand = pv.map(|x| x.value.expand).unwrap_or(true);
                v.path_orig = v.path.clone();
                v.path_ok = ok;
                v.vars = Some(vars);
                cx.notify();
            });
        })
        .detach();
    }

    fn add_path(&mut self, cx: &mut Context<Self>) {
        let p = self.path_new.read(cx).text().trim().trim_matches('"').to_owned();
        if p.is_empty() {
            return;
        }
        self.path_ok.push(envvars::entry_exists(&p));
        self.path.push(p);
        self.path_new.update(cx, |f, cx| f.set_text(String::new(), cx));
        cx.notify();
    }

    fn save_var(&mut self, cx: &mut Context<Self>) {
        let name = self.var_name.read(cx).text().trim().to_owned();
        let value = self.var_value.read(cx).text().to_owned();
        if name.is_empty() || name.contains('=') {
            self.flash(tr("Type a variable name"), cx);
            return;
        }
        if envvars::is_path_name(&name) {
            self.flash(tr("Edit PATH in the list above"), cx);
            return;
        }
        let scope = self.scope;
        let expand = value.contains('%');
        self.editing = None;
        self.var_name.update(cx, |f, cx| f.set_text(String::new(), cx));
        self.var_value.update(cx, |f, cx| f.set_text(String::new(), cx));
        self.run_change("Variable saved", move || changes::set_env(scope, &name, Some(Value { text: value, expand })).map(|_| String::new()), cx);
    }

    fn env_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut scopes = hrow().gap(px(6.));
        for (k, s) in [Scope::User, Scope::System].into_iter().enumerate() {
            scopes = scopes.child(chip(("scope", k), t(if s == Scope::User { "For me" } else { "For all users" }), self.scope == s).on_click(cx.listener(move |v, _, _, cx| {
                if v.scope != s {
                    v.scope = s;
                    v.vars = None;
                    v.load_env(cx);
                }
                cx.notify();
            })));
        }
        let Some(vars) = self.vars.clone() else {
            return col().gap(px(10.)).child(scopes).child(muted(tr("Reading variables…")));
        };
        // PATH rows
        let dups = envvars::duplicates(&self.path);
        let mut rows = col().w_full().gap(px(1.));
        let n = self.path.len();
        for (i, p) in self.path.clone().into_iter().enumerate() {
            let ok = self.path_ok.get(i).copied().unwrap_or(true);
            let dup = dups.contains(&i);
            rows = rows.child(
                row_shell(("path", i))
                    .py(px(3.))
                    .child(icon(if ok && !dup { "check" } else { "flag" }, 12., if ok && !dup { OK } else { 0xf5a524 }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.))
                            .font_family("Consolas")
                            .text_color(rgb(if ok { FG } else { MUTED }))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(v(p.clone())),
                    )
                    .when(!ok, |d| d.child(div().text_size(px(10.5)).text_color(rgb(0xf5a524)).child(t("Missing"))))
                    .when(dup, |d| d.child(div().text_size(px(10.5)).text_color(rgb(0xf5a524)).child(t("Duplicate"))))
                    .when(i > 0, |d| {
                        d.child(small_btn(("up", i), "↑").on_click(cx.listener(move |v, _, _, cx| {
                            v.path.swap(i, i - 1);
                            v.path_ok.swap(i, i - 1);
                            cx.notify();
                        })))
                    })
                    .when(i + 1 < n, |d| {
                        d.child(small_btn(("down", i), "↓").on_click(cx.listener(move |v, _, _, cx| {
                            v.path.swap(i, i + 1);
                            v.path_ok.swap(i, i + 1);
                            cx.notify();
                        })))
                    })
                    .child(icon_button(("prm", i), "x", 10.).on_click(cx.listener(move |v, _, _, cx| {
                        if i < v.path.len() {
                            v.path.remove(i);
                            v.path_ok.remove(i);
                        }
                        cx.notify();
                    }))),
            );
        }
        let path_dirty = self.path != self.path_orig;
        let scope = self.scope;
        let mut path_actions = hrow().gap(px(8.)).flex_wrap();
        if path_dirty {
            let joined = envvars::join_path(&self.path);
            let expand = self.path_expand || joined.contains('%');
            path_actions = path_actions
                .child(primary_button("path-save", t(if self.busy { "Saving…" } else { "Save PATH" })).on_click(cx.listener(move |v, _, _, cx| {
                    let text = joined.clone();
                    v.run_change("PATH saved", move || changes::set_env(scope, "Path", Some(Value { text, expand })).map(|_| String::new()), cx);
                })))
                .child(button("path-revert", t("Discard changes")).on_click(cx.listener(|v, _, _, cx| {
                    v.vars = None;
                    v.load_env(cx);
                })));
        }
        if !dups.is_empty() {
            path_actions = path_actions.child(button("path-dedupe", t("Remove duplicates")).on_click(cx.listener(|v, _, _, cx| {
                let d = envvars::duplicates(&v.path);
                for &i in d.iter().rev() {
                    v.path.remove(i);
                    v.path_ok.remove(i);
                }
                cx.notify();
            })));
        }
        // Other variables
        let mut others = col().w_full().gap(px(1.));
        for (k, var) in vars.iter().filter(|x| !envvars::is_path_name(&x.name)).enumerate() {
            let (name, value) = (var.name.clone(), var.value.text.clone());
            let (n1, v1, n2) = (name.clone(), value.clone(), name.clone());
            others = others.child(
                row_shell(("var", k))
                    .py(px(3.))
                    .child(div().w(px(170.)).flex_none().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(rgb(FG)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(v(name.clone())))
                    .child(div().flex_1().min_w_0().text_size(px(11.5)).font_family("Consolas").text_color(rgb(MUTED)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(v(value.clone())))
                    .child(small_btn(("vedit", k), &tr("Edit")).on_click(cx.listener(move |v, _, window, cx| {
                        v.editing = Some(n1.clone());
                        v.var_name.update(cx, |f, cx| f.set_text(n1.clone(), cx));
                        v.var_value.update(cx, |f, cx| f.set_text(v1.clone(), cx));
                        v.var_value.read(cx).focus(window);
                        cx.notify();
                    })))
                    .child(icon_button(("vdel", k), "trash", 11.).on_click(cx.listener(move |_, _, window, cx| {
                        let name = n2.clone();
                        let rx = window.prompt(PromptLevel::Warning, &trf!("Remove %ls?", name), Some(&tr("A backup is kept and Undo puts it back.")), &[PromptButton::ok(tr("Remove")), PromptButton::cancel(tr("Cancel"))], cx);
                        cx.spawn(async move |this, cx| {
                            if rx.await != Ok(0) {
                                return;
                            }
                            let _ = this.update(cx, |v, cx| v.run_change("Variable removed", move || changes::set_env(scope, &name, None).map(|_| String::new()), cx));
                        })
                        .detach();
                    }))),
            );
        }
        let _ = window;
        let editor = hrow()
            .w_full()
            .gap(px(8.))
            .child(div().w(px(170.)).flex_none().child(self.var_name.clone()))
            .child(field_box(&self.var_value))
            .child(primary_button("var-save", t(if self.editing.is_some() { "Save" } else { "Add" })).on_click(cx.listener(|v, _, _, cx| v.save_var(cx))));
        col()
            .w_full()
            .gap(px(10.))
            .child(hrow().w_full().gap(px(8.)).child(scopes).child(div().flex_1()).child(self.undo_button(cx)))
            .child(muted(if self.scope == Scope::System {
                tr("System variables apply to every user. Saving asks for administrator rights. Open programs keep the old values; new ones see the change.")
            } else {
                tr("Open programs keep the old values; new terminals and apps see the change.")
            }))
            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(tf!("PATH (%d folders)", self.path.len())))
            .child(rows)
            .child(hrow().w_full().gap(px(8.)).child(field_box(&self.path_new)).child(button("path-add", t("Add")).on_click(cx.listener(|v, _, _, cx| v.add_path(cx)))))
            .child(path_actions)
            .child(div().pt(px(6.)).text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t("Other variables")))
            .child(others)
            .child(editor)
    }
}

/// Ask politely, wait up to 5 s, then offer to end it by force.
async fn stop_flow(this: WeakEntity<DevView>, cx: &mut AsyncWindowContext, r: PortRow, name: String) {
    let id = r.proc_id();
    let exe = r.name.clone();
    let asked = cx.background_executor().spawn(async move { stop::ask(&exe, id) }).await;
    if asked == Asked::Locked {
        return;
    }
    if asked != Asked::Nothing {
        let _ = this.update(cx, |v, cx| v.flash(trf!("Asked %ls to stop…", name), cx));
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(5) {
            cx.background_executor().timer(Duration::from_millis(250)).await;
            if !stop::alive(id) {
                let _ = this.update(cx, |v, cx| {
                    v.flash(trf!("%ls stopped", name), cx);
                    v.scan(cx);
                });
                return;
            }
        }
    }
    let msg = if asked == Asked::Nothing { trf!("%ls cannot be asked to stop. End it now?", name) } else { trf!("%ls did not stop. End it now?", name) };
    let detail = tr("Unsaved work in it will be lost.");
    let Ok(rx) = this.update_in(cx, |_, window, cx| window.prompt(PromptLevel::Critical, &msg, Some(&detail), &[PromptButton::ok(tr("End now")), PromptButton::cancel(tr("Cancel"))], cx)) else {
        return;
    };
    if rx.await != Ok(0) {
        return;
    }
    let d = cx.background_executor().spawn(async move { stop::force(id) }).await;
    let _ = this.update(cx, |v, cx| {
        let text = if d.ok > 0 {
            trf!("%ls ended", name)
        } else if d.locked > 0 {
            tr("This process is protected")
        } else {
            tr("Windows refused. Try running Kinora as administrator.")
        };
        v.flash(text, cx);
        v.scan(cx);
    });
}

impl Render for DevView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.last_render = Some(Instant::now());
        if self.note.as_ref().is_some_and(|(_, t)| t.elapsed() > Duration::from_secs(6)) {
            self.note = None;
        }
        if !self.scanned && !self.scanning {
            self.scan(cx);
        }
        self.poll(cx);
        let mut tabs = hrow().gap(px(6.)).flex_wrap();
        for (k, (tab, label)) in TABS.iter().enumerate() {
            let tab = *tab;
            tabs = tabs.child(chip(("tab", k), t(label), self.tab == tab).on_click(cx.listener(move |v, _, _, cx| {
                v.tab = tab;
                if tab == Tab::Hosts && v.hosts.is_none() {
                    v.load_hosts(cx);
                }
                if tab == Tab::Env && v.vars.is_none() {
                    v.load_env(cx);
                }
                cx.notify();
            })));
        }
        let body = match self.tab {
            Tab::Ports => self.ports_tab(cx).into_any_element(),
            Tab::Dev => self.dev_tab(cx).into_any_element(),
            Tab::Hosts => self.hosts_tab(cx).into_any_element(),
            Tab::Env => div().id("env-body").w_full().flex_1().min_h_0().overflow_y_scroll().child(self.env_tab(window, cx)).into_any_element(),
        };
        let status = self.note.as_ref().map(|(n, _)| n.clone()).unwrap_or_default();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(20.))
            .font_family(ui_font())
            .child(
                hrow()
                    .justify_between()
                    .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t("Developer tools")))
                    .child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(tf!("%d listening", self.rows.len()))),
            )
            .child(tabs)
            .child(div().flex_1().min_h_0().w_full().flex().flex_col().child(body))
            .child(
                hrow()
                    .pt(px(8.))
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .child(div().flex_1().min_w_0().text_size(px(11.5)).text_color(rgb(MUTED)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(v(status))),
            )
    }
}
