//! Microphone / camera privacy dots. A worker thread watches
//! `HKCU\…\CapabilityAccessManager\ConsentStore\{microphone,webcam}` (incl. `NonPackaged`)
//! with `RegNotifyChangeKeyValue` — no polling. An app uses the device while its key has
//! `LastUsedTimeStart != 0` and `LastUsedTimeStop == 0`.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use kinora_shell_core::{runtime, settings, shell, tr, util};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegNotifyChangeKeyValue, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, KEY_READ,
    REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME, REG_QWORD, REG_VALUE_TYPE,
};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject, INFINITE};

use crate::island::{with, Privacy};
use crate::view::ToastReq;

const BASE: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\";

static GEN: AtomicU32 = AtomicU32::new(0);

/// A Win32 event handle shared between the shell thread and the worker.
struct Event(isize);
// SAFETY: event handles may be used from any thread.
unsafe impl Send for Event {}
unsafe impl Sync for Event {}
impl Event {
    fn new(manual: bool) -> Option<Event> {
        unsafe { CreateEventW(None, manual, false, PCWSTR::null()) }.ok().map(|h| Event(h.0 as isize))
    }
    fn h(&self) -> HANDLE {
        HANDLE(self.0 as *mut _)
    }
}
impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.h());
        }
    }
}

#[derive(Default)]
struct State {
    stop: Option<Arc<Event>>,
    mic: BTreeSet<String>,
    cam: BTreeSet<String>,
    first: bool,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State::default());
}

/// Start watching (shell thread).
pub fn start() {
    if ST.with(|s| s.borrow().stop.is_some()) {
        return;
    }
    let Some(stop) = Event::new(true).map(Arc::new) else { return };
    let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let s2 = stop.clone();
    let ok = std::thread::Builder::new().name("kinora-notch-privacy".into()).spawn(move || worker(s2, gen)).is_ok();
    if ok {
        ST.with(|s| {
            let mut s = s.borrow_mut();
            s.stop = Some(stop);
            s.first = true;
        });
    }
}

/// Stop watching (shell thread). The worker exits on its own; nothing is joined.
pub fn stop() {
    let stop = ST.with(|s| {
        let mut s = s.borrow_mut();
        s.mic.clear();
        s.cam.clear();
        s.stop.take()
    });
    if let Some(e) = stop {
        GEN.fetch_add(1, Ordering::SeqCst);
        unsafe {
            let _ = SetEvent(e.h());
        }
    }
}

fn wide_str(s: &str) -> Vec<u16> {
    util::wide(s)
}

fn qword(k: HKEY, name: &str) -> Option<u64> {
    let n = wide_str(name);
    let mut v: u64 = 0;
    let mut sz = 8u32;
    let mut ty = REG_VALUE_TYPE(0);
    let r = unsafe { RegQueryValueExW(k, PCWSTR(n.as_ptr()), None, Some(&mut ty), Some(&mut v as *mut u64 as *mut u8), Some(&mut sz)) };
    (r.is_ok() && ty == REG_QWORD).then_some(v)
}

fn in_use(k: HKEY) -> bool {
    matches!((qword(k, "LastUsedTimeStart"), qword(k, "LastUsedTimeStop")), (Some(s), Some(0)) if s != 0)
}

fn scan(root: HKEY, non_packaged: bool, out: &mut Vec<String>) {
    let mut i = 0u32;
    loop {
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let r = unsafe { RegEnumKeyExW(root, i, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None) };
        i += 1;
        if r.0 == 259 {
            break; // ERROR_NO_MORE_ITEMS
        }
        if r.is_err() {
            if i > 4096 {
                break;
            }
            continue;
        }
        let name = String::from_utf16_lossy(&buf[..len as usize]);
        let mut sub = HKEY::default();
        let nw = wide_str(&name);
        if unsafe { RegOpenKeyExW(root, PCWSTR(nw.as_ptr()), None, KEY_READ, &mut sub) }.is_err() {
            continue;
        }
        if !non_packaged && name.eq_ignore_ascii_case("NonPackaged") {
            scan(sub, true, out);
        } else if in_use(sub) && (!non_packaged || std::path::Path::new(&name.replace('#', "\\")).is_file()) {
            // (Windows keeps stale "in use" records of desktop apps that were removed or
            // updated while capturing, e.g. old Discord versions: their exe no longer exists.)
            out.push(if non_packaged { format!("np:{name}") } else { name });
        }
        unsafe {
            let _ = RegCloseKey(sub);
        }
    }
}

