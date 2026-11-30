//! Win32 side: window enumeration, monitors, frames and placement, command lines, Explorer
//! folders, editor folders, virtual desktops, default browser. Callable from any thread that
//! holds a [`ComGuard`] (and a [`DpiGuard`] so coordinates are physical pixels).

use std::collections::HashMap;
use std::path::PathBuf;

use kinora_shell_core::{gfx, shell, util};
use windows::core::{Interface, PCWSTR};
use windows::Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT, UNICODE_STRING, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayDevicesW, GetMonitorInfoW, MonitorFromRect, MonitorFromWindow, DISPLAY_DEVICEW, HMONITOR, MONITORINFO, MONITORINFOEXW,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, IDispatch, CLSCTX_ALL, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Registry::{HKEY_CLASSES_ROOT, HKEY_CURRENT_USER};
use windows::Win32::System::Threading::{GetCurrentProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Shell::{IShellWindows, IVirtualDesktopManager, IWebBrowserApp, ShellWindows, VirtualDesktopManager};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::cmdline;
use crate::matching::{file_name, is_code_editor};
use crate::model::{IRect, MonitorSig, WinState};

// ---- guards -------------------------------------------------------------------------------------

/// COM (STA) for the current thread for the guard's lifetime.
pub struct ComGuard(bool);

impl ComGuard {
    /// Initialise COM (no-op when the thread already has another apartment).
    pub fn new() -> ComGuard {
        ComGuard(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}

impl Default for ComGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// Per-monitor-v2 DPI awareness for the current thread (physical pixels everywhere).
pub struct DpiGuard(DPI_AWARENESS_CONTEXT);

impl DpiGuard {
    /// Switch the thread; the previous context is restored on drop.
    pub fn new() -> DpiGuard {
        DpiGuard(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}

impl Default for DpiGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for DpiGuard {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                SetThreadDpiAwarenessContext(self.0);
            }
        }
    }
}

// ---- conversions --------------------------------------------------------------------------------

/// `HWND` from the integer kept in models.
pub fn hwnd(h: isize) -> HWND {
    HWND(h as *mut core::ffi::c_void)
}

fn irect(r: &RECT) -> IRect {
    IRect::new(r.left, r.top, r.right, r.bottom)
}

fn rect(r: &IRect) -> RECT {
    RECT { left: r.l, top: r.t, right: r.r, bottom: r.b }
}

// ---- monitors -----------------------------------------------------------------------------------

/// Current monitors with their handles, primary first, then left to right.
pub fn monitors() -> Vec<(HMONITOR, MonitorSig)> {
    let mut v: Vec<(HMONITOR, MonitorSig)> = gfx::monitors()
        .into_iter()
        .map(|m| {
            let mut mi = MONITORINFOEXW::default();
            mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            unsafe {
                let _ = GetMonitorInfoW(m.handle, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO);
            }
            let device = util::from_wide(&mi.szDevice);
            let (mut device_id, mut name) = (String::new(), String::new());
            let mut dd = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
            let dw = util::wide(&device);
            if unsafe { EnumDisplayDevicesW(PCWSTR(dw.as_ptr()), 0, &mut dd, EDD_GET_DEVICE_INTERFACE_NAME) }.as_bool() {
                device_id = util::from_wide(&dd.DeviceID);
                name = util::from_wide(&dd.DeviceString);
            }
            let sig = MonitorSig { device, device_id, name, rect: irect(&m.rect), work: irect(&m.work), scale: m.scale, primary: m.primary };
            (m.handle, sig)
        })
        .collect();
    v.sort_by_key(|(_, s)| (!s.primary, s.rect.l, s.rect.t));
    v
}

/// Index in `mons` of the monitor showing most of `h` (or nearest to `r` when given).
pub fn monitor_index(mons: &[(HMONITOR, MonitorSig)], h: HWND, r: Option<&IRect>) -> usize {
    let hm = match r {
        Some(r) => unsafe { MonitorFromRect(&rect(r), MONITOR_DEFAULTTONEAREST) },
        None => unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) },
    };
    mons.iter().position(|(m, _)| *m == hm).unwrap_or(0)
}

// ---- windows ------------------------------------------------------------------------------------

