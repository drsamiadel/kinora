//! Thread-agnostic Core Audio helpers: endpoints (MMDevice API), endpoint mute, audio sessions
//! (per-app volume) and app icons. Every public function initialises COM on the calling thread
//! when needed (MTA; an existing STA such as the shell or GPUI thread is kept) and costs a few
//! milliseconds at most — call them from the shell thread, a worker or a GPUI background task.

use std::cell::Cell;

use windows::core::{Interface, GUID, PCWSTR, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::S_OK;
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eCapture, eCommunications, eConsole, eMultimedia, eRender, AudioSessionStateExpired, EDataFlow, ERole, IAudioSessionControl2,
    IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ};
use windows::Win32::UI::Shell::{SHDefExtractIconW, SHLoadIndirectString};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};

use kinora_shell_core::{shell, util};

/// Event context passed to every `SetMute` / `SetMasterVolume` we make, so callbacks can tell
/// our own changes from other apps' (`{4B1D7A5E-0C1E-4A55-9E0A-5E1F0C0FFEE1}`).
pub const EVENT_CONTEXT: GUID = GUID::from_u128(0x4b1d7a5e_0c1e_4a55_9e0a_5e1f0c0ffee1);

thread_local! {
    static COM_READY: Cell<bool> = const { Cell::new(false) };
}

/// Initialise COM on this thread once (MTA). Harmless when the thread already has an apartment.
pub fn ensure_com() {
    COM_READY.with(|c| {
        if !c.get() {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            c.set(true);
        }
    });
}

/// Playback or recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Flow {
    /// Speakers / headphones (render endpoints).
    Output,
    /// Microphones (capture endpoints).
    Input,
}

impl Flow {
    pub(crate) fn data(self) -> EDataFlow {
        match self {
            Flow::Output => eRender,
            Flow::Input => eCapture,
        }
    }
    /// Settings-key fragment (`"Output"` / `"Input"`).
    pub fn key(self) -> &'static str {
        match self {
            Flow::Output => "Output",
            Flow::Input => "Input",
        }
    }
}

/// An active audio endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// Endpoint id (`{0.0.1.00000000}.{guid}`), stable across reboots.
    pub id: String,
    /// Friendly name ("Headphones (Arctis 7)").
    pub name: String,
    /// Default device (console / multimedia role).
    pub default: bool,
    /// Default communications device.
    pub comm_default: bool,
}

/// The device enumerator (COM initialised on this thread).
pub(crate) fn enumerator() -> Option<IMMDeviceEnumerator> {
    ensure_com();
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok()
}

/// Take ownership of a CoTaskMem string.
fn take_pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    let s = unsafe { p.to_string() }.unwrap_or_default();
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    s
}

pub(crate) fn device_id(d: &IMMDevice) -> String {
    unsafe { d.GetId() }.map(take_pwstr).unwrap_or_default()
}

pub(crate) fn device_name(d: &IMMDevice) -> String {
    unsafe {
        let Ok(ps) = d.OpenPropertyStore(STGM_READ) else { return String::new() };
        ps.GetValue(&PKEY_Device_FriendlyName).map(|v| v.to_string()).unwrap_or_default()
    }
}

pub(crate) fn default_device(e: &IMMDeviceEnumerator, flow: Flow, role: ERole) -> Option<IMMDevice> {
    unsafe { e.GetDefaultAudioEndpoint(flow.data(), role) }.ok()
}

pub(crate) fn device_by_id(e: &IMMDeviceEnumerator, id: &str) -> Option<IMMDevice> {
    let w = util::wide(id);
    unsafe { e.GetDevice(PCWSTR(w.as_ptr())) }.ok()
}

/// Active endpoints of `flow`, sorted by name (stable cycling order).
pub fn devices(flow: Flow) -> Vec<Device> {
    let Some(e) = enumerator() else { return vec![] };
    devices_with(&e, flow)
}

pub(crate) fn devices_with(e: &IMMDeviceEnumerator, flow: Flow) -> Vec<Device> {
    let def = default_device(e, flow, eConsole).map(|d| device_id(&d)).unwrap_or_default();
    let comm = default_device(e, flow, eCommunications).map(|d| device_id(&d)).unwrap_or_default();
    let mut out = vec![];
    unsafe {
        let Ok(col) = e.EnumAudioEndpoints(flow.data(), DEVICE_STATE_ACTIVE) else { return out };
        let n = col.GetCount().unwrap_or(0);
        for i in 0..n {
            let Ok(d) = col.Item(i) else { continue };
            let id = device_id(&d);
            if id.is_empty() {
                continue;
            }
            let name = device_name(&d);
            out.push(Device { default: id == def, comm_default: id == comm, name, id });
        }
    }
    out.sort_by(|a, b| util::lower(&a.name).cmp(&util::lower(&b.name)).then(a.id.cmp(&b.id)));
    out
}

