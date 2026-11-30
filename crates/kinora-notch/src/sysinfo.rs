//! Optional CPU / memory pill. Sampled only while it is on screen.

use kinora_shell_core::gfx::{self, Align};
use kinora_shell_core::runtime::{self, TimerId};
use kinora_shell_core::{settings, tr, trf, util};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

use crate::island::with;
use crate::view::*;

#[derive(Default)]
pub struct SysPill {
    timer: TimerId,
    cpu: f32,
    ram: f32,
    used_gb: f64,
    total_gb: f64,
    idle: u64,
    total: u64,
}

fn ft(f: FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

impl SysPill {
    fn sample(&mut self) {
        let (mut idle, mut kern, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        if unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kern), Some(&mut user)) }.is_ok() {
            let (i, t) = (ft(idle), ft(kern) + ft(user)); // kernel time includes idle time
            if self.total != 0 && t > self.total {
                let (dt, di) = (t - self.total, i.saturating_sub(self.idle));
                self.cpu = (1.0 - di as f32 / dt as f32).clamp(0.0, 1.0);
            }
            self.idle = i;
            self.total = t;
        }
        let mut ms = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        if unsafe { GlobalMemoryStatusEx(&mut ms) }.is_ok() {
            self.ram = ms.dwMemoryLoad as f32 / 100.0;
            self.total_gb = ms.ullTotalPhys as f64 / 1_073_741_824.0;
            self.used_gb = (ms.ullTotalPhys - ms.ullAvailPhys) as f64 / 1_073_741_824.0;
        }
    }

    pub fn stop(&mut self) {
        runtime::cancel(std::mem::take(&mut self.timer));
    }

    #[allow(clippy::too_many_arguments)]
    fn bar(&self, v: &mut View, r: Rect, y: f32, lbl: &str, val: f32, right: &str, a: f32) {
        let (dim, fg) = (v.dim(a), v.fg(a));
        v.label(lbl, v.mir(rc(r.left, y, r.left + 70.0, y + 22.0), r), dim, 12.0);
        let c = if val > 0.85 {
            gfx::rgba(0xFF453A, a)
        } else if val > 0.6 {
            gfx::rgba(0xFF9F0A, a)
        } else {
            v.accent(a)
        };
        let tr_ = v.mir(rc(r.left + 74.0, y + 8.0, r.right - 96.0, y + 14.0), r);
        v.progress(tr_, val, a, c);
        v.label_ex(right, v.mir(rc(r.right - 90.0, y, r.right, y + 22.0), r), fg, 12.0, false, Align::Trailing, false);
    }
}

impl Activity for SysPill {
    fn active(&self) -> bool {
        settings::get_bool("notch.sys", false)
    }
    fn compact_width(&self) -> f32 {
        210.0
    }
    fn paint_compact(&mut self, v: &mut View, r: Rect, a: f32) {
        let (ac, fg) = (v.accent(a), v.fg(a));
        v.icon("\u{E9D9}", v.mir(rc(r.left, r.top, r.left + 22.0, r.bottom), r), ac, 13.0);
        let mid = (r.left + 28.0 + r.right) / 2.0;
        v.label(&trf!("CPU %d%%", (self.cpu * 100.0).round() as i32), v.mir(rc(r.left + 28.0, r.top, mid, r.bottom), r), fg, 12.0);
        v.label_ex(&trf!("RAM %d%%", (self.ram * 100.0).round() as i32), v.mir(rc(mid, r.top, r.right, r.bottom), r), fg, 12.0, false, Align::Trailing, false);
    }
    fn expanded_size(&self) -> (f32, f32) {
        (340.0, 112.0)
    }
    fn paint_expanded(&mut self, v: &mut View, r: Rect, a: f32) {
        self.bar(v, r, r.top, &tr("CPU"), self.cpu, &format!("{}%", (self.cpu * 100.0).round() as i32), a);
        let mem = format!("{:.1} / {:.0} GB", self.used_gb, self.total_gb);
        self.bar(v, r, r.top + 26.0, &tr("Memory"), self.ram, &mem, a);
        v.chip(1, v.mir(rc(r.right - 130.0, r.bottom - 28.0, r.right, r.bottom), r), Some("\u{E9D9}"), &tr("Task Manager"), a, false);
    }
    fn on_action(&mut self, _c: &mut Ctl, id: i32) {
        if id == 1 {
            util::open("taskmgr.exe", "", false);
        }
    }
    fn on_show(&mut self, _c: &mut Ctl, shown: bool, _expanded: bool) {
        self.stop();
        if !shown {
            return;
        }
        self.sample();
        self.timer = runtime::every(1500, || {
            with(|n, c| {
                n.acts.sys.sample();
                c.redraw();
            })
        });
    }
}
