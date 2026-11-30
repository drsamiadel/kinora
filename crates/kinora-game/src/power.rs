//! Power plans: find the right scheme for a [`PowerChoice`] and a small **request stack** so
//! Game Mode and app profiles can nest. The plan that was active before the first request is
//! captured once, the newest request wins, and when the last owner releases, the original plan
//! is put back. A watchdog entry (`game.power` / `game.powerOverlay`) is written before any
//! change so a crash restores it too.
//!
//! Callable from any thread (a mutex guards the stack); Game Mode calls [`request`] from its
//! background worker and [`release`] from the shell thread.

use parking_lot::Mutex;
use windows::core::{GUID, PCWSTR};
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::System::Com::{CLSIDFromString, StringFromGUID2};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Power::{
    PowerEnumerate, PowerGetActiveScheme, PowerReadACValueIndex, PowerReadFriendlyName, PowerSetActiveScheme, ACCESS_SCHEME,
};

use kinora_shell_core::{settings, util, watchdog};

use crate::profiles::PowerChoice;

/// Balanced.
pub const BALANCED: GUID = GUID::from_u128(0x381b4222_f694_41f0_9685_ff5bb260df2e);
/// High performance.
pub const HIGH: GUID = GUID::from_u128(0x8c5e7fda_e8bf_4a96_9a85_a6e23a8c635c);
/// Power saver.
pub const SAVER: GUID = GUID::from_u128(0xa1841308_3541_4fab_bc81_f71556f20b4a);
/// Ultimate performance.
pub const ULTIMATE: GUID = GUID::from_u128(0xe9a42b02_d5df_448d_aa00_03f14749eb61);
const NO_SUBGROUP: GUID = GUID::from_u128(0xfea3413e_7e05_4911_9a71_700331f1c294);
const PERSONALITY: GUID = GUID::from_u128(0x245d8541_3943_4422_b025_13a784f679b7);
/// "Best performance" power mode overlay (modern-standby machines with only Balanced).
pub const OVERLAY_BEST: GUID = GUID::from_u128(0xded574b5_45a0_4f42_8737_46345c09c238);

/// Watchdog / settings id of the power-plan restore entry.
pub const RESTORE_SCHEME: &str = "game.power";
/// Watchdog / settings id of the power-mode overlay restore entry.
pub const RESTORE_OVERLAY: &str = "game.powerOverlay";

/// What to switch to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// A power scheme.
    Scheme(GUID),
    /// A power-mode overlay (on Balanced).
    Overlay(GUID),
}

// ---- schemes ----------------------------------------------------------------------------------------

/// The active power scheme.
pub fn active_scheme() -> Option<GUID> {
    let mut p: *mut GUID = std::ptr::null_mut();
    unsafe {
        if PowerGetActiveScheme(None, &mut p).is_err() || p.is_null() {
            return None;
        }
        let g = *p;
        let _ = LocalFree(Some(HLOCAL(p as *mut _)));
        Some(g)
    }
}

fn set_scheme(g: &GUID) -> bool {
    unsafe { PowerSetActiveScheme(None, Some(g)).is_ok() }
}

/// Every installed scheme.
pub fn schemes() -> Vec<GUID> {
    let mut out = Vec::new();
    for i in 0..64u32 {
        let mut g = GUID::zeroed();
        let mut sz = std::mem::size_of::<GUID>() as u32;
        let r = unsafe { PowerEnumerate(None, None, None, ACCESS_SCHEME, i, Some(&mut g as *mut GUID as *mut u8), &mut sz) };
        if r.is_err() {
            break;
        }
        out.push(g);
    }
    out
}

/// Friendly (localised) name of a scheme.
pub fn scheme_name(g: &GUID) -> String {
    let mut buf = [0u16; 256];
    let mut n = (buf.len() * 2) as u32;
    let r = unsafe { PowerReadFriendlyName(None, Some(g), None, None, Some(buf.as_mut_ptr() as *mut u8), &mut n) };
    if r.is_err() {
        return String::new();
    }
    util::from_wide(&buf)
}

fn personality(g: &GUID) -> Option<u32> {
    let mut v = 99u32;
    let r = unsafe { PowerReadACValueIndex(None, Some(g), Some(&NO_SUBGROUP), Some(&PERSONALITY), &mut v) };
    r.is_ok().then_some(v)
}