/// An app window as needed for capture / restore.
#[derive(Clone, Debug)]
pub struct WinInfo {
    /// Handle.
    pub hwnd: isize,
    /// App id.
    pub app_id: String,
    /// Exe path of the owning process (for UWP frames: the real app when resolvable).
    pub exe: String,
    /// Process id.
    pub pid: u32,
    /// Title.
    pub title: String,
    /// Minimized?
    pub minimized: bool,
    /// Maximized?
    pub maximized: bool,
    /// Runs elevated / protected (cannot be moved by us).
    pub elevated: bool,
}

fn title_of(h: HWND) -> String {
    let mut b = [0u16; 512];
    let n = unsafe { GetWindowTextW(h, &mut b) };
    util::from_wide(&b[..n.max(0) as usize])
}

fn pid_of(h: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

/// Every app window (what the taskbar shows, other virtual desktops included), front to back,
/// without Kinora's own windows.
pub fn app_windows() -> Vec<WinInfo> {
    app_windows_cached(&mut HashMap::new())
}

/// [`app_windows`] reusing what `cache` knows about windows seen before (app id, exe,
/// elevation; title and state are always re-read). For polling during a restore.
pub fn app_windows_cached(cache: &mut HashMap<isize, WinInfo>) -> Vec<WinInfo> {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> windows::core::BOOL {
        let v = unsafe { &mut *(lp.0 as *mut Vec<isize>) };
        v.push(h.0 as isize);
        true.into()
    }
    let mut hs: Vec<isize> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut hs as *mut _ as isize));
    }
    let me = unsafe { GetCurrentProcessId() };
    cache.retain(|h, _| hs.contains(h));
    hs.into_iter()
        .filter_map(|x| {
            let h = hwnd(x);
            if !shell::is_app_window(h) {
                return None;
            }
            let pid = pid_of(h);
            if pid == me {
                return None;
            }
            if let Some(c) = cache.get_mut(&x).filter(|c| c.pid == pid) {
                c.title = title_of(h);
                c.minimized = unsafe { IsIconic(h).as_bool() };
                c.maximized = unsafe { IsZoomed(h).as_bool() };
                return Some(c.clone());
            }
            let app_id = shell::app_id_for(h);
            let exe = if util::class_name(h) == "ApplicationFrameWindow" { String::new() } else { shell::exe_of(pid) };
            let w = WinInfo {
                hwnd: x,
                app_id,
                exe,
                pid,
                title: title_of(h),
                minimized: unsafe { IsIconic(h).as_bool() },
                maximized: unsafe { IsZoomed(h).as_bool() },
                elevated: shell::is_elevated(pid),
            };
            cache.insert(x, w.clone());
            Some(w)
        })
        .collect()
}

/// Is `h` still a window?
pub fn alive(h: isize) -> bool {
    unsafe { IsWindow(Some(hwnd(h))).as_bool() }
}

/// Current title.
pub fn title(h: isize) -> String {
    title_of(hwnd(h))
}

/// Window rectangle (including invisible resize borders).
pub fn window_rect(h: isize) -> IRect {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd(h), &mut r);
    }
    irect(&r)
}

/// Visible frame (DWM extended frame bounds; window rect when unavailable).
pub fn frame_rect(h: isize) -> IRect {
    let mut r = RECT::default();
    let ok = unsafe { DwmGetWindowAttribute(hwnd(h), DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut RECT as *mut _, std::mem::size_of::<RECT>() as u32) }.is_ok();
    if ok && r.right > r.left {
        irect(&r)
    } else {
        window_rect(h)
    }
}

/// Invisible border widths `(left, top, right, bottom)` of a shown, non-minimized window.
pub fn margins(h: isize) -> (i32, i32, i32, i32) {
    if unsafe { IsIconic(hwnd(h)).as_bool() } {
        return estimated_margins(h);
    }
    let w = window_rect(h);
    let f = frame_rect(h);
    let c = |v: i32| v.clamp(0, 40);
    (c(f.l - w.l), c(f.t - w.t), c(w.r - f.r), c(w.b - f.b))
}

/// Border widths a resizable window has at its DPI (for minimized / maximized windows, whose
/// frame cannot be measured).
pub fn estimated_margins(h: isize) -> (i32, i32, i32, i32) {
    let st = WINDOW_STYLE(unsafe { GetWindowLongPtrW(hwnd(h), GWL_STYLE) } as u32);
    if !st.contains(WS_THICKFRAME) {
        return (0, 0, 0, 0);
    }
    let dpi = unsafe { GetDpiForWindow(hwnd(h)) }.max(96);
    let b = unsafe { GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi) };
    (b, 0, b, b)
}