fn worker(stop: Arc<Event>, gen: u32) {
    let mut keys = [HKEY::default(), HKEY::default()];
    for (i, name) in ["microphone", "webcam"].iter().enumerate() {
        let p = wide_str(&format!("{BASE}{name}"));
        if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(p.as_ptr()), None, KEY_READ | KEY_NOTIFY, &mut keys[i]) }.is_err() {
            keys[i] = HKEY::default();
        }
    }
    let evs = [Event::new(false), Event::new(false)];
    let arm = |i: usize| {
        if let (false, Some(e)) = (keys[i].is_invalid(), &evs[i]) {
            unsafe {
                let _ = RegNotifyChangeKeyValue(keys[i], true, REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET, Some(e.h()), true);
            }
        }
    };
    arm(0);
    arm(1);
    let mut waits = vec![stop.h()];
    waits.extend(evs.iter().flatten().map(|e| e.h()));
    loop {
        let (mut mic, mut cam) = (Vec::new(), Vec::new());
        if !keys[0].is_invalid() {
            scan(keys[0], false, &mut mic);
        }
        if !keys[1].is_invalid() {
            scan(keys[1], false, &mut cam);
        }
        if GEN.load(Ordering::SeqCst) != gen {
            break;
        }
        runtime::post(move || {
            if GEN.load(Ordering::SeqCst) == gen {
                apply(mic, cam);
            }
        });
        let w = unsafe { WaitForMultipleObjects(&waits, false, INFINITE) };
        if w == WAIT_OBJECT_0 || w.0 as usize >= WAIT_OBJECT_0.0 as usize + waits.len() {
            break;
        }
        // Let a burst of writes settle, then re-arm (notifications are one-shot) and rescan.
        if unsafe { WaitForSingleObject(stop.h(), 250) } == WAIT_OBJECT_0 {
            break;
        }
        for e in evs.iter().flatten() {
            unsafe {
                let _ = ResetEvent(e.h());
            }
        }
        arm(0);
        arm(1);
    }
    for k in keys {
        if !k.is_invalid() {
            unsafe {
                let _ = RegCloseKey(k);
            }
        }
    }
}

/// Friendly name for a consent-store key.
fn friendly(key: &str) -> String {
    if let Some(path) = key.strip_prefix("np:") {
        let path = path.replace('#', "\\");
        let n = shell::display_name_for(&path.to_lowercase());
        let file = path.rsplit('\\').next().unwrap_or(&path);
        let stem = file.rsplit_once('.').map(|(s, _)| s).unwrap_or(file);
        if !n.is_empty() && !n.eq_ignore_ascii_case(file) {
            return n;
        }
        return stem.to_owned();
    }
    // Packaged family name "Publisher.App_hash" → "App"
    let n = key.split('_').next().unwrap_or(key);
    match n.rsplit_once('.') {
        Some((_, last)) if !last.is_empty() => last.to_owned(),
        _ => n.to_owned(),
    }
}

fn join(keys: &BTreeSet<String>) -> String {
    let mut names: Vec<String> = Vec::new();
    for k in keys {
        let f = friendly(k);
        if !f.is_empty() && !names.contains(&f) {
            names.push(f);
        }
    }
    names.join(", ")
}

/// Consent-store key of this process (`np:C:#…#kinora.exe`).
fn own_key() -> &'static str {
    static KEY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    KEY.get_or_init(|| match std::env::current_exe() {
        Ok(p) => format!("np:{}", p.to_string_lossy().replace('\\', "#")),
        Err(_) => String::new(),
    })
}

/// Our own use (the Record panel's camera preview, the recorder) is no news: no toast for it,
/// which would also take the notch away from the Record panel and stop the preview.
fn not_own(keys: BTreeSet<String>) -> BTreeSet<String> {
    let own = own_key();
    keys.into_iter().filter(|k| own.is_empty() || !k.eq_ignore_ascii_case(own)).collect()
}

fn apply(mic: Vec<String>, cam: Vec<String>) {
    let (m, c): (BTreeSet<String>, BTreeSet<String>) = (mic.into_iter().collect(), cam.into_iter().collect());
    let (new_mic, new_cam, first) = ST.with(|s| {
        let mut s = s.borrow_mut();
        let nm: BTreeSet<String> = m.difference(&s.mic).cloned().collect();
        let nc: BTreeSet<String> = c.difference(&s.cam).cloned().collect();
        s.mic = m.clone();
        s.cam = c.clone();
        (nm, nc, std::mem::replace(&mut s.first, false))
    });
    let (new_mic, new_cam) = (not_own(new_mic), not_own(new_cam));
    let p = Privacy { mic: !m.is_empty(), cam: !c.is_empty(), mic_apps: join(&m), cam_apps: join(&c) };
    let toast = if first || !settings::get_bool("notch.privacy", true) || !settings::get_bool("notch.privacy.toast", true) {
        None
    } else if !new_cam.is_empty() {
        Some(ToastReq::new("\u{E714}", tr("Camera in use"), join(&new_cam), 2600, false))
    } else if !new_mic.is_empty() {
        Some(ToastReq::new("\u{E720}", tr("Microphone in use"), join(&new_mic), 2600, false))
    } else {
        None
    };
    with(move |n, c| {
        let changed = n.core.privacy.mic != p.mic || n.core.privacy.cam != p.cam;
        n.core.privacy = p;
        if let Some(t) = toast {
            c.toast(t);
        }
        if changed {
            c.update();
        }
        c.redraw();
    });
}
