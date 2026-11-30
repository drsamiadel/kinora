//! Real icons for quick-search results (apps, windows, files, folders).
//!
//! [`request`] queues a key (a path, or an AUMID for Store apps) for a background STA worker that
//! asks the shell (`IShellItemImageFactory`, icon only) for a [`SIZE_PX`]-pixel image; [`get`]
//! returns it once loaded. Results (including "no icon") are cached for the life of the process,
//! [`generation`] changes whenever new icons land so a view can redraw. Any thread.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use crossbeam_channel::{unbounded, Sender};
use parking_lot::Mutex;

/// Edge length requested from the shell (crisp up to 150 % at a 32-DIP badge).
pub const SIZE_PX: i32 = 48;
const MAX_CACHED: usize = 1500;

/// An icon as straight-alpha B G R A pixels (`width * height * 4` bytes).
#[derive(Debug)]
pub struct Icon {
    /// Width in px.
    pub width: u32,
    /// Height in px.
    pub height: u32,
    /// Pixels, B G R A, not premultiplied.
    pub bgra: Vec<u8>,
}

static CACHE: Mutex<Option<HashMap<String, Option<Arc<Icon>>>>> = Mutex::new(None);
static PENDING: Mutex<Option<HashSet<String>>> = Mutex::new(None);
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static TX: OnceLock<Sender<String>> = OnceLock::new();

/// Bumped every time icons land in the cache.
pub fn generation() -> u64 {
    GENERATION.load(std::sync::atomic::Ordering::Relaxed)
}

/// The icon for `key`: `Some(Some(icon))` loaded, `Some(None)` the shell has none, `None` not
/// loaded yet (call [`request`]).
pub fn get(key: &str) -> Option<Option<Arc<Icon>>> {
    CACHE.lock().as_ref().and_then(|c| c.get(key).cloned())
}

/// Queue `key` for loading unless cached or already queued. Empty keys are ignored.
pub fn request(key: &str) {
    if key.is_empty() || get(key).is_some() {
        return;
    }
    {
        let mut p = PENDING.lock();
        if !p.get_or_insert_with(HashSet::new).insert(key.to_owned()) {
            return;
        }
    }
    if let Some(tx) = worker() {
        let _ = tx.send(key.to_owned());
    }
}

fn worker() -> Option<&'static Sender<String>> {
    if let Some(tx) = TX.get() {
        return Some(tx);
    }
    let (tx, rx) = unbounded::<String>();
    let spawned = std::thread::Builder::new().name("kinora-search-icons".into()).spawn(move || {
        crate::background_thread();
        #[cfg(windows)]
        let com = {
            use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok()
        };
        for key in rx.iter() {
            let icon = load(&key).map(Arc::new);
            {
                let mut c = CACHE.lock();
                let c = c.get_or_insert_with(HashMap::new);
                if c.len() >= MAX_CACHED {
                    c.clear();
                }
                c.insert(key.clone(), icon);
            }
            if let Some(p) = PENDING.lock().as_mut() {
                p.remove(&key);
            }
            GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        #[cfg(windows)]
        if com {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    });
    if spawned.is_err() {
        return None;
    }
    let _ = TX.set(tx);
    TX.get()
}

/// Shell parsing name for a key: AUMIDs (no path separator) go through the AppsFolder.
pub fn parsing_name(key: &str) -> String {
    if !key.contains('\\') && !key.contains('/') && !key.contains("::") {
        format!("shell:AppsFolder\\{key}")
    } else {
        key.to_owned()
    }
}

/// Premultiplied BGRA → straight alpha (in place).
pub fn unpremultiply(px: &mut [u8]) {
    for p in px.as_chunks_mut::<4>().0 {
        let a = p[3] as u32;
        if a != 0 && a != 255 {
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
}

#[cfg(windows)]
fn load(key: &str) -> Option<Icon> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{
        DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    };
    use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY};

    let w = kinora_shell_core::util::wide(&parsing_name(key));
    let hb = unsafe {
        SHCreateItemFromParsingName::<_, _, IShellItemImageFactory>(PCWSTR(w.as_ptr()), None)
            .ok()?
            .GetImage(SIZE { cx: SIZE_PX, cy: SIZE_PX }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK)
            .ok()?
    };
    let out = (|| {
        let mut bm = BITMAP::default();
        let got = unsafe { GetObjectW(hb.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) };
        if got == 0 || bm.bmWidth <= 0 || bm.bmHeight == 0 {
            return None;
        }
        let (bw, bh) = (bm.bmWidth, bm.bmHeight.abs());
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: bw,
                biHeight: -bh,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (bw * bh * 4) as usize];
        let n = unsafe {
            let dc = GetDC(None);
            let n = GetDIBits(dc, hb, 0, bh as u32, Some(px.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
            ReleaseDC(None, dc);
            n
        };
        if n <= 0 {
            return None;
        }
        if px.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
            // No alpha channel at all: treat as opaque.
            px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
        } else {
            unpremultiply(&mut px);
        }
        Some(Icon { width: bw as u32, height: bh as u32, bgra: px })
    })();
    unsafe {
        let _ = DeleteObject(hb.into());
    }
    out
}

#[cfg(not(windows))]
fn load(_key: &str) -> Option<Icon> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aumids_go_through_apps_folder() {
        assert_eq!(parsing_name("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App");
        assert_eq!(parsing_name(r"C:\Windows\notepad.exe"), r"C:\Windows\notepad.exe");
        assert_eq!(parsing_name("Microsoft.Windows.Explorer"), r"shell:AppsFolder\Microsoft.Windows.Explorer");
        assert_eq!(parsing_name("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"), "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}");
    }

    #[test]
    fn unpremultiplies() {
        let mut px = [50, 100, 0, 128, 10, 20, 30, 255, 0, 0, 0, 0];
        unpremultiply(&mut px);
        assert_eq!(px, [100, 199, 0, 128, 10, 20, 30, 255, 0, 0, 0, 0]);
    }
}
