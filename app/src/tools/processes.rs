//! What's slowing my PC: live table of apps (processes grouped by program) with CPU, memory,
//! disk and GPU, sortable, the top hogs highlighted and summed up in plain language. Actions:
//! End task (asks the app to close first, then offers to force it), Suspend / Resume, Lower
//! priority, Open file location, Search the web. Windows core processes, anti-cheat, game
//! launchers and Kinora are locked (greyed, with the reason).
//!
//! Sampling runs on `kinora_startup::monitor`'s background-mode worker every 1.5 s, only while
//! this view exists and is being drawn.
use super::clean::{hrow, row_shell};
use super::startup::{icon_or, Icons};
use super::{Group, ToolInfo};
use crate::rtl_text::{t, tf, v};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_shell_core::{i18n, settings, tr, trf};
use kinora_startup::actions::{self, Done, ProcId};
use kinora_startup::module::KEY_GPU;
use kinora_startup::monitor::{self, Monitor};
use kinora_startup::procs::{AppRow, Snapshot};
use kinora_startup::util::{fmt_rate, fmt_size, reveal, search_web};
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const INFO: ToolInfo = ToolInfo { id: "processes", title: "What's slowing my PC", icon: "speed", group: Group::Performance };

pub fn view(_window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(ProcessesView::new).into()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Col {
    Name,
    Cpu,
    Ram,
    Disk,
    Gpu,
}

const W_CPU: f32 = 64.;
const W_RAM: f32 = 84.;
const W_DISK: f32 = 88.;
const W_GPU: f32 = 56.;
const MAX_ROWS: usize = 120;

pub struct ProcessesView {
    mon: Monitor,
    sort: Col,
    desc: bool,
    open: Option<String>,
    icons: Icons,
    note: Option<(String, Instant)>,
}

/// Heat colour for a cell: 0 = normal text, 1 = strongest highlight.
fn heat(x: f32) -> u32 {
    if x >= 0.75 {
        REC
    } else if x >= 0.4 {
        0xf0a23b
    } else if x >= 0.15 {
        0xe8d27a
    } else {
        FG
    }
}

fn disk(r: &AppRow) -> f64 {
    r.read + r.write
}

impl ProcessesView {
    fn new(cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            let mut seen = monitor::SIGNAL.generation();
            loop {
                seen = monitor::SIGNAL.changed(seen).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        ProcessesView { mon: Monitor::start(settings::get_bool(KEY_GPU, true)), sort: Col::Cpu, desc: true, open: None, icons: Icons::default(), note: None }
    }

    fn flash(&mut self, text: String, cx: &mut Context<Self>) {
        self.note = Some((text, Instant::now()));
        cx.notify();
    }

    fn report(&mut self, what: &str, name: &str, d: Done, cx: &mut Context<Self>) {
        let text = if d.ok > 0 && d.failed == 0 {
            trf!("%ls: %ls", tr(what), name)
        } else if d.ok > 0 {
            trf!("%ls: %ls (%d processes refused)", tr(what), name, d.failed)
        } else if d.locked > 0 {
            tr("This process is protected")
        } else {
            tr("Windows refused. Try running Kinora as administrator.")
        };
        self.flash(text, cx);
    }

    fn sorted(&self, s: &Snapshot) -> Vec<AppRow> {
        let mut apps = s.apps.clone();
        let desc = self.desc;
        apps.sort_by(|a, b| {
            let o = match self.sort {
                Col::Name => b.name.to_lowercase().cmp(&a.name.to_lowercase()),
                Col::Cpu => a.cpu.total_cmp(&b.cpu).then(a.ram.cmp(&b.ram)),
                Col::Ram => a.ram.cmp(&b.ram),
                Col::Disk => disk(a).total_cmp(&disk(b)).then(a.cpu.total_cmp(&b.cpu)),
                Col::Gpu => a.gpu.total_cmp(&b.gpu).then(a.cpu.total_cmp(&b.cpu)),
            };
            if desc {
                o.reverse()
            } else {
                o
            }
        });
        apps
    }

    /// Plain-language lines about the biggest hogs.
    fn summary(s: &Snapshot) -> Vec<String> {
        let mut out = Vec::new();
        let unlocked = || s.apps.iter().filter(|a| a.lock.is_none() || a.cpu >= 50.0);
        if let Some(a) = unlocked().max_by(|a, b| a.cpu.total_cmp(&b.cpu)).filter(|a| a.cpu >= 15.0) {
            out.push(trf!("%ls is using %d%% CPU", a.name, a.cpu.round() as i32));
        }
        let ram_limit = (s.ram_total as f64 * 0.15).max(1.0 * (1u64 << 30) as f64) as u64;
        if let Some(a) = unlocked().max_by_key(|a| a.ram).filter(|a| a.ram >= ram_limit) {
            out.push(trf!("%ls is using %ls of memory", a.name, fmt_size(a.ram)));
        }
        if let Some(a) = unlocked().max_by(|a, b| disk(a).total_cmp(&disk(b))).filter(|a| disk(a) >= 5.0 * 1048576.0) {
            out.push(trf!("%ls is using the disk (%ls)", a.name, fmt_rate(disk(a))));
        }
        if let Some(a) = unlocked().max_by(|a, b| a.gpu.total_cmp(&b.gpu)).filter(|a| a.gpu >= 40.0) {
            out.push(trf!("%ls is using %d%% of the graphics card", a.name, a.gpu.round() as i32));
        }
        out
    }

    fn header_cell(&self, col: Col, label: &str, w: Option<f32>, cx: &mut Context<Self>) -> AnyElement {
        let active = self.sort == col;
        let arrow = if active { if self.desc { " ▾" } else { " ▴" } } else { "" };
        let rtl = i18n::rtl();
        let d = div()
            .id(SharedString::from(format!("h-{label}")))
            .cursor_pointer()
            .text_size(px(11.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(if active { FG } else { MUTED }))
            .hover(|s| s.text_color(rgb(FG)))
            .child(v(format!("{}{arrow}", tr(label))))
            .on_click(cx.listener(move |v, _, _, cx| {
                if v.sort == col {
                    v.desc = !v.desc;
                } else {
                    v.sort = col;
                    v.desc = col != Col::Name;
                }
                cx.notify();
            }));
        let d = match w {
            Some(w) => d.w(px(w)).flex_none().when(!rtl, |d| d.text_right()),
            None => d.flex_1().min_w_0().when(rtl, |d| d.text_right()),
        };
        d.into_any_element()
    }

    fn value_cell(text: String, w: f32, color: u32) -> Div {
        let rtl = i18n::rtl();
        tabular(div()).w(px(w)).flex_none().whitespace_nowrap().overflow_hidden().text_size(px(12.5)).text_color(rgb(color)).when(!rtl, |d| d.text_right()).child(v(text))
    }

    fn row(&mut self, i: usize, a: &AppRow, s: &Snapshot, cx: &mut Context<Self>) -> AnyElement {
        let open = self.open.as_deref() == Some(a.key.as_str());
        let ic = self.icons.get(&a.path, cx, |v: &mut ProcessesView| &mut v.icons);
        let mut name = a.name.clone();
        if a.procs.len() > 1 {
            name = format!("{name} ({})", a.procs.len());
        }
        if a.suspended {
            name = format!("{name}  ·  {}", tr("Suspended"));
        }
        let ram_share = if s.ram_total > 0 { a.ram as f32 / s.ram_total as f32 } else { 0.0 };
        let key = a.key.clone();
        let locked = a.lock.is_some();
        let mut r = row_shell(SharedString::from(format!("p-{i}")))
            .py(px(5.))
            .cursor_pointer()
            .when(open, |d| d.bg(rgb(RAISE)))
            .child(icon_or(ic, "window", 20.))
            .child(
                hrow()
                    .flex_1()
                    .min_w_0()
                    .gap(px(6.))
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(12.5))
                            .text_color(rgb(if locked { MUTED } else { FG }))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(v(name)),
                    )
                    .when(locked, |d| d.child(icon("lock", 11., FAINT))),
            )
            .child(Self::value_cell(if s.ready { format!("{:.1}%", a.cpu) } else { String::new() }, W_CPU, heat(a.cpu / 60.0)))
            .child(Self::value_cell(fmt_size(a.ram), W_RAM, heat(ram_share / 0.3)))
            .child(Self::value_cell(fmt_rate(disk(a)), W_DISK, heat((disk(a) / (40.0 * 1048576.0)) as f32)))
            .on_click(cx.listener(move |v, _, _, cx| {
                v.open = if v.open.as_deref() == Some(key.as_str()) { None } else { Some(key.clone()) };
                cx.notify();
            }));
        if s.gpu {
            r = r.child(Self::value_cell(if a.gpu >= 0.5 { format!("{:.0}%", a.gpu) } else { String::new() }, W_GPU, heat(a.gpu / 80.0)));
        }
        let mut col = div().flex().flex_col().child(r);
        if open {
            col = col.child(self.actions(i, a, cx));
        }
        col.into_any_element()
    }

    fn actions(&self, i: usize, a: &AppRow, cx: &mut Context<Self>) -> Div {
        let rtl = i18n::rtl();
        let wrap = div().px(px(40.)).pb(px(8.)).pt(px(2.));
        if let Some(lock) = a.lock {
            return wrap.child(
                hrow()
                    .gap(px(6.))
                    .child(icon("lock", 12., MUTED))
                    .child(div().text_size(px(12.)).text_color(rgb(MUTED)).when(rtl, |d| d.text_right()).child(crate::rtl_text::para(tr(lock.reason())))),
            );
        }
        let ids: Vec<ProcId> = a.procs.clone();
        let name = a.name.clone();
        let mut b = hrow().gap(px(8.)).flex_wrap();
        {
            let (ids, name, count) = (ids.clone(), name.clone(), a.procs.len());
            b = b.child(primary_button(SharedString::from(format!("end-{i}")), t("End task")).on_click(cx.listener(move |v, _, window, cx| {
                v.end_task(ids.clone(), name.clone(), count, window, cx);
            })));
        }
        {
            let (ids, name, suspended) = (ids.clone(), name.clone(), a.suspended);
            let label = if suspended { "Resume" } else { "Suspend" };
            b = b.child(button(SharedString::from(format!("sus-{i}")), t(label)).on_click(cx.listener(move |v, _, _, cx| {
                let d = if suspended { actions::resume(&ids) } else { actions::suspend(&ids) };
                v.report(if suspended { "Resumed" } else { "Suspended" }, &name, d, cx);
            })));
        }
        {
            let (ids, name) = (ids.clone(), name.clone());
            let lowered = actions::is_lowered(&ids);
            let label = if lowered { "Restore priority" } else { "Lower priority" };
            b = b.child(button(SharedString::from(format!("pri-{i}")), t(label)).on_click(cx.listener(move |v, _, _, cx| {
                let d = if lowered { actions::restore_priority(&ids) } else { actions::lower_priority(&ids) };
                v.report(if lowered { "Priority restored" } else { "Priority lowered" }, &name, d, cx);
            })));
        }
        if !a.path.is_empty() {
            let p = PathBuf::from(&a.path);
            b = b.child(button(SharedString::from(format!("loc-{i}")), t("Open file location")).on_click(move |_, _, _| reveal(&p)));
        }
        let exe = a.exe.clone();
        b = b.child(button(SharedString::from(format!("web-{i}")), t("Search the web")).on_click(move |_, _, _| search_web(&exe)));
        let mut d = wrap.flex().flex_col().gap(px(6.)).child(b);
        if a.suspended {
            d = d.child(div().text_size(px(11.5)).text_color(rgb(MUTED)).when(rtl, |d| d.text_right()).child(crate::rtl_text::para(tr("Suspended apps stop responding until you resume them. Kinora resumes them when it closes."))));
        }
        d
    }

    /// Ask the app to close; if it is still running after a few seconds (or has no window),
    /// offer to end it by force.
    fn end_task(&mut self, ids: Vec<ProcId>, name: String, count: usize, window: &mut Window, cx: &mut Context<Self>) {
        let detail = if count > 1 { trf!("%d processes. Kinora asks it to close first, so it can save your work.", count) } else { tr("Kinora asks it to close first, so it can save your work.") };
        let rx = window.prompt(PromptLevel::Warning, &trf!("End %ls?", name), Some(&detail), &[PromptButton::ok(tr("End task")), PromptButton::cancel(tr("Cancel"))], cx);
        cx.spawn_in(window, async move |this, cx| {
            if rx.await != Ok(0) {
                return;
            }
            let ids2 = ids.clone();
            let asked = cx.background_executor().spawn(async move { actions::close_windows(&ids2) }).await;
            if asked > 0 {
                let _ = this.update(cx, |v, cx| v.flash(trf!("Asked %ls to close…", name), cx));
                let t0 = Instant::now();
                while t0.elapsed() < Duration::from_secs(6) {
                    cx.background_executor().timer(Duration::from_millis(300)).await;
                    if !ids.iter().any(|&id| actions::alive(id)) {
                        let _ = this.update(cx, |v, cx| v.flash(trf!("%ls closed", name), cx));
                        return;
                    }
                }
            }
            let msg = if asked > 0 { trf!("%ls did not close. End it now?", name) } else { trf!("%ls has no window to close. End it now?", name) };
            let detail = tr("Unsaved work in it will be lost.");
            let Ok(rx2) = this.update_in(cx, |_, window, cx| {
                window.prompt(PromptLevel::Critical, &msg, Some(&detail), &[PromptButton::ok(tr("End now")), PromptButton::cancel(tr("Cancel"))], cx)
            }) else {
                return;
            };
            if rx2.await != Ok(0) {
                return;
            }
            let ids3 = ids.clone();
            let d = cx.background_executor().spawn(async move { actions::terminate(&ids3) }).await;
            let _ = this.update(cx, |v, cx| v.report("Ended", &name, d, cx));
        })
        .detach();
    }
}

impl Render for ProcessesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.mon.seen();
        let s = self.mon.snapshot();
        if self.note.as_ref().is_some_and(|(_, t)| t.elapsed() > Duration::from_secs(5)) {
            self.note = None;
        }
        let rtl = i18n::rtl();
        let apps = self.sorted(&s);
        let lines = Self::summary(&s);
        // Room for two findings + the totals line, so the list below does not jump when a
        // finding comes and goes.
        let mut summary = div()
            .w_full()
            .flex_none()
            .min_h(px(84.))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(4.))
            .px(px(SP_CARD))
            .py(px(12.))
            .rounded(px(R_CARD))
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(LINE))
            .when(rtl, |d| d.items_end());
        if !s.ready {
            summary = summary.child(div().text_size(px(13.)).text_color(rgb(MUTED)).child(t("Measuring…")));
        } else if lines.is_empty() {
            summary = summary.child(hrow().gap(px(8.)).child(icon("check", 14., OK)).child(div().text_size(px(13.)).text_color(rgb(FG)).child(t("Nothing is slowing your PC right now"))));
        } else {
            for l in lines {
                summary = summary.child(hrow().gap(px(8.)).child(icon("flag", 13., REC)).child(div().text_size(px(13.)).text_color(rgb(FG)).child(v(l))));
            }
        }
        if s.ram_total > 0 {
            summary = summary.child(tabular(div()).pt(px(2.)).whitespace_nowrap().text_size(px(11.5)).text_color(rgb(MUTED)).child(tf!(
                "Processor %d%%  ·  Memory %ls of %ls",
                s.cpu_total.round() as i32,
                fmt_size(s.ram_used),
                fmt_size(s.ram_total)
            )));
        }
        let mut head = hrow().gap(px(10.)).px(px(10.)).pb(px(4.)).border_b_1().border_color(rgb(LINE)).child(div().w(px(20.)).flex_none());
        head = head
            .child(self.header_cell(Col::Name, "Name", None, cx))
            .child(self.header_cell(Col::Cpu, "CPU", Some(W_CPU), cx))
            .child(self.header_cell(Col::Ram, "Memory", Some(W_RAM), cx))
            .child(self.header_cell(Col::Disk, "Disk", Some(W_DISK), cx));
        if s.gpu {
            head = head.child(self.header_cell(Col::Gpu, "GPU", Some(W_GPU), cx));
        }
        let mut list = div().flex().flex_col();
        for (i, a) in apps.iter().take(MAX_ROWS).enumerate() {
            list = list.child(self.row(i, a, &s, cx));
        }
        let status = self.note.as_ref().map(|(n, _)| n.clone()).unwrap_or_default();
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
                    .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t("What's slowing my PC")))
                    .child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(tf!("%d apps", s.apps.len()))),
            )
            .child(summary)
            .child(head)
            .child(div().id("procs-body").flex_1().min_h_0().overflow_y_scroll().child(list))
            .child(
                hrow()
                    .gap(px(8.))
                    .pt(px(8.))
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .child(div().flex_1().min_w_0().text_size(px(11.5)).text_color(rgb(MUTED)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(v(status)))
                    .child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(t("Disk counts all file and device I/O"))),
            )
    }
}
