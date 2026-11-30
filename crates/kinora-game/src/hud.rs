//! In-game performance HUD: a click-through, top-most panel in a corner of the game's monitor
//! (the one overlay the user turns on, rule 2). Samples every 2 s on a background-mode worker
//! — PDH (CPU/GPU/VRAM) and ETW FPS ([`crate::fps`]) — **only while it is visible**; hiding
//! it stops the worker and destroys the window.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{bounded, Sender};
use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, RECT};
use windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT_SEMI_BOLD;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::System::Performance::*;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::SystemInformation::{GetLocalTime, GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{GetSystemTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsWindow};

use kinora_shell_core::gfx::{self, Align, Canvas, Color, Surface, SurfaceCtx, SurfaceHandler, TextStyle};
use kinora_shell_core::{runtime, settings, tr, util};

use crate::{boost, fps};

/// One sample.
#[derive(Clone, Debug, Default)]
pub struct Metrics {
    /// Frames per second (None = unknown).
    pub fps: Option<f64>,
    /// CPU %.
    pub cpu: Option<f64>,
    /// GPU % (game's 3D engine when known, else total).
    pub gpu: Option<f64>,
    /// RAM in use / total (bytes).
    pub ram_used: u64,
    /// Total RAM.
    pub ram_total: u64,
    /// Dedicated video memory in use (None = unknown).
    pub vram_used: Option<u64>,
    /// Dedicated video memory of the biggest adapter.
    pub vram_total: u64,
    /// Game working set.
    pub game_ram: u64,
}

// ---- sampling (worker) -----------------------------------------------------------------------------

struct Sampler {
    q: PDH_HQUERY,
    gpu: PDH_HCOUNTER,
    vram: PDH_HCOUNTER,
    idle: u64,
    kern: u64,
    user: u64,
    vram_total: u64,
}

fn ft(f: FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

fn vram_total() -> u64 {
    unsafe {
        let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() else { return 0 };
        let mut best = 0u64;
        let mut i = 0;
        while let Ok(a) = f.EnumAdapters1(i) {
            if let Ok(d) = a.GetDesc1() {
                if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0 {
                    best = best.max(d.DedicatedVideoMemory as u64);
                }
            }
            i += 1;
        }
        let _ = f.as_raw();
        best
    }
}

fn ram() -> (u64, u64) {
    let mut ms = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    if unsafe { GlobalMemoryStatusEx(&mut ms) }.is_ok() {
        (ms.ullTotalPhys - ms.ullAvailPhys, ms.ullTotalPhys)
    } else {
        (0, 0)
    }
}

impl Sampler {
    fn open() -> Sampler {
        let mut s = Sampler { q: PDH_HQUERY::default(), gpu: PDH_HCOUNTER::default(), vram: PDH_HCOUNTER::default(), idle: 0, kern: 0, user: 0, vram_total: 0 };
        unsafe {
            if PdhOpenQueryW(PCWSTR::null(), 0, &mut s.q) != 0 {
                s.q = PDH_HQUERY::default();
            } else {
                if PdhAddEnglishCounterW(s.q, w!("\\GPU Engine(*engtype_3D)\\Utilization Percentage"), 0, &mut s.gpu) != 0 {
                    s.gpu = PDH_HCOUNTER::default();
                }
                if PdhAddEnglishCounterW(s.q, w!("\\GPU Adapter Memory(*)\\Dedicated Usage"), 0, &mut s.vram) != 0 {
                    s.vram = PDH_HCOUNTER::default();
                }
                PdhCollectQueryData(s.q);
            }
            let (mut a, mut b, mut c) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
            if GetSystemTimes(Some(&mut a), Some(&mut b), Some(&mut c)).is_ok() {
                (s.idle, s.kern, s.user) = (ft(a), ft(b), ft(c));
            }
        }
        s.vram_total = vram_total();
        s
    }

    fn close(&mut self) {
        if !self.q.is_invalid() {
            unsafe { PdhCloseQuery(self.q) };
        }
        self.q = PDH_HQUERY::default();
    }

    fn each(&self, c: PDH_HCOUNTER, fmt: PDH_FMT, mut f: impl FnMut(&str, &PDH_FMT_COUNTERVALUE)) {
        if c.is_invalid() {
            return;
        }
        unsafe {
            let (mut bytes, mut count) = (0u32, 0u32);
            if PdhGetFormattedCounterArrayW(c, fmt, &mut bytes, &mut count, None) != PDH_MORE_DATA || bytes == 0 {
                return;
            }
            let mut buf = vec![0u64; (bytes as usize).div_ceil(8)];
            let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            if PdhGetFormattedCounterArrayW(c, fmt, &mut bytes, &mut count, Some(items)) != 0 {
                return;
            }
            for i in 0..count as usize {
                let it = &*items.add(i);
                let st = it.FmtValue.CStatus;
                if st == PDH_CSTATUS_VALID_DATA || st == PDH_CSTATUS_NEW_DATA {
                    f(&util::from_pwstr(it.szName.0), &it.FmtValue);
                }
            }
        }
    }

    fn sample(&mut self, pid: u32) -> Metrics {
        let mut m = Metrics::default();
        unsafe {
            let (mut a, mut b, mut c) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
            if GetSystemTimes(Some(&mut a), Some(&mut b), Some(&mut c)).is_ok() {
                let (i, k, u) = (ft(a), ft(b), ft(c));
                let (di, dk, du) = (i.wrapping_sub(self.idle), k.wrapping_sub(self.kern), u.wrapping_sub(self.user));
                if dk + du > 0 {
                    m.cpu = Some((100.0 * (dk + du).saturating_sub(di) as f64 / (dk + du) as f64).clamp(0.0, 100.0));
                }
                (self.idle, self.kern, self.user) = (i, k, u);
            }
        }
        (m.ram_used, m.ram_total) = ram();
        if pid != 0 {
            unsafe {
                if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                    let sz = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
                    let mut pmc = PROCESS_MEMORY_COUNTERS { cb: sz, ..Default::default() };
                    if GetProcessMemoryInfo(h, &mut pmc, sz).is_ok() {
                        m.game_ram = pmc.WorkingSetSize as u64;
                    }
                    let _ = CloseHandle(h);
                }
            }
        }
        m.vram_total = self.vram_total;
        if !self.q.is_invalid() && unsafe { PdhCollectQueryData(self.q) } == 0 {
            let tag = format!("pid_{pid}_");
            let (mut total, mut game, mut any) = (0.0, 0.0, false);
            self.each(self.gpu, PDH_FMT_DOUBLE, |name, v| {
                let d = unsafe { v.Anonymous.doubleValue };
                total += d;
                if pid != 0 && name.contains(&tag) {
                    game += d;
                    any = true;
                }
            });
            if !self.gpu.is_invalid() {
                m.gpu = Some((if any { game } else { total }).clamp(0.0, 100.0));
            }
            let (mut sum, mut any) = (0u64, false);
            self.each(self.vram, PDH_FMT_LARGE, |_, v| {
                sum += unsafe { v.Anonymous.largeValue }.max(0) as u64;
                any = true;
            });
            if any {
                m.vram_used = Some(sum);
            }
        }
        m
    }
}

static SAMPLE_PID: AtomicU32 = AtomicU32::new(0);
static GEN: AtomicU64 = AtomicU64::new(0);

struct Worker {
    stop: Sender<()>,
    join: JoinHandle<()>,
}

fn start_worker() -> Option<Worker> {
    let (tx, rx) = bounded::<()>(1);
    let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let join = std::thread::Builder::new()
        .name("kinora-game-hud".into())
        .spawn(move || {
            boost::background_thread(true);
            let mut s = Sampler::open();
            let mut fps_pid = 0u32;
            loop {
                // FPS (ETW) follows the game pid and the "Measure FPS" setting.
                let pid = SAMPLE_PID.load(Ordering::SeqCst);
                let want_fps = pid != 0 && settings::get_bool("game.fps", true) && boost::elevated();
                if !want_fps && fps::running() {
                    fps::stop();
                    fps_pid = 0;
                } else if want_fps && !fps::running() {
                    fps::start(pid);
                    fps_pid = pid;
                } else if want_fps && fps_pid != pid {
                    fps::set_pid(pid);
                    fps_pid = pid;
                }
                if rx.recv_timeout(Duration::from_secs(2)) != Err(crossbeam_channel::RecvTimeoutError::Timeout) {
                    break;
                }
                let mut m = s.sample(SAMPLE_PID.load(Ordering::SeqCst));
                m.fps = fps::sample();
                runtime::post(move || {
                    if GEN.load(Ordering::SeqCst) == gen {
                        deliver(m)
                    }
                });
            }
            fps::stop();
            s.close();
            boost::background_thread(false);
        })
        .ok()?;
    Some(Worker { stop: tx, join })
}

impl Worker {
    fn stop(self) {
        GEN.fetch_add(1, Ordering::SeqCst);
        let _ = self.stop.send(());
        let _ = self.join.join();
    }
}

// ---- the panel (shell thread) -------------------------------------------------------------------------

fn fmt_gb(b: u64) -> String {
    format!("{:.1}", b as f64 / (1024.0 * 1024.0 * 1024.0))
}

fn pct(v: Option<f64>) -> String {
    v.map(|v| format!("{v:.0}%")).unwrap_or_else(|| "—".into())
}

/// `m:ss` / `h:mm:ss`.
pub fn hms(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    let (h, m) = (s / 3600, (s / 60) % 60);
    if h > 0 {
        format!("{h}:{m:02}:{:02}", s % 60)
    } else {
        format!("{m}:{:02}", s % 60)
    }
}

struct Panel {
    pid: u32,
    game: HWND,
    t0: f64,
    m: Metrics,
    rows: Vec<(String, String)>,
    compact: String,
    fps_color: Color,
}

impl Panel {
    fn build(&mut self) {
        let th = gfx::theme();
        let m = &self.m;
        let fps = if settings::get_bool("game.fps", true) && !boost::elevated() {
            tr("run as admin")
        } else {
            m.fps.map(|f| format!("{f:.0}")).unwrap_or_else(|| "—".into())
        };
        self.fps_color = match m.fps {
            None => th.text_dim,
            Some(f) if f >= 60.0 => gfx::rgba(0x59D973, 1.0),
            Some(f) if f >= 30.0 => gfx::rgba(0xFAC740, 1.0),
            Some(_) => gfx::rgba(0xFA6159, 1.0),
        };
        let mut rows = vec![(tr("FPS"), fps), (tr("CPU"), pct(m.cpu)), (tr("GPU"), pct(m.gpu))];
        if m.ram_total > 0 {
            rows.push((tr("RAM"), format!("{} / {} GB", fmt_gb(m.ram_used), fmt_gb(m.ram_total))));
        }
        if let Some(v) = m.vram_used {
            let tot = if m.vram_total > 0 { format!(" / {}", fmt_gb(m.vram_total)) } else { String::new() };
            rows.push((tr("VRAM"), format!("{}{tot} GB", fmt_gb(v))));
        }
        let game_ram = (m.game_ram > 0).then(|| (tr("Game RAM"), format!("{} GB", fmt_gb(m.game_ram))));
        let st = unsafe { GetLocalTime() };
        let clock = (tr("Time"), format!("{:02}:{:02}", st.wHour, st.wMinute));
        let mut compact: Vec<String> = rows.iter().map(|(a, b)| format!("{a} {b}")).collect();
        compact.push(format!("{} {}", clock.0, clock.1));
        if let Some(g) = game_ram {
            rows.push(g);
        }
        rows.push(clock);
        if self.t0 > 0.0 {
            rows.push((tr("Session"), hms(util::now() - self.t0)));
        }
        self.rows = rows;
        self.compact = compact.join("   ");
    }

    fn compact_layout() -> bool {
        settings::get_int("game.overlayLayout", 1) == 0
    }

    fn style() -> TextStyle {
        TextStyle { size: 12.5, weight: DWRITE_FONT_WEIGHT_SEMI_BOLD, ..Default::default() }
    }

    /// Window bounds (physical px) for the current content.
    fn place(&self) -> (RECT, f32) {
        let g = if !self.game.0.is_null() && unsafe { IsWindow(Some(self.game)) }.as_bool() { self.game } else { unsafe { GetForegroundWindow() } };
        let mon = unsafe { MonitorFromWindow(g, MONITOR_DEFAULTTOPRIMARY) };
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        unsafe {
            let _ = GetMonitorInfoW(mon, &mut mi);
        }
        let s = gfx::dpi_scale_for(mon);
        let (w, h) = if Self::compact_layout() {
            (gfx::measure(&self.compact, 4000.0, &Self::style()).0 + 28.0, 32.0)
        } else {
            (216.0, 16.0 + self.rows.len() as f32 * 21.0)
        };
        let pw = ((w + 24.0) * s).round() as i32;
        let ph = ((h + 24.0) * s).round() as i32;
        let corner = settings::get_int("game.overlayCorner", 0);
        let margin = (8.0 * s).round() as i32;
        let rc = mi.rcMonitor;
        let x = if corner == 1 || corner == 3 { rc.right - pw - margin } else { rc.left + margin };
        let y = if corner >= 2 { rc.bottom - ph - margin } else { rc.top + margin };
        (RECT { left: x, top: y, right: x + pw, bottom: y + ph }, settings::get_num("game.overlayOpacity", 0.9).clamp(0.2, 1.0) as f32)
    }
}

impl SurfaceHandler for Panel {
    fn paint(&mut self, c: &mut Canvas<'_>) {
        let th = gfx::theme();
        let compact = Self::compact_layout();
        let r = gfx::rect(12.0, 12.0, c.width() - 12.0, c.height() - 12.0);
        let rad = if compact { 16.0 } else { 14.0 };
        c.fill_round(r, rad, th.background.with_alpha(0.86));
        c.stroke_round(r, rad, th.stroke, 1.0);
        let val = Self::style().align(Align::Trailing);
        if compact {
            c.text(&self.compact, gfx::rect(r.left + 8.0, r.top, r.right - 8.0, r.bottom), th.text, &val.align(Align::Center));
            return;
        }
        let lab = TextStyle::new(12.5);
        let mut y = r.top + 8.0;
        for (i, (l, v)) in self.rows.iter().enumerate() {
            let row = gfx::rect(r.left + 12.0, y, r.right - 12.0, y + 21.0);
            c.text(l, row, th.text_dim, &lab); // Leading/Trailing mirror automatically in RTL
            c.text(v, row, if i == 0 { self.fps_color } else { th.text }, &val);
            y += 21.0;
        }
    }
    fn hit(&mut self, _cx: &SurfaceCtx, _x: f32, _y: f32) -> bool {
        false
    }
}

struct Hud {
    surface: Surface<Panel>,
    worker: Option<Worker>,
}

thread_local! {
    static HUD: RefCell<Option<Hud>> = const { RefCell::new(None) };
}

fn relayout(s: &Surface<Panel>) {
    let (b, op) = {
        let mut p = s.state_mut();
        p.build();
        p.place()
    };
    if s.bounds() != b {
        s.set_bounds(b);
    }
    s.set_opacity(op);
    s.invalidate();
}

fn deliver(m: Metrics) {
    HUD.with(|h| {
        if let Some(h) = h.borrow().as_ref() {
            if h.surface.visible() {
                h.surface.state_mut().m = m;
                relayout(&h.surface);
            }
        }
    });
}

/// Show or hide the HUD for process `pid` / window `game` (session start `t0`, 0 = none).
/// Hiding destroys the window and stops all sampling. Shell thread.
pub fn show(on: bool, pid: u32, game: HWND, t0: f64) {
    if !on {
        let old = HUD.with(|h| h.borrow_mut().take());
        if let Some(mut h) = old {
            if let Some(w) = h.worker.take() {
                w.stop();
            }
            h.surface.destroy();
        }
        SAMPLE_PID.store(0, Ordering::SeqCst);
        crate::api::set_hud(false);
        return;
    }
    let exists = HUD.with(|h| h.borrow().is_some());
    if !exists {
        let panel = Panel { pid, game, t0, m: Metrics::default(), rows: Vec::new(), compact: String::new(), fps_color: gfx::theme().text };
        let Ok(surface) = Surface::create("Kinora Game HUD", true, true, panel) else {
            util::log("game: could not create the HUD");
            return;
        };
        HUD.with(|h| *h.borrow_mut() = Some(Hud { surface, worker: None }));
    }
    SAMPLE_PID.store(pid, Ordering::SeqCst);
    HUD.with(|h| {
        let mut hb = h.borrow_mut();
        let Some(hud) = hb.as_mut() else { return };
        {
            let mut p = hud.surface.state_mut();
            (p.pid, p.game, p.t0) = (pid, game, t0);
            let (used, total) = ram(); // cheap; everything else comes from the worker
            p.m = Metrics { ram_used: used, ram_total: total, ..Default::default() };
        }
        relayout(&hud.surface);
        hud.surface.show(true);
        if hud.worker.is_none() {
            hud.worker = start_worker();
        }
    });
    crate::api::set_hud(true);
}

/// Is the HUD visible?
pub fn visible() -> bool {
    HUD.with(|h| h.borrow().as_ref().map(|h| h.surface.visible()).unwrap_or(false))
}

/// The game changed / ended while the HUD stays (pid 0 = no game).
pub fn set_game(pid: u32, game: HWND, t0: f64) {
    SAMPLE_PID.store(pid, Ordering::SeqCst);
    HUD.with(|h| {
        if let Some(h) = h.borrow().as_ref() {
            {
                let mut p = h.surface.state_mut();
                (p.pid, p.game, p.t0) = (pid, game, t0);
            }
            relayout(&h.surface);
        }
    });
}

/// Settings changed (corner, layout, opacity, FPS).
pub fn reload() {
    HUD.with(|h| {
        if let Some(h) = h.borrow().as_ref() {
            relayout(&h.surface);
        }
    });
}

/// Pid shown by the HUD (0 = none).
pub fn pid() -> u32 {
    HUD.with(|h| h.borrow().as_ref().map(|h| h.surface.state().pid).unwrap_or(0))
}

/// Re-assert the HUD's top-most spot (a game that regains focus puts itself above it).
pub fn raise() {
    HUD.with(|h| {
        if let Ok(h) = h.try_borrow() {
            if let Some(h) = h.as_ref() {
                h.surface.raise();
            }
        }
    });
}
