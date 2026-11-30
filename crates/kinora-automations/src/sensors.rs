//! Win32 readings and watcher threads for the event triggers. Each watcher runs only while an
//! enabled automation needs it, and is cheap: idle time is one `GetLastInputInfo` call, the
//! network a quick adapter query every 30 s, folders a change notification (no polling),
//! downloads the download manager's change signal.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::NetworkManagement::WiFi::{
    wlan_interface_state_connected, wlan_intf_opcode_current_connection, WlanCloseHandle, WlanEnumInterfaces, WlanFreeMemory, WlanOpenHandle, WlanQueryInterface,
    WLAN_CONNECTION_ATTRIBUTES, WLAN_INTERFACE_INFO_LIST,
};
use windows::Win32::Storage::FileSystem::{
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

use kinora_shell_core::util;

/// Seconds since the last keyboard / mouse input.
pub fn idle_secs() -> u64 {
    let mut li = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    if !unsafe { GetLastInputInfo(&mut li) }.as_bool() {
        return 0;
    }
    let now = unsafe { GetTickCount() };
    (now.wrapping_sub(li.dwTime) / 1000) as u64
}

/// On battery? `None` without a battery or when Windows does not know.
pub fn on_battery() -> Option<bool> {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s) }.ok()?;
    if s.BatteryFlag == 128 || s.ACLineStatus == 255 {
        return None;
    }
    Some(s.ACLineStatus == 0)
}

/// Name of the connected Wi-Fi network, when any.
pub fn wifi_name() -> Option<String> {
    unsafe {
        let mut ver = 0u32;
        let mut h = HANDLE::default();
        if WlanOpenHandle(2, None, &mut ver, &mut h) != 0 {
            return None;
        }
        let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        let mut out = None;
        if WlanEnumInterfaces(h, None, &mut list) == 0 && !list.is_null() {
            let n = (*list).dwNumberOfItems as usize;
            let first = (*list).InterfaceInfo.as_ptr();
            for i in 0..n {
                let info = &*first.add(i);
                if info.isState != wlan_interface_state_connected {
                    continue;
                }
                let mut size = 0u32;
                let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
                if WlanQueryInterface(h, &info.InterfaceGuid, wlan_intf_opcode_current_connection, None, &mut size, &mut data, None) == 0 && !data.is_null() {
                    let attr = &*(data as *const WLAN_CONNECTION_ATTRIBUTES);
                    let ssid = &attr.wlanAssociationAttributes.dot11Ssid;
                    let len = (ssid.uSSIDLength as usize).min(32);
                    let name = String::from_utf8_lossy(&ssid.ucSSID[..len]).into_owned();
                    WlanFreeMemory(data);
                    if !name.is_empty() {
                        out = Some(name);
                        break;
                    }
                }
            }
            WlanFreeMemory(list as *const _);
        }
        WlanCloseHandle(h, None);
        out
    }
}

/// (connected, Wi-Fi name or "").
pub fn network() -> (bool, String) {
    let list = kinora_net::adapters::list();
    let connected = kinora_net::adapters::active(&list).is_some();
    (connected, if connected { wifi_name().unwrap_or_default() } else { String::new() })
}

/// Lower-case names of the running processes.
pub fn process_names() -> Vec<String> {
    kinora_startup::procs::query().into_iter().map(|p| p.name.to_lowercase()).collect()
}

/// A watcher thread's stop switch (stops when dropped).
pub struct Watch(Arc<AtomicBool>);

impl Drop for Watch {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn spawn(name: &str, f: impl FnOnce(Arc<AtomicBool>) + Send + 'static) -> Option<Watch> {
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    std::thread::Builder::new().name(name.into()).spawn(move || f(s)).ok()?;
    Some(Watch(stop))
}

/// Temporary names of files still being written (browsers, Kinora's downloader, Office).
pub fn is_partial(name: &str) -> bool {
    let n = name.to_lowercase();
    n.starts_with("~$") || n.starts_with('.') || [".kpart", ".crdownload", ".part", ".partial", ".tmp", ".download", ".opdownload"].iter().any(|e| n.ends_with(e))
}

fn files_in(dir: &Path) -> HashSet<String> {
    std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok()).filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false)).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default()
}