/// Offset between screen and "workspace" coordinates of `WINDOWPLACEMENT` for a rect.
fn workspace_offset(h: isize, r: &IRect) -> (i32, i32) {
    let ex = WINDOW_EX_STYLE(unsafe { GetWindowLongPtrW(hwnd(h), GWL_EXSTYLE) } as u32);
    if ex.contains(WS_EX_TOOLWINDOW) {
        return (0, 0);
    }
    let m = gfx::monitor_for_rect(&rect(r));
    (m.work.left - m.rect.left, m.work.top - m.rect.top)
}

/// Normal (restored) window rectangle in screen coordinates, also for minimized / maximized
/// windows.
pub fn normal_rect(h: isize) -> IRect {
    let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    if unsafe { GetWindowPlacement(hwnd(h), &mut wp) }.is_err() {
        return window_rect(h);
    }
    let r = irect(&wp.rcNormalPosition);
    let (dx, dy) = workspace_offset(h, &r);
    IRect::new(r.l + dx, r.t + dy, r.r + dx, r.b + dy)
}

/// Visible frame of the normal position (what we save).
pub fn saved_frame(w: &WinInfo) -> IRect {
    if w.minimized || w.maximized {
        crate::geom::sub_margins(&normal_rect(w.hwnd), estimated_margins(w.hwnd))
    } else {
        frame_rect(w.hwnd)
    }
}

/// Why a window could not be placed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaceError {
    /// The window closed.
    Gone,
    /// Runs as administrator / protected: Windows does not let us move it.
    Elevated,
    /// Not responding.
    Hung,
    /// Windows refused.
    Failed,
}

/// Put window `h` with its visible frame at `visible` (screen px) in `state`. Handles DPI
/// changes when it crosses monitors (placed twice), maximized / minimized windows, and frames.
pub fn place(h: isize, visible: &IRect, state: WinState, elevated: bool) -> Result<(), PlaceError> {
    let w = hwnd(h);
    if !alive(h) {
        return Err(PlaceError::Gone);
    }
    if elevated {
        return Err(PlaceError::Elevated);
    }
    if unsafe { IsHungAppWindow(w).as_bool() } {
        return Err(PlaceError::Hung);
    }
    let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
    unsafe {
        if IsIconic(w).as_bool() || IsZoomed(w).as_bool() {
            // Restore straight into the target rectangle (no flash at the old place).
            let target = crate::geom::add_margins(visible, estimated_margins(h));
            let (dx, dy) = workspace_offset(h, &target);
            let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            if GetWindowPlacement(w, &mut wp).is_ok() {
                wp.rcNormalPosition = rect(&IRect::new(target.l - dx, target.t - dy, target.r - dx, target.b - dy));
                wp.showCmd = SW_SHOWNOACTIVATE.0 as u32;
                wp.flags = WINDOWPLACEMENT_FLAGS(0);
                if SetWindowPlacement(w, &wp).is_err() {
                    return Err(PlaceError::Failed);
                }
            }
        }
        // Twice: the first move may cross into a monitor with another DPI, and the app then
        // rescales itself (and its borders) around the suggested rect.
        let mut ok = false;
        for _ in 0..2 {
            let r = crate::geom::add_margins(visible, margins(h));
            ok = SetWindowPos(w, None, r.l, r.t, r.w(), r.h(), flags).is_ok();
            if !ok {
                break;
            }
            let f = frame_rect(h);
            if (f.l - visible.l).abs() <= 2 && (f.t - visible.t).abs() <= 2 && (f.r - visible.r).abs() <= 2 && (f.b - visible.b).abs() <= 2 {
                break;
            }
        }
        if !ok {
            return Err(PlaceError::Failed);
        }
        match state {
            WinState::Normal => {}
            WinState::Maximized => {
                let _ = ShowWindow(w, SW_MAXIMIZE);
            }
            WinState::Minimized => {
                let _ = ShowWindow(w, SW_SHOWMINNOACTIVE);
            }
        }
    }
    Ok(())
}