fn find(list: &[GUID], want: GUID) -> Option<GUID> {
    list.contains(&want).then_some(want)
}

fn by_name(list: &[GUID], part: &str) -> Option<GUID> {
    list.iter().copied().find(|g| scheme_name(g).to_lowercase().contains(part))
}

fn by_personality(list: &[GUID], p: u32) -> Option<GUID> {
    list.iter().copied().find(|g| personality(g) == Some(p))
}

/// Resolve a choice to a concrete target on this PC (None = keep / not available).
pub fn resolve(choice: PowerChoice) -> Option<Target> {
    let list = schemes();
    let ultimate = || find(&list, ULTIMATE).or_else(|| by_name(&list, "ultimate"));
    let high = || find(&list, HIGH).or_else(|| by_personality(&list, 1));
    let overlay = || overlay_api().is_some().then_some(Target::Overlay(OVERLAY_BEST));
    match choice {
        PowerChoice::Keep => None,
        PowerChoice::Balanced => find(&list, BALANCED).or_else(|| by_personality(&list, 2)).map(Target::Scheme),
        PowerChoice::Saver => find(&list, SAVER).or_else(|| by_personality(&list, 0)).map(Target::Scheme),
        PowerChoice::High => high().or_else(ultimate).map(Target::Scheme).or_else(overlay),
        PowerChoice::Ultimate | PowerChoice::Best => ultimate().or_else(high).map(Target::Scheme).or_else(overlay),
    }
}

/// Name of the active plan (for the UI).
pub fn active_name() -> String {
    active_scheme().map(|g| scheme_name(&g)).unwrap_or_default()
}

// ---- overlay (power mode slider) ---------------------------------------------------------------------

type OverlayGet = unsafe extern "system" fn(*mut GUID) -> u32;
type OverlaySet = unsafe extern "system" fn(*const GUID) -> u32;

fn overlay_api() -> Option<(OverlayGet, OverlaySet)> {
    unsafe {
        let m = LoadLibraryW(PCWSTR(util::wide("powrprof.dll").as_ptr())).ok()?;
        let g = GetProcAddress(m, windows::core::s!("PowerGetEffectiveOverlayScheme"))?;
        let s = GetProcAddress(m, windows::core::s!("PowerSetActiveOverlayScheme"))?;
        Some((std::mem::transmute::<unsafe extern "system" fn() -> isize, OverlayGet>(g), std::mem::transmute::<unsafe extern "system" fn() -> isize, OverlaySet>(s)))
    }
}

fn overlay_get() -> Option<GUID> {
    let (get, _) = overlay_api()?;
    let mut g = GUID::zeroed();
    (unsafe { get(&mut g) } == 0).then_some(g)
}

fn overlay_set(g: &GUID) -> bool {
    overlay_api().map(|(_, set)| unsafe { set(g) } == 0).unwrap_or(false)
}

/// `{xxxxxxxx-…}` string of a GUID.
pub fn guid_str(g: &GUID) -> String {
    let mut b = [0u16; 64];
    let n = unsafe { StringFromGUID2(g, &mut b) };
    util::from_wide(&b[..(n.max(1) as usize - 1).min(b.len())])
}

/// Parse a GUID string (braces optional).
pub fn parse_guid(s: &str) -> Option<GUID> {
    let t = s.trim().trim_start_matches('{').trim_end_matches('}');
    if t.len() < 36 {
        return None;
    }
    let w = util::wide(&format!("{{{}}}", &t[..36]));
    unsafe { CLSIDFromString(PCWSTR(w.as_ptr())) }.ok()
}

// ---- request stack -------------------------------------------------------------------------------------

struct Stack {
    entries: Vec<(String, Target)>,
    base_scheme: Option<GUID>,
    base_overlay: Option<GUID>,
}

static STACK: Mutex<Stack> = Mutex::new(Stack { entries: Vec::new(), base_scheme: None, base_overlay: None });

/// Ask for `target` on behalf of `owner` (`"game"`, `"profile.3"`). Replaces the owner's
/// previous request; the newest request is applied. Returns true when the target is active.
pub fn request(owner: &str, target: Target) -> bool {
    let mut s = STACK.lock();
    s.entries.retain(|(o, _)| o != owner);
    s.entries.push((owner.to_owned(), target));
    apply_top(&mut s)
}

