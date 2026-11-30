//! "Temperatures & health" view: GPU (NVML for NVIDIA, DXGI/PDH otherwise), CPU (load, clock,
//! honest temperature), memory (usage, modules, XMP hint), disks (plain verdict + reasons) and
//! battery wear on laptops. State lives in `kinora_health::live`; this view calls
//! `live::keepalive()` on every render, so sampling runs only while it is on screen, and polls
//! `live::generation()` only while the sampler runs.
use super::{Group, ToolInfo};
use crate::rtl_text::{self, t, v};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_health::disks::{self, Disk, Kind, Level};
use kinora_health::gpu::{GpuLive, Vendor};
use kinora_health::live::{self, CpuTempSource, Snapshot};
use kinora_health::util::{fmt_bytes, fmt_count};
use kinora_shell_core::{i18n, settings, tr, trf};
use std::time::Duration;

pub const INFO: ToolInfo = ToolInfo { id: "health", title: "Temperatures & health", icon: "thermometer", group: Group::Performance };

pub fn view(_window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|_| HealthView { seen: 0, polling: false }).into()
}

pub struct HealthView {
    seen: u64,
    polling: bool,
}

const AMBER: u32 = 0xf5a524;

// ---- small layout helpers ----------------------------------------------------------------------

/// Horizontal row that mirrors in RTL.
fn hrow() -> Div {
    let d = div().flex().items_center();
    if i18n::rtl() {
        d.flex_row_reverse()
    } else {
        d
    }
}

/// Column whose children align to the reading side.
fn col() -> Div {
    let d = div().flex().flex_col();
    if i18n::rtl() {
        d.items_end()
    } else {
        d
    }
}

fn card() -> Div {
    col().min_w_0().gap(px(SP_ROW)).p(px(SP_CARD)).rounded(px(R_CARD)).bg(rgb(RAISE))
}

fn card_title(icon_name: &str, title: impl Into<SharedString>, sub: impl Into<SharedString>) -> Div {
    let sub: SharedString = sub.into();
    hrow()
        .w_full()
        .gap(px(10.))
        .child(icon(icon_name, 16., MUTED))
        .child(
            col()
                .flex_1()
                .min_w_0()
                .gap(px(1.))
                .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(v(title)))
                .when(!sub.is_empty(), |d| d.child(div().text_size(px(11.5)).text_color(rgb(MUTED)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(v(sub)))),
        )
}

fn big(text: impl Into<SharedString>, color: u32) -> Div {
    value_text(text, 28., color).h(px(38.)).font_weight(FontWeight::SEMIBOLD)
}