/// Id of the default device of `flow` (console role), if any.
pub fn default_id(flow: Flow) -> Option<String> {
    let e = enumerator()?;
    default_device(&e, flow, eConsole).map(|d| device_id(&d)).filter(|s| !s.is_empty())
}

/// Endpoint volume control of a device.
pub(crate) fn endpoint_volume(d: &IMMDevice) -> Option<IAudioEndpointVolume> {
    unsafe { d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) }.ok()
}

pub(crate) fn get_mute(v: &IAudioEndpointVolume) -> Option<bool> {
    unsafe { v.GetMute() }.ok().map(|b| b.as_bool())
}

pub(crate) fn set_mute(v: &IAudioEndpointVolume, muted: bool) -> bool {
    unsafe { v.SetMute(muted, &EVENT_CONTEXT) }.is_ok()
}

/// Mute state of endpoint `id` (None if it is gone).
pub fn endpoint_muted(id: &str) -> Option<bool> {
    let e = enumerator()?;
    let v = endpoint_volume(&device_by_id(&e, id)?)?;
    get_mute(&v)
}

/// Set the mute state of endpoint `id`. Returns false if it is gone or Windows refused.
pub fn set_endpoint_muted(id: &str, muted: bool) -> bool {
    let Some(e) = enumerator() else { return false };
    let Some(v) = device_by_id(&e, id).and_then(|d| endpoint_volume(&d)) else { return false };
    set_mute(&v, muted)
}

// ---- audio sessions (per-app volume) --------------------------------------------------------

/// One app's audio on the default output device (all sessions of the same exe merged).
#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    /// Merge key: lower-case exe path, or `"#system"` for Windows system sounds.
    pub key: String,
    /// Display name ("Discord", "System sounds").
    pub name: String,
    /// Full exe path (empty for system sounds).
    pub exe: String,
    /// Process id of the first session.
    pub pid: u32,
    /// Windows system sounds.
    pub system: bool,
    /// Volume 0..1 (of the first session).
    pub volume: f32,
    /// Muted.
    pub muted: bool,
}

/// Key of the system-sounds session.
pub const SYSTEM_KEY: &str = "#system";

/// Live sessions on the default output device: `(key, pid, exe, system, control, volume)`.
fn raw_sessions() -> Vec<(String, u32, String, bool, IAudioSessionControl2, ISimpleAudioVolume)> {
    let mut out = vec![];
    let Some(e) = enumerator() else { return out };
    let Some(dev) = default_device(&e, Flow::Output, eMultimedia) else { return out };
    unsafe {
        let Ok(mgr) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { return out };
        let Ok(en) = mgr.GetSessionEnumerator() else { return out };
        let n = en.GetCount().unwrap_or(0);
        for i in 0..n {
            let Ok(c) = en.GetSession(i) else { continue };
            if c.GetState().map(|s| s == AudioSessionStateExpired).unwrap_or(true) {
                continue;
            }
            let (Ok(c2), Ok(sv)) = (c.cast::<IAudioSessionControl2>(), c.cast::<ISimpleAudioVolume>()) else { continue };
            let pid = c2.GetProcessId().unwrap_or(0);
            let system = c2.IsSystemSoundsSession() == S_OK;
            let exe = if system { String::new() } else { shell::exe_of(pid) };
            if !system && exe.is_empty() {
                continue; // process gone / inaccessible
            }
            let key = if system { SYSTEM_KEY.to_owned() } else { util::lower(&exe) };
            out.push((key, pid, exe, system, c2, sv));
        }
    }
    out
}

fn session_name(c2: &IAudioSessionControl2, exe: &str) -> String {
    let mut name = unsafe { c2.GetDisplayName() }.map(take_pwstr).unwrap_or_default();
    if name.starts_with('@') {
        let w = util::wide(&name);
        let mut buf = [0u16; 260];
        name = if unsafe { SHLoadIndirectString(PCWSTR(w.as_ptr()), &mut buf, None) }.is_ok() { util::from_wide(&buf) } else { String::new() };
    }
    if name.trim().is_empty() {
        name = shell::display_name_for(exe);
    }
    if name.trim().is_empty() {
        name = exe.rsplit('\\').next().unwrap_or(exe).to_owned();
    }
    name
}

/// Apps playing (or able to play) sound on the default output device: apps by name, system
/// sounds last.
pub fn sessions() -> Vec<Session> {
    let mut out: Vec<Session> = vec![];
    for (key, pid, exe, system, c2, sv) in raw_sessions() {
        if out.iter().any(|s| s.key == key) {
            continue;
        }
        let volume = unsafe { sv.GetMasterVolume() }.unwrap_or(1.0);
        let muted = unsafe { sv.GetMute() }.map(|b| b.as_bool()).unwrap_or(false);
        let name = if system { "System sounds".to_owned() } else { session_name(&c2, &exe) };
        out.push(Session { key, name, exe, pid, system, volume, muted });
    }
    sort_sessions(&mut out);
    out
}

