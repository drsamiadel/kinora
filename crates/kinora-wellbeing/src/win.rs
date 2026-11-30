//! Small Win32 pieces: seconds since the last input, "is another app using the microphone"
//! (the notch's ConsentStore approach, read once on demand), and a message-only window that
//! receives session lock / unlock notifications (`WTSRegisterSessionNotification`).

use std::cell::RefCell;

use kinora_shell_core::{runtime, util};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_QWORD, REG_VALUE_TYPE};
use windows::Win32::System::RemoteDesktop::{WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_WTSSESSION_CHANGE, WNDCLASSW,
};

/// Unix time now (s).
pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Seconds since the last keyboard / mouse input in this session (0 if unknown).
pub fn idle_secs() -> i64 {
    let mut li = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    unsafe {
        if !GetLastInputInfo(&mut li).as_bool() {
            return 0;
        }
        (GetTickCount().wrapping_sub(li.dwTime) / 1000) as i64
    }
}

// ---- microphone in use ---------------------------------------------------------------------------

const MIC: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";

fn qword(k: HKEY, name: &str) -> Option<u64> {
    let n = util::wide(name);
    let mut v: u64 = 0;
    let mut sz = 8u32;
    let mut ty = REG_VALUE_TYPE(0);
    let r = unsafe { RegQueryValueExW(k, PCWSTR(n.as_ptr()), None, Some(&mut ty), Some(&mut v as *mut u64 as *mut u8), Some(&mut sz)) };
    (r.is_ok() && ty == REG_QWORD).then_some(v)
}

fn scan(root: HKEY, non_packaged: bool, own: &str, depth: u32) -> bool {
    let mut i = 0u32;
    loop {
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let r = unsafe { RegEnumKeyExW(root, i, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None) };
        i += 1;
        if r.0 == 259 || i > 4096 {
            return false; // ERROR_NO_MORE_ITEMS
        }
        if r.is_err() {
            continue;
        }
        let name = String::from_utf16_lossy(&buf[..len as usize]);
        let mut sub = HKEY::default();
        let nw = util::wide(&name);
        if unsafe { RegOpenKeyExW(root, PCWSTR(nw.as_ptr()), None, KEY_READ, &mut sub) }.is_err() {
            continue;
        }
        let hit = if !non_packaged && depth == 0 && name.eq_ignore_ascii_case("NonPackaged") {
            scan(sub, true, own, depth + 1)
        } else {
            let using = matches!((qword(sub, "LastUsedTimeStart"), qword(sub, "LastUsedTimeStop")), (Some(s), Some(0)) if s != 0);
            // Windows leaves "still using" records behind when an app crashed or was updated
            // while capturing (e.g. old Discord versions). Only a desktop app that is actually
            // running counts.
            using && !(non_packaged && !own.is_empty() && name.eq_ignore_ascii_case(own)) && (!non_packaged || exe_running(&name.replace('#', "\\")))
        };
        unsafe {
            let _ = RegCloseKey(sub);
        }
        if hit {
            return true;
        }
    }
}

/// Is a process running from exactly `exe` (full path, any case)?
fn exe_running(exe: &str) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
    if !std::path::Path::new(exe).is_file() {
        return false;
    }
    let want_name = std::path::Path::new(exe).file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return true };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = false;
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok && !found {
            let n = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
            if String::from_utf16_lossy(&e.szExeFile[..n]).to_lowercase() == want_name {
                if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, e.th32ProcessID) {
                    let mut buf = [0u16; 1024];
                    let mut len = buf.len() as u32;
                    if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok() {
                        found = String::from_utf16_lossy(&buf[..len as usize]).eq_ignore_ascii_case(exe);
                    } else {
                        found = true; // cannot tell (elevated process): assume it is the one
                    }
                    let _ = CloseHandle(h);
                }
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }
}