/// Watch `dir` (not its sub-folders) and call `found(path)` once for every new, finished file
/// (debounced: the size must hold still for a second).
pub fn watch_folder(dir: PathBuf, found: impl Fn(PathBuf) + Send + 'static) -> Option<Watch> {
    if !dir.is_dir() {
        util::log(format!("automations: folder {} does not exist; not watched", dir.display()));
        return None;
    }
    spawn("kinora-automations-folder", move |stop| {
        let w = util::wide(&dir.to_string_lossy());
        let h = match unsafe { FindFirstChangeNotificationW(PCWSTR(w.as_ptr()), false, FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE) } {
            Ok(h) => h,
            Err(e) => {
                util::log(format!("automations: cannot watch {}: {e}", dir.display()));
                return;
            }
        };
        let mut known = files_in(&dir);
        let mut pending: Vec<(String, u64, Instant)> = Vec::new();
        while !stop.load(Ordering::SeqCst) {
            let r = unsafe { WaitForSingleObject(h, 1000) };
            if stop.load(Ordering::SeqCst) {
                break;
            }
            if r == WAIT_OBJECT_0 {
                if unsafe { FindNextChangeNotification(h) }.is_err() {
                    break;
                }
                // let a burst of changes settle
                std::thread::sleep(Duration::from_millis(800));
                let now = files_in(&dir);
                for n in now.difference(&known) {
                    if !is_partial(n) && !pending.iter().any(|p| &p.0 == n) {
                        let size = std::fs::metadata(dir.join(n)).map(|m| m.len()).unwrap_or(0);
                        pending.push((n.clone(), size, Instant::now()));
                    }
                }
                known.retain(|n| now.contains(n));
            }
            // report files whose size held still for a second (give up after ten minutes)
            let mut i = 0;
            while i < pending.len() {
                let (n, size, since) = pending[i].clone();
                let p = dir.join(&n);
                match std::fs::metadata(&p) {
                    Ok(m) if m.len() == size && since.elapsed() >= Duration::from_secs(1) => {
                        known.insert(n);
                        pending.remove(i);
                        found(p);
                    }
                    Ok(m) if since.elapsed() < Duration::from_secs(600) => {
                        if m.len() != size {
                            pending[i] = (n, m.len(), Instant::now());
                        }
                        i += 1;
                    }
                    _ => {
                        pending.remove(i);
                    }
                }
            }
        }
        unsafe {
            let _ = FindCloseChangeNotification(h);
        }
    })
}

/// Wait for the download manager's signal to change (or `stop`).
fn wait_signal(since: u64, stop: &AtomicBool) -> Option<u64> {
    use std::future::Future;
    use std::task::{Context, Poll, Wake, Waker};
    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut fut = kinora_downloads::SIGNAL.changed(since);
    loop {
        if stop.load(Ordering::SeqCst) {
            return None;
        }
        if let Poll::Ready(g) = std::pin::Pin::new(&mut fut).poll(&mut cx) {
            return Some(g);
        }
        std::thread::park_timeout(Duration::from_secs(2));
    }
}

/// Call `done(path)` for every download that completes from now on.
pub fn watch_downloads(done: impl Fn(PathBuf) + Send + 'static) -> Option<Watch> {
    spawn("kinora-automations-downloads", move |stop| {
        use kinora_downloads::Status;
        let e = kinora_downloads::engine();
        let mut seen: HashSet<u64> = e.list().iter().filter(|s| s.status == Status::Completed).map(|s| s.id).collect();
        let mut gen = kinora_downloads::SIGNAL.generation();
        while let Some(g) = wait_signal(gen, &stop) {
            gen = g;
            for s in e.list() {
                if s.status == Status::Completed && seen.insert(s.id) {
                    if let Some(p) = s.path.clone() {
                        done(p);
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_names() {
        assert!(is_partial("movie.mp4.kpart") && is_partial("x.crdownload") && is_partial("~$doc.docx") && is_partial("a.TMP"));
        assert!(!is_partial("pack.zip") && !is_partial("report.pdf"));
    }

    #[test]
    fn readings_do_not_panic() {
        let _ = idle_secs();
        let _ = on_battery();
    }

    #[test]
    fn folder_watch_reports_new_files() {
        let dir = std::env::temp_dir().join(format!("kinora-automations-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("old.zip"), b"x").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let w = watch_folder(dir.clone(), move |p| {
            let _ = tx.send(p);
        })
        .unwrap();
        std::thread::sleep(Duration::from_millis(300));
        std::fs::write(dir.join("new.zip"), b"hello").unwrap();
        std::fs::write(dir.join("skip.crdownload"), b"x").unwrap();
        let got = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(got.file_name().unwrap(), "new.zip");
        assert!(rx.recv_timeout(Duration::from_millis(2500)).is_err(), "old or partial files are not reported");
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