/// Is the window where it should be (visible frame within `tol` px, state equal)?
pub fn is_placed(h: isize, visible: &IRect, state: WinState, tol: i32) -> bool {
    let w = hwnd(h);
    unsafe {
        match state {
            WinState::Maximized => return IsZoomed(w).as_bool(),
            WinState::Minimized => return IsIconic(w).as_bool(),
            WinState::Normal => {
                if IsIconic(w).as_bool() || IsZoomed(w).as_bool() {
                    return false;
                }
            }
        }
    }
    let f = frame_rect(h);
    (f.l - visible.l).abs() <= tol && (f.t - visible.t).abs() <= tol && (f.r - visible.r).abs() <= tol && (f.b - visible.b).abs() <= tol
}

/// Politely ask a window to close (`WM_CLOSE`; the app may ask to save).
pub fn close(h: isize) {
    unsafe {
        let _ = PostMessageW(Some(hwnd(h)), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

/// Bring a window to the front.
pub fn focus(h: isize) {
    shell::activate(hwnd(h));
}

// ---- processes ----------------------------------------------------------------------------------

/// Full command line of a process (`None` when not readable: elevated / protected).
pub fn command_line(pid: u32) -> Option<String> {
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut len = 0u32;
        let _ = NtQueryInformationProcess(p, ProcessCommandLineInformation, std::ptr::null_mut(), 0, &mut len);
        let mut out = None;
        if len > 0 && len < 1 << 20 {
            // u64 storage keeps the UNICODE_STRING header aligned.
            let mut buf = vec![0u64; (len as usize).div_ceil(8) + 1];
            let st = NtQueryInformationProcess(p, ProcessCommandLineInformation, buf.as_mut_ptr() as *mut _, (buf.len() * 8) as u32, &mut len);
            if st.0 >= 0 {
                let us = &*(buf.as_ptr() as *const UNICODE_STRING);
                if !us.Buffer.is_null() && us.Length > 0 {
                    let s = std::slice::from_raw_parts(us.Buffer.0, (us.Length / 2) as usize);
                    out = Some(String::from_utf16_lossy(s));
                }
            }
        }
        let _ = CloseHandle(p);
        out
    }
}

/// Launch arguments worth saving for a window's app.
pub fn launch_args(w: &WinInfo) -> String {
    if w.exe.is_empty() {
        return String::new();
    }
    match command_line(w.pid) {
        Some(cmd) => cmdline::launch_args_from(&w.exe, &cmd, &|p| std::path::Path::new(p).exists()),
        None => String::new(),
    }
}

// ---- virtual desktops ---------------------------------------------------------------------------

/// Virtual-desktop id of every window (empty when unknown).
pub fn desktops(hs: &[isize]) -> HashMap<isize, String> {
    let mut out = HashMap::new();
    let Ok(m) = (unsafe { CoCreateInstance::<_, IVirtualDesktopManager>(&VirtualDesktopManager, None, CLSCTX_ALL) }) else { return out };
    for &h in hs {
        if let Ok(g) = unsafe { m.GetWindowDesktopId(hwnd(h)) } {
            if g != windows::core::GUID::zeroed() {
                out.insert(h, format!("{g:?}"));
            }
        }
    }
    out
}

// ---- Explorer folders ---------------------------------------------------------------------------

/// Folder path shown by each File Explorer window (first / matching tab).
pub fn explorer_folders() -> HashMap<isize, String> {
    let mut out: HashMap<isize, String> = HashMap::new();
    let Ok(sw) = (unsafe { CoCreateInstance::<_, IShellWindows>(&ShellWindows, None, CLSCTX_ALL) }) else { return out };
    let n = unsafe { sw.Count() }.unwrap_or(0);
    for i in 0..n {
        let mut v = VARIANT::default();
        unsafe {
            let inner = &mut *v.Anonymous.Anonymous;
            inner.vt = VT_I4;
            inner.Anonymous.lVal = i;
        }
        let Ok(disp): windows::core::Result<IDispatch> = (unsafe { sw.Item(&v) }) else { continue };
        let Ok(wb) = disp.cast::<IWebBrowserApp>() else { continue };
        let Ok(h) = (unsafe { wb.HWND() }) else { continue };
        let url = unsafe { wb.LocationURL() }.map(|b| b.to_string()).unwrap_or_default();
        let Some(path) = cmdline::uri_to_path(&url) else { continue };
        let name = unsafe { wb.LocationName() }.map(|b| b.to_string()).unwrap_or_default();
        let key = h.0;
        // Several tabs share one window: prefer the tab whose name starts the window title.
        let t = title(key);
        let matches_title = !name.is_empty() && t.starts_with(&name);
        if matches_title || !out.contains_key(&key) {
            out.insert(key, path);
        }
    }
    out
}

// ---- editor folders -----------------------------------------------------------------------------

fn editor_product_dir(exe: &str) -> Option<&'static str> {
    Some(match file_name(exe).as_str() {
        "code.exe" => "Code",
        "code - insiders.exe" => "Code - Insiders",
        "cursor.exe" => "Cursor",
        "windsurf.exe" => "Windsurf",
        "vscodium.exe" | "codium.exe" => "VSCodium",
        "trae.exe" => "Trae",
        _ => return None,
    })
}

/// Folders / workspace files open in a VS Code family editor (from its `storage.json`).
pub fn editor_folders(exe: &str) -> Vec<String> {
    let Some(dir) = editor_product_dir(exe) else { return Vec::new() };
    let Some(appdata) = std::env::var_os("APPDATA") else { return Vec::new() };
    let p = PathBuf::from(appdata).join(dir).join("User").join("globalStorage").join("storage.json");
    let Some(text) = util::read_text(&p) else { return Vec::new() };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return Vec::new() };
    let ws = &v["windowsState"];
    let mut wins: Vec<&serde_json::Value> = Vec::new();
    if let Some(a) = ws["openedWindows"].as_array() {
        wins.extend(a.iter());
    }
    wins.push(&ws["lastActiveWindow"]);
    let mut out: Vec<String> = Vec::new();
    for w in wins {
        let uri = w["folder"].as_str().or_else(|| w["workspaceIdentifier"]["configURIPath"].as_str()).or_else(|| w["workspace"]["configPath"].as_str());
        if let Some(p) = uri.and_then(cmdline::uri_to_path) {
            if !out.iter().any(|o| o.eq_ignore_ascii_case(&p)) {
                out.push(p);
            }
        }
    }
    out
}