/// Is an app other than Kinora using the microphone right now (a call / meeting)?
pub fn mic_in_use() -> bool {
    let own = std::env::current_exe().map(|p| p.to_string_lossy().replace('\\', "#")).unwrap_or_default();
    let mut k = HKEY::default();
    let p = util::wide(MIC);
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(p.as_ptr()), None, KEY_READ, &mut k) }.is_err() {
        return false;
    }
    let r = scan(k, false, &own, 0);
    unsafe {
        let _ = RegCloseKey(k);
    }
    r
}

// ---- session lock / unlock -----------------------------------------------------------------------

const WTS_CONSOLE_CONNECT: usize = 1;
const WTS_CONSOLE_DISCONNECT: usize = 2;
const WTS_REMOTE_CONNECT: usize = 3;
const WTS_REMOTE_DISCONNECT: usize = 4;
const WTS_SESSION_LOCK: usize = 7;
const WTS_SESSION_UNLOCK: usize = 8;

type SessionFn = Box<dyn Fn(bool)>;

thread_local! {
    static ON_SESSION: RefCell<Option<std::rc::Rc<SessionFn>>> = const { RefCell::new(None) };
}

unsafe extern "system" fn proc_(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if m == WM_WTSSESSION_CHANGE {
        let locked = match w.0 {
            WTS_SESSION_LOCK | WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT => Some(true),
            WTS_SESSION_UNLOCK | WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT => Some(false),
            _ => None,
        };
        if let Some(locked) = locked {
            // Never re-enter module state from inside a window procedure: run on the next turn.
            let _ = std::panic::catch_unwind(|| {
                if let Some(f) = ON_SESSION.with(|s| s.borrow().clone()) {
                    runtime::defer(move || f(locked));
                }
            });
        }
        return LRESULT(0);
    }
    DefWindowProcW(h, m, w, l)
}

/// Message-only window registered for session notifications (shell thread).
pub struct SessionWatch {
    hwnd: HWND,
}

impl SessionWatch {
    /// Start watching; `f(locked)` runs on the shell thread.
    pub fn start(f: impl Fn(bool) + 'static) -> Option<SessionWatch> {
        let f: SessionFn = Box::new(f);
        ON_SESSION.with(|s| *s.borrow_mut() = Some(std::rc::Rc::new(f)));
        unsafe {
            let inst = GetModuleHandleW(None).ok()?;
            let cls = util::wide("KinoraWellbeingSession");
            let wc = WNDCLASSW { lpfnWndProc: Some(proc_), hInstance: inst.into(), lpszClassName: PCWSTR(cls.as_ptr()), ..Default::default() };
            RegisterClassW(&wc); // fails harmlessly when already registered
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(cls.as_ptr()),
                PCWSTR::null(),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(inst.into()),
                None,
            )
            .ok()?;
            if WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION).is_err() {
                util::log("wellbeing: WTSRegisterSessionNotification failed");
            }
            Some(SessionWatch { hwnd })
        }
    }
}

impl Drop for SessionWatch {
    fn drop(&mut self) {
        unsafe {
            let _ = WTSUnRegisterSessionNotification(self.hwnd);
            let _ = DestroyWindow(self.hwnd);
        }
        ON_SESSION.with(|s| *s.borrow_mut() = None);
    }
}

/// The Windows notification sound (asynchronous, follows the user's sound scheme and mute).
pub fn chime() {
    unsafe {
        let _ = windows::Win32::System::Diagnostics::Debug::MessageBeep(windows::Win32::UI::WindowsAndMessaging::MB_ICONASTERISK);
    }
}

#[cfg(test)]
mod tests {
    /// Prints whether the microphone counts as "in a call" on this PC right now:
    /// `cargo test -p kinora-wellbeing -- --ignored mic_here --nocapture`.
    #[test]
    #[ignore]
    fn mic_here() {
        println!("mic_in_use = {}", super::mic_in_use());
    }

    #[test]
    fn missing_exe_is_not_running() {
        assert!(!super::exe_running(r"C:\nope\does-not-exist.exe"));
        let me = std::env::current_exe().unwrap();
        assert!(super::exe_running(&me.to_string_lossy()));
    }
}