fn stat(label: impl Into<SharedString>, value: impl Into<SharedString>) -> Div {
    hrow()
        .w_full()
        .gap(px(8.))
        .text_size(px(12.5))
        .child(div().flex_1().min_w_0().text_color(rgb(MUTED)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(v(label)))
        .child(tabular(div()).flex_none().whitespace_nowrap().text_color(rgb(FG)).child(v(value)))
}

fn bar(frac: f64, color: u32) -> Div {
    let f = frac.clamp(0.0, 1.0) as f32;
    let fill = div().absolute().top_0().h_full().rounded_full().bg(rgb(color)).w(relative(f));
    let fill = if i18n::rtl() { fill.right_0() } else { fill.left_0() };
    div().relative().h(px(5.)).w_full().rounded_full().bg(rgb(LINE)).child(fill)
}

/// Muted wrapping paragraph (pass logical text: `tr`, not `t`).
fn note(text: impl Into<SharedString>) -> Div {
    div().w_full().text_size(px(11.5)).text_color(rgb(MUTED)).when(i18n::rtl(), |d| d.text_right()).child(rtl_text::para(text))
}

fn section(text: impl Into<SharedString>) -> Div {
    div().pt(px(16.)).pb(px(6.)).child(label(text))
}

fn temp_color(t: f64, warn: f64, hot: f64) -> u32 {
    if t >= hot {
        REC
    } else if t >= warn {
        AMBER
    } else {
        OK
    }
}

fn level_color(l: Level) -> u32 {
    match l {
        Level::Good => OK,
        Level::Watch => AMBER,
        Level::Replace => REC,
        Level::Unknown => MUTED,
    }
}

fn pct(p: Option<f64>) -> String {
    p.map(|p| format!("{p:.0}%")).unwrap_or_else(|| "–".into())
}

fn mhz(m: Option<u32>) -> String {
    m.map(|m| trf!("%d MHz", m)).unwrap_or_else(|| "–".into())
}

// ---- view ----------------------------------------------------------------------------------------

impl HealthView {
    fn start_poll(&mut self, cx: &mut Context<Self>) {
        self.polling = true;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            let (gen, running) = (live::generation(), live::running());
            let r = this.update(cx, |v, cx| {
                if gen != v.seen {
                    v.seen = gen;
                    cx.notify();
                }
                if !running {
                    v.polling = false;
                }
                running
            });
            if !matches!(r, Ok(true)) {
                break;
            }
        })
        .detach();
    }

    fn gpu_card(&self, g: &GpuLive) -> Div {
        let vendor = match g.vendor {
            Some(Vendor::Nvidia) => "NVIDIA",
            Some(Vendor::Amd) => "AMD",
            Some(Vendor::Intel) => "Intel",
            _ => "",
        };
        let sub = if g.integrated { format!("{vendor} · {}", tr("Integrated graphics")) } else { vendor.to_owned() };
        let mut c = card().child(card_title("monitor", g.name.clone(), sub.trim_matches([' ', '·']).to_owned()));
        match g.temp {
            Some(tc) => {
                let slow = g.slowdown.unwrap_or(90) as f64;
                c = c.child(big(format!("{tc} °C"), temp_color(tc as f64, (slow - 12.0).min(80.0), slow - 3.0)));
                if let Some(s) = g.slowdown {
                    c = c.child(note(trf!("It slows itself down at %d °C to protect itself.", s)));
                }
            }
            None => {
                c = c.child(div().text_size(px(15.)).text_color(rgb(MUTED)).child(t("Temperature not available")));
                if !g.nvml {
                    c = c.child(note(tr("Windows doesn't report the temperature of this GPU without the maker's own software.")));
                }
            }
        }
        c = c.child(stat(tr("Load"), pct(g.util)));
        if g.vram_total > 0 || g.vram_used.is_some() {
            let used = g.vram_used.map(|u| fmt_bytes(u, true)).unwrap_or_else(|| "–".into());
            let total = if g.vram_total > 0 { fmt_bytes(g.vram_total, true) } else { "–".into() };
            c = c.child(stat(tr("Video memory"), format!("{used} / {total}")));
            if let (Some(u), true) = (g.vram_used, g.vram_total > 0) {
                c = c.child(bar(u as f64 / g.vram_total as f64, ZOOM));
            }
        }
        if g.nvml {
            c = c.child(stat(tr("Core clock"), mhz(g.clock))).child(stat(tr("Memory clock"), mhz(g.mem_clock)));
            let power = match (g.power, g.power_limit) {
                (Some(p), Some(l)) => format!("{p:.0} / {l:.0} W"),
                (Some(p), None) => format!("{p:.0} W"),
                _ => "–".into(),
            };
            c = c.child(stat(tr("Power draw"), power));
            c = c.child(stat(tr("Fan"), g.fan.map(|f| format!("{f}%")).unwrap_or_else(|| tr("Not reported"))));
            let last = settings::get_int("health.lastGameMax", 0);
            if last > 0 {
                c = c.child(stat(tr("Hottest in your last game"), format!("{last} °C")));
            }
        }
        c
    }

    fn cpu_card(&self, s: &Snapshot) -> Div {
        let i = &s.cpu_info;
        let sub = if i.cores > 0 { trf!("%d cores, %d threads", i.cores, i.threads) } else { String::new() };
        let mut c = card().child(card_title("speed", if i.name.is_empty() { tr("Processor") } else { i.name.clone() }, sub));
        match (s.cpu.temp, s.cpu_temp_source) {
            (Some(tc), _) => {
                c = c.child(big(format!("{tc:.0} °C"), temp_color(tc, 75.0, 90.0))).child(note(tr("ACPI zone: a motherboard sensor near the CPU, not the CPU cores themselves.")));
            }
            (None, CpuTempSource::Pending) => {
                c = c.child(div().text_size(px(15.)).text_color(rgb(MUTED)).child("…"));
            }
            (None, CpuTempSource::None | CpuTempSource::AcpiZone) => {
                c = c
                    .child(div().text_size(px(15.)).text_color(rgb(MUTED)).child(t("Temperature not available")))
                    .child(note(tr("Windows doesn't expose CPU temperature without a driver; Kinora doesn't install one because it conflicts with anti-cheat.")));
            }
        }
        c = c.child(stat(tr("Load"), pct(s.cpu.util)));
        if let Some(u) = s.cpu.util {
            c = c.child(bar(u / 100.0, ZOOM));
        }
        let clock = s.cpu.mhz.map(|m| trf!("%.2f GHz", m / 1000.0)).unwrap_or_else(|| "–".into());
        c = c.child(stat(tr("Clock"), clock));
        if i.base_mhz > 0 {
            c = c.child(stat(tr("Base clock"), trf!("%.2f GHz", i.base_mhz as f64 / 1000.0)));
        }
        c
    }

    fn memory_card(&self, s: &Snapshot) -> Div {
        let m = &s.mem;
        let installed: u64 = s.modules.iter().map(|x| x.size).sum();
        let kind = s.modules.iter().map(|x| x.kind.as_str()).find(|k| !k.is_empty()).unwrap_or("");
        let sub = if installed > 0 { format!("{} {kind}", fmt_bytes(installed, true)).trim().to_owned() } else { String::new() };
        let mut c = card().child(card_title("sliders", tr("Memory"), sub));
        if m.total > 0 {
            let frac = m.used as f64 / m.total as f64;
            c = c
                .child(big(format!("{:.0}%", frac * 100.0), if frac > 0.9 { AMBER } else { FG }))
                .child(bar(frac, if frac > 0.9 { AMBER } else { ZOOM }))
                .child(stat(tr("In use"), format!("{} / {}", fmt_bytes(m.used, true), fmt_bytes(m.total, true))));
            if m.commit_limit > 0 {
                c = c.child(stat(tr("Committed"), format!("{} / {}", fmt_bytes(m.commit, true), fmt_bytes(m.commit_limit, true))));
            }
        }
        for (i, md) in s.modules.iter().enumerate() {
            let mut parts = vec![fmt_bytes(md.size, true)];
            if !md.kind.is_empty() {
                parts.push(md.kind.clone());
            }
            if md.speed > 0 {
                parts.push(trf!("%d MT/s", md.speed));
            }
            let maker = format!("{} {}", md.maker, md.part).trim().to_owned();
            c = c.child(
                col()
                    .id(SharedString::from(format!("dimm-{i}")))
                    .w_full()
                    .pt(px(4.))
                    .child(stat(if md.slot.is_empty() { trf!("Module %d", i + 1) } else { md.slot.clone() }, parts.join(" · ")))
                    .when(!maker.is_empty(), |d| d.child(div().text_size(px(11.)).text_color(rgb(FAINT)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(v(maker)))),
            );
        }
        if let Some((rated, speed)) = s.modules.iter().find_map(|m| m.faster_rating().map(|r| (r, m.speed))) {
            c = c.child(note(trf!(
                "Your memory is rated for %d MT/s but runs at %d MT/s. Turning on XMP / EXPO in the BIOS can make games smoother.",
                rated,
                speed
            )));
        }
        c
    }

    fn disk_row(&self, i: usize, d: &Disk) -> Stateful<Div> {
        let title = if d.letters.is_empty() { d.model.clone() } else { format!("{}  {}", d.letters.join(" "), d.model) };
        let mut sub = vec![tr(d.kind.label())];
        if d.size > 0 {
            sub.push(fmt_bytes(d.size, false));
        }
        if !d.bus.is_empty() && d.kind != Kind::Nvme {
            sub.push(d.bus.clone());
        }
        let badge = div()
            .flex_none()
            .px(px(10.))
            .py(px(3.))
            .rounded(px(7.))
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(level_color(d.level)))
            .bg(rgb(RAISE2))
            .child(t(d.level.label()));
        let mut facts: Vec<String> = Vec::new();
        if let Some(tc) = d.temperature() {
            facts.push(trf!("%d °C", tc));
        }
        if let Some(h) = d.hours() {
            facts.push(trf!("Powered on %ls hours", fmt_count(h)));
        }
        if let Some(n) = &d.nvme {
            if n.written_bytes > 0 {
                facts.push(trf!("%ls written", fmt_bytes(n.written_bytes, false)));
            }
            if n.unsafe_shutdowns > 0 {
                facts.push(trf!("%ls unsafe shutdowns", fmt_count(n.unsafe_shutdowns)));
            }
        }
        if let Some(sc) = d.start_stop.or(d.ata.as_ref().and_then(|a| a.power_cycles)).or(d.nvme.as_ref().map(|n| n.power_cycles)).filter(|c| *c > 0) {
            facts.push(trf!("%ls power cycles", fmt_count(sc)));
        }
        let mut body = col()
            .flex_1()
            .min_w_0()
            .gap(px(3.))
            .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(rgb(FG)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(v(title)))
            .child(div().text_size(px(11.5)).text_color(rgb(MUTED)).child(v(sub.join(" · "))));
        for r in &d.reasons {
            body = body.child(note(r.text()).text_color(rgb(if d.level >= Level::Watch { FG } else { MUTED })));
        }
        let advice = disks::advice(d.level);
        if !advice.is_empty() {
            body = body.child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(rgb(level_color(d.level))).when(i18n::rtl(), |x| x.text_right()).child(rtl_text::tpara(advice)));
        }
        if !facts.is_empty() {
            body = body.child(div().text_size(px(11.5)).text_color(rgb(FAINT)).child(v(facts.join("  ·  "))));
        }
        if d.kind == Kind::Hdd && d.needs_admin_for_details() {
            body = body.child(note(tr("Bad-sector counts need administrator rights: use \"Read detailed health\".")));
        }
        hrow()
            .id(SharedString::from(format!("disk-{i}")))
            .w_full()
            .items_start()
            .gap(px(12.))
            .p(px(12.))
            .rounded(px(10.))
            .bg(rgb(RAISE))
            .child(icon("drive", 18., level_color(d.level)))
            .child(body)
            .child(badge)
    }

    fn disks(&self, s: &Snapshot, cx: &mut Context<Self>) -> Div {
        let busy = s.disks_loading;
        let want_admin = !live::has_detailed() && s.disks.iter().any(|d| d.needs_admin_for_details());
        let mut head = hrow().w_full().gap(px(8.)).child(div().flex_1().child(section(tr("Disks"))));
        if want_admin {
            head = head.child(button("disk-admin", tr("Read detailed health")).when(busy, |d| d.opacity(0.4)).on_click(cx.listener(|_, _, _, cx| {
                live::read_detailed();
                cx.notify();
            })));
        }
        head = head.child(button("disk-refresh", tr("Refresh")).child(icon("refresh", 12., FG)).when(busy, |d| d.opacity(0.4)).on_click(cx.listener(|_, _, _, cx| {
            live::refresh_disks();
            cx.notify();
        })));
        let mut list = col().w_full().gap(px(8.)).child(head);
        if want_admin {
            list = list.child(note(tr("Detailed health (SMART) needs one administrator prompt. Kinora only reads; nothing on your disks changes.")));
        }
        if !s.admin_status.is_empty() {
            list = list.child(note(tr(&s.admin_status)));
        }
        if busy && s.disks.is_empty() {
            list = list.child(note(tr("Reading disk health…")));
        }
        if !s.disks_error.is_empty() {
            list = list.child(note(tr("Could not read disk health")));
        }
        if s.disks_loaded && s.disks.is_empty() && s.disks_error.is_empty() && !busy {
            list = list.child(note(tr("No disks found")));
        }
        for (i, d) in s.disks.iter().enumerate() {
            list = list.child(self.disk_row(i, d));
        }
        list
    }

    fn batteries(&self, s: &Snapshot) -> Option<Div> {
        if s.batteries.is_empty() {
            return None;
        }
        let mut list = col().w_full().gap(px(8.)).child(section(tr("Battery")));
        for b in &s.batteries {
            let mut c = card().child(card_title("flag", if b.name.is_empty() { tr("Battery") } else { b.name.clone() }, ""));
            match b.wear() {
                Some(w) => {
                    let color = if w >= 40.0 { REC } else if w >= 20.0 { AMBER } else { OK };
                    c = c
                        .child(big(trf!("%.0f%% worn", w), color))
                        .child(bar(1.0 - w / 100.0, color))
                        .child(stat(tr("Holds now"), format!("{:.1} Wh", b.full as f64 / 1000.0)))
                        .child(stat(tr("Held when new"), format!("{:.1} Wh", b.design as f64 / 1000.0)));
                    if w >= 40.0 {
                        c = c.child(note(tr("The battery has lost a lot of capacity; a replacement will bring back the battery life.")));
                    }
                }
                None => c = c.child(note(tr("This battery does not report its capacity."))),
            }
            if b.cycles > 0 {
                c = c.child(stat(tr("Charge cycles"), fmt_count(b.cycles as u64)));
            }
            if let Some(ch) = b.charge {
                c = c.child(stat(if b.charging { tr("Charging") } else { tr("Charge") }, format!("{ch}%")));
            }
            list = list.child(c);
        }
        Some(list)
    }
}