/// The project folder of an editor window: the open folder whose name the title shows.
pub fn editor_folder_of(w: &WinInfo, cache: &mut HashMap<String, Vec<String>>) -> Option<String> {
    if !is_code_editor(&w.exe) {
        return None;
    }
    let shown = crate::matching::editor_folder(&w.title)?;
    let folders = cache.entry(file_name(&w.exe)).or_insert_with(|| editor_folders(&w.exe));
    folders
        .iter()
        .find(|f| {
            let b = cmdline::base_name(f);
            let stem = b.strip_suffix(".code-workspace").unwrap_or(&b);
            stem.eq_ignore_ascii_case(&shown)
        })
        .cloned()
}

// ---- apps ---------------------------------------------------------------------------------------

/// The default web browser's exe (from the https association), if it is a desktop app.
pub fn default_browser() -> Option<String> {
    let prog = util::reg_string(HKEY_CURRENT_USER, r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice", "ProgId")?;
    let cmd = util::reg_string(HKEY_CLASSES_ROOT, &format!(r"{prog}\shell\open\command"), "")?;
    let exe = cmdline::split_args(&cmd).into_iter().next()?;
    std::path::Path::new(&exe).exists().then_some(exe)
}

/// Find an installed app: by exe file name, AUMID fragment or display-name fragment.
pub fn find_installed(exes: &[&str], aumids: &[&str], names: &[&str]) -> Option<shell::AppEntry> {
    let apps = shell::installed_apps();
    for e in exes {
        let e = e.to_lowercase();
        if let Some(a) = apps.iter().find(|a| a.app_id.contains('\\') && file_name(&a.app_id) == e) {
            return Some(a.clone());
        }
    }
    for f in aumids {
        let f = f.to_lowercase();
        if let Some(a) = apps.iter().find(|a| !a.app_id.contains('\\') && a.app_id.to_lowercase().contains(&f)) {
            return Some(a.clone());
        }
    }
    for n in names {
        let n = n.to_lowercase();
        if let Some(a) = apps.iter().find(|a| a.name.to_lowercase() == n) {
            return Some(a.clone());
        }
    }
    None
}

/// Where to launch an app from when its saved exe is gone (updated into a new folder): the
/// installed app with the same exe name.
pub fn relocate_exe(exe: &str) -> Option<String> {
    let n = file_name(exe);
    shell::installed_apps().iter().find(|a| a.app_id.contains('\\') && file_name(&a.app_id) == n).map(|a| a.icon_path.clone())
}