pub(crate) fn sort_sessions(v: &mut [Session]) {
    v.sort_by(|a, b| a.system.cmp(&b.system).then_with(|| util::lower(&a.name).cmp(&util::lower(&b.name))));
}

/// Set the volume (0..1) of every session of app `key`; a volume above 0 also unmutes it.
pub fn set_session_volume(key: &str, volume: f32) {
    let v = volume.clamp(0.0, 1.0);
    for (k, .., sv) in raw_sessions() {
        if k == key {
            unsafe {
                let _ = sv.SetMasterVolume(v, &EVENT_CONTEXT);
                if v > 0.001 {
                    let _ = sv.SetMute(false, &EVENT_CONTEXT);
                }
            }
        }
    }
}

/// Mute / unmute every session of app `key`.
pub fn set_session_muted(key: &str, muted: bool) {
    for (k, .., sv) in raw_sessions() {
        if k == key {
            unsafe {
                let _ = sv.SetMute(muted, &EVENT_CONTEXT);
            }
        }
    }
}

// ---- icons ----------------------------------------------------------------------------------

/// An app icon as straight-alpha BGRA pixels (top-down rows), ready for a GPUI `RenderImage`.
#[derive(Clone, Debug)]
pub struct AppIcon {
    /// Width in px.
    pub width: u32,
    /// Height in px.
    pub height: u32,
    /// `width * height * 4` bytes, B G R A.
    pub bgra: Vec<u8>,
}

/// The icon of an exe / file at about `size` px (None when it has none).
pub fn app_icon(path: &str, size: u32) -> Option<AppIcon> {
    if path.is_empty() {
        return None;
    }
    ensure_com();
    let w = util::wide(path);
    let mut large = HICON::default();
    unsafe {
        if SHDefExtractIconW(PCWSTR(w.as_ptr()), 0, 0, Some(&mut large), None, size.clamp(16, 256)).is_err() {
            return None;
        }
    }
    if large.is_invalid() {
        return None;
    }
    let icon = hicon_bgra(large);
    unsafe {
        let _ = DestroyIcon(large);
    }
    icon
}

fn dib_bits(bmp: HBITMAP, w: i32, h: i32) -> Option<Vec<u8>> {
    let mut bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut px = vec![0u8; (w * h * 4) as usize];
    unsafe {
        let dc = GetDC(None);
        let n = GetDIBits(dc, bmp, 0, h as u32, Some(px.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        (n > 0).then_some(px)
    }
}

fn hicon_bgra(icon: HICON) -> Option<AppIcon> {
    let mut ii = ICONINFO::default();
    unsafe { GetIconInfo(icon, &mut ii) }.ok()?;
    let result = (|| {
        if ii.hbmColor.is_invalid() {
            return None;
        }
        let mut bm = BITMAP::default();
        let got = unsafe { GetObjectW(ii.hbmColor.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) };
        if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight);
        let mut px = dib_bits(ii.hbmColor, w, h)?;
        if px.iter().skip(3).step_by(4).all(|&a| a == 0) {
            // No alpha channel: derive it from the AND mask (black = opaque).
            let mask = if ii.hbmMask.is_invalid() { None } else { dib_bits(ii.hbmMask, w, h) };
            for (i, a) in px.iter_mut().skip(3).step_by(4).enumerate() {
                *a = match &mask {
                    Some(m) if m[i * 4] != 0 => 0,
                    _ => 255,
                };
            }
        }
        Some(AppIcon { width: w as u32, height: h as u32, bgra: px })
    })();
    unsafe {
        if !ii.hbmColor.is_invalid() {
            let _ = DeleteObject(ii.hbmColor.into());
        }
        if !ii.hbmMask.is_invalid() {
            let _ = DeleteObject(ii.hbmMask.into());
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(name: &str, system: bool) -> Session {
        Session { key: name.into(), name: name.into(), exe: String::new(), pid: 0, system, volume: 1.0, muted: false }
    }

    #[test]
    fn sessions_sorted_by_name_system_last() {
        let mut v = vec![s("System sounds", true), s("discord", false), s("Chrome", false)];
        sort_sessions(&mut v);
        let names: Vec<_> = v.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Chrome", "discord", "System sounds"]);
    }

    #[test]
    fn flow_keys() {
        assert_eq!(Flow::Output.key(), "Output");
        assert_eq!(Flow::Input.data(), eCapture);
    }
}