/// Drop `owner`'s request; the previous request (or the original plan) comes back.
pub fn release(owner: &str) {
    let mut s = STACK.lock();
    let n = s.entries.len();
    s.entries.retain(|(o, _)| o != owner);
    if s.entries.len() != n {
        apply_top(&mut s);
    }
}

/// Does `owner` hold a request?
pub fn holds(owner: &str) -> bool {
    STACK.lock().entries.iter().any(|(o, _)| o == owner)
}

/// Release everything (module stop; also on the crash path, so it never blocks: if the stack
/// is locked by a dying frame, the watchdog restores the plan instead).
pub fn release_all() {
    if let Some(mut s) = STACK.try_lock_for(std::time::Duration::from_millis(500)) {
        s.entries.clear();
        apply_top(&mut s);
    }
}

fn apply_top(s: &mut Stack) -> bool {
    let top = s.entries.last().map(|e| e.1);
    let mut ok = true;
    // scheme
    match top {
        Some(Target::Scheme(g)) => {
            if s.base_scheme.is_none() {
                s.base_scheme = active_scheme();
                if let Some(b) = s.base_scheme {
                    watchdog::set_restore(RESTORE_SCHEME, watchdog::Restore::PowerScheme(guid_str(&b)));
                }
            }
            if active_scheme() != Some(g) {
                ok = set_scheme(&g);
            }
        }
        _ => {
            if let Some(b) = s.base_scheme.take() {
                if active_scheme() != Some(b) {
                    set_scheme(&b);
                }
                watchdog::clear_restore(RESTORE_SCHEME);
            }
        }
    }
    // overlay
    match top {
        Some(Target::Overlay(g)) => {
            if s.base_overlay.is_none() {
                s.base_overlay = overlay_get();
                if let Some(b) = s.base_overlay {
                    watchdog::set_restore(RESTORE_OVERLAY, overlay_restore_entry(&b));
                }
            }
            if overlay_get() != Some(g) {
                ok = overlay_set(&g);
            }
        }
        _ => {
            if let Some(b) = s.base_overlay.take() {
                if overlay_get() != Some(b) {
                    overlay_set(&b);
                }
                watchdog::clear_restore(RESTORE_OVERLAY);
            }
        }
    }
    ok
}

/// The core watchdog has no overlay entry kind yet, so the overlay is restored with
/// `powercfg /overlaysetactive <guid>` (see the crate report).
fn overlay_restore_entry(g: &GUID) -> watchdog::Restore {
    watchdog::Restore::Command { exe: "powercfg.exe".into(), args: format!("/overlaysetactive {}", guid_str(g).trim_matches(['{', '}'])) }
}

/// At start: restore anything a previous Kinora run left behind under `game.*` watchdog ids
/// (it ended without the watchdog running, e.g. power loss). Port of C++ `boostRecoverCrash`.
pub fn recover_leftovers() {
    let Some(serde_json::Value::Object(m)) = settings::get_value(watchdog::KEY) else { return };
    for (id, v) in m {
        if !id.starts_with("game.") && !id.starts_with("profile.") {
            continue;
        }
        if let Some(r) = watchdog::Restore::from_json(&v) {
            match &r {
                watchdog::Restore::Command { exe, args } if exe.eq_ignore_ascii_case("powercfg.exe") => {
                    if let Some(g) = args.split_whitespace().nth(1).and_then(parse_guid) {
                        overlay_set(&g);
                    }
                }
                _ => watchdog::apply(&r),
            }
            util::log(format!("game: restored a setting left over by the last run ({id})"));
        }
        watchdog::clear_restore(&id);
    }
    // Legacy keys written by the C++ Game Mode.
    for (k, overlay) in [("game.restoreScheme", false), ("game.restoreOverlay", true)] {
        let s = settings::get_str(k, "");
        if let Some(g) = parse_guid(&s) {
            if overlay {
                overlay_set(&g);
            } else {
                set_scheme(&g);
            }
        }
        if settings::has(k) {
            settings::remove(k);
        }
    }
}