impl Render for HealthView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        live::keepalive();
        if !self.polling {
            self.start_poll(cx);
        }
        let s = live::snapshot();
        self.seen = live::generation();

        // Equal-width cards in a grid (cells of a row share its height): no uneven wrapping.
        let n_cards = if s.sampled { s.gpus.len().max(1) } else { 0 } + 2;
        let mut cards = even_grid(grid_cols_for(content_width(window), 260., n_cards as u16));
        if s.sampled {
            for g in &s.gpus {
                cards = cards.child(self.gpu_card(g));
            }
            if s.gpus.is_empty() {
                cards = cards.child(card().child(card_title("monitor", tr("Graphics"), "")).child(note(tr("No graphics adapter reported"))));
            }
        }
        cards = cards.child(self.cpu_card(&s)).child(self.memory_card(&s));

        let body = col()
            .w_full()
            .gap(px(SP_ROW))
            .when(!s.sampled, |d| d.child(note(tr("Reading sensors…"))))
            .child(cards)
            .child(self.disks(&s, cx))
            .when_some(self.batteries(&s), |d, b| d.child(b));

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
                    .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t("Temperatures & health")))
                    .child(div().text_size(px(11.5)).text_color(rgb(MUTED)).child(t("Updates every 2 seconds while open"))),
            )
            .child(div().id("health-body").flex_1().min_h_0().overflow_y_scroll().child(body))
    }
}
