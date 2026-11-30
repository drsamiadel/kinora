//! Actions on an app's processes: close (WM_CLOSE to its windows), end (TerminateProcess),
//! suspend / resume (`NtSuspendProcess` / `NtResumeProcess`), lower priority (and restore it).
//! Every call re-checks the lock list and the process identity (pid + creation time), so a
//! reused pid is never hit. Suspended processes and lowered priorities are tracked and put back
//! by [`restore_all`] when Kinora exits, and registered with the watchdog ([`WATCHDOG_ID`],
//! `kinora.exe --startup-restore …`) so a crash puts them back too.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use parking_lot::Mutex;
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::procs::{ntdll, NtProc};
use crate::protected::lock_for;

/// A process identity: (pid, creation FILETIME).
pub type ProcId = (u32, i64);

/// Result of an action on an app.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Done {
    /// Processes acted on.
    pub ok: usize,
    /// Processes that refused (access denied, gone).
    pub failed: usize,
    /// Processes skipped because they are locked.
    pub locked: usize,
}

static SUSPENDED: LazyLock<Mutex<HashSet<ProcId>>> = LazyLock::new(Default::default);
static LOWERED: LazyLock<Mutex<HashMap<ProcId, u32>>> = LazyLock::new(Default::default);

struct Proc(HANDLE);
impl Drop for Proc {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Open a process and check it is still the same one.
fn open(id: ProcId, access: PROCESS_ACCESS_RIGHTS) -> Option<Proc> {
    unsafe {
        let h = Proc(OpenProcess(access | PROCESS_QUERY_LIMITED_INFORMATION, false, id.0).ok()?);
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        GetProcessTimes(h.0, &mut c, &mut e, &mut k, &mut u).ok()?;
        let created = ((c.dwHighDateTime as i64) << 32) | c.dwLowDateTime as i64;
        (created == id.1).then_some(h)
    }
}

fn each(ids: &[ProcId], names: &HashMap<u32, String>, access: PROCESS_ACCESS_RIGHTS, mut f: impl FnMut(ProcId, &Proc) -> bool) -> Done {
    let mut d = Done::default();
    for &id in ids {
        let name = names.get(&id.0).cloned().unwrap_or_default();
        if lock_for(&name, id.0).is_some() {
            d.locked += 1;
            continue;
        }
        match open(id, access) {
            Some(h) if f(id, &h) => d.ok += 1,
            _ => d.failed += 1,
        }
    }
    d
}

/// Kernel names of the given pids (for the lock check of processes we cannot open).
fn kernel_names(ids: &[ProcId]) -> HashMap<u32, String> {
    let want: HashSet<u32> = ids.iter().map(|i| i.0).collect();
    crate::procs::query().into_iter().filter(|p| want.contains(&p.pid)).map(|p| (p.pid, p.name)).collect()
}

/// Is this process still running (same identity)?
pub fn alive(id: ProcId) -> bool {
    match open(id, PROCESS_SYNCHRONIZE) {
        Some(h) => (unsafe { WaitForSingleObject(h.0, 0) }) != windows::Win32::Foundation::WAIT_OBJECT_0,
        None => false,
    }
}

/// Ask the app to close: `WM_CLOSE` to every visible top-level window it owns. Returns the
/// number of windows asked (0 = it has no window; then only [`terminate`] can end it).
pub fn close_windows(ids: &[ProcId]) -> usize {
    let names = kernel_names(ids);
    let pids: HashSet<u32> = ids.iter().filter(|id| lock_for(names.get(&id.0).map(String::as_str).unwrap_or(""), id.0).is_none()).map(|i| i.0).collect();
    if pids.is_empty() {
        return 0;
    }
    struct Ctx {
        pids: HashSet<u32>,
        found: Vec<HWND>,
    }
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> windows::core::BOOL {
        let ctx = unsafe { &mut *(l.0 as *mut Ctx) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        let owner = unsafe { GetWindow(h, GW_OWNER) }.unwrap_or_default();
        if ctx.pids.contains(&pid) && unsafe { IsWindowVisible(h) }.as_bool() && owner.is_invalid() {
            ctx.found.push(h);
        }
        true.into()
    }
    let mut ctx = Ctx { pids, found: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
        for &h in &ctx.found {
            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    ctx.found.len()
}

/// Id of this crate's watchdog restore entry.
pub const WATCHDOG_ID: &str = "startup.procs";
/// Command-line switch the watchdog runs to put processes back after a crash (see [`restore_from_arg`]).
pub const RESTORE_ARG: &str = "--startup-restore";

/// One step of a crash restore.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreStep {
    /// Resume a process Kinora suspended.
    Resume,
    /// Set this priority class back.
    Priority(u32),
}

/// `pid:create:r;pid:create:p32;…` (sorted, so the same sets give the same text).
pub fn encode_restore(suspended: &HashSet<ProcId>, lowered: &HashMap<ProcId, u32>) -> String {
    let mut v: Vec<String> = suspended.iter().map(|(p, c)| format!("{p}:{c}:r")).collect();
    v.extend(lowered.iter().map(|((p, c), cl)| format!("{p}:{c}:p{cl}")));
    v.sort();
    v.join(";")
}

/// Parse [`encode_restore`] text (bad parts are skipped).
pub fn decode_restore(s: &str) -> Vec<(ProcId, RestoreStep)> {
    s.split(';')
        .filter_map(|part| {
            let mut it = part.trim().splitn(3, ':');
            let pid: u32 = it.next()?.parse().ok()?;
            let create: i64 = it.next()?.parse().ok()?;
            let step = match it.next()? {
                "r" => RestoreStep::Resume,
                p => RestoreStep::Priority(p.strip_prefix('p')?.parse().ok()?),
            };
            Some(((pid, create), step))
        })
        .collect()
}

static LAST_SYNC: Mutex<String> = Mutex::new(String::new());

/// Keep the watchdog's restore entry in step with what Kinora suspended / lowered, so a crash
/// still puts the processes back (`kinora.exe --startup-restore …`). Writes only on change.
fn sync_watchdog() {
    let list = {
        let s = SUSPENDED.lock().clone();
        let l = LOWERED.lock().clone();
        encode_restore(&s, &l)
    };
    let mut last = LAST_SYNC.lock();
    if *last == list {
        return;
    }
    use kinora_shell_core::watchdog::{clear_restore, set_restore, Restore};
    if list.is_empty() {
        clear_restore(WATCHDOG_ID);
    } else {
        set_restore(WATCHDOG_ID, Restore::Command { exe: crate::util::self_exe().to_string_lossy().to_string(), args: format!("{RESTORE_ARG} {list}") });
    }
    *last = list;
}

/// Unlocked processes among `ids`.
fn unlocked(ids: &[ProcId], names: &HashMap<u32, String>) -> Vec<ProcId> {
    ids.iter().filter(|id| lock_for(names.get(&id.0).map(String::as_str).unwrap_or(""), id.0).is_none()).copied().collect()
}

/// End processes now (unsaved work is lost; the view confirms first).
pub fn terminate(ids: &[ProcId]) -> Done {
    let names = kernel_names(ids);
    let d = each(ids, &names, PROCESS_TERMINATE, |id, h| {
        let ok = unsafe { TerminateProcess(h.0, 1) }.is_ok();
        if ok {
            SUSPENDED.lock().remove(&id);
            LOWERED.lock().remove(&id);
        }
        ok
    });
    sync_watchdog();
    d
}

fn nt(name: &str) -> Option<NtProc> {
    ntdll(name).map(|f| unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, NtProc>(f) })
}

/// Suspend every process of an app. The watchdog entry is written before anything changes.
pub fn suspend(ids: &[ProcId]) -> Done {
    let Some(f) = nt("NtSuspendProcess") else { return Done { failed: ids.len(), ..Default::default() } };
    let names = kernel_names(ids);
    let todo = unlocked(ids, &names);
    let before = SUSPENDED.lock().clone();
    SUSPENDED.lock().extend(todo.iter().copied());
    sync_watchdog();
    let mut done = HashSet::new();
    let d = each(ids, &names, PROCESS_SUSPEND_RESUME, |id, h| {
        let ok = (unsafe { f(h.0) }) >= 0;
        if ok {
            done.insert(id);
        }
        ok
    });
    {
        let mut s = SUSPENDED.lock();
        for id in &todo {
            if !done.contains(id) && !before.contains(id) {
                s.remove(id);
            }
        }
    }
    sync_watchdog();
    d
}

/// Resume every process of an app (also ones suspended by someone else).
pub fn resume(ids: &[ProcId]) -> Done {
    let Some(f) = nt("NtResumeProcess") else { return Done { failed: ids.len(), ..Default::default() } };
    let names = kernel_names(ids);
    let d = each(ids, &names, PROCESS_SUSPEND_RESUME, |_, h| (unsafe { f(h.0) }) >= 0);
    {
        let mut s = SUSPENDED.lock();
        for id in ids {
            s.remove(id);
        }
    }
    sync_watchdog();
    d
}

/// Below-normal priority (remembers the old class for [`restore_priority`]). The watchdog entry
/// is written before any priority changes.
pub fn lower_priority(ids: &[ProcId]) -> Done {
    let names = kernel_names(ids);
    let todo = unlocked(ids, &names);
    let before: HashSet<ProcId> = LOWERED.lock().keys().copied().collect();
    let olds: Vec<(ProcId, u32)> = todo
        .iter()
        .filter_map(|&id| {
            let h = open(id, PROCESS_QUERY_LIMITED_INFORMATION)?;
            let old = unsafe { GetPriorityClass(h.0) };
            (old != 0).then_some((id, old))
        })
        .collect();
    {
        let mut l = LOWERED.lock();
        for &(id, old) in &olds {
            l.entry(id).or_insert(old);
        }
    }
    sync_watchdog();
    let mut done = HashSet::new();
    let d = each(ids, &names, PROCESS_SET_INFORMATION, |id, h| {
        let ok = olds.iter().any(|(i, _)| *i == id) && unsafe { SetPriorityClass(h.0, BELOW_NORMAL_PRIORITY_CLASS) }.is_ok();
        if ok {
            done.insert(id);
        }
        ok
    });
    {
        let mut l = LOWERED.lock();
        for (id, _) in &olds {
            if !done.contains(id) && !before.contains(id) {
                l.remove(id);
            }
        }
    }
    sync_watchdog();
    d
}

/// Put back the priority Kinora lowered.
pub fn restore_priority(ids: &[ProcId]) -> Done {
    let names = kernel_names(ids);
    let d = each(ids, &names, PROCESS_SET_INFORMATION, |id, h| {
        let Some(old) = LOWERED.lock().get(&id).copied() else { return true };
        unsafe { SetPriorityClass(h.0, PROCESS_CREATION_FLAGS(old)) }.is_ok()
    });
    {
        let mut l = LOWERED.lock();
        for id in ids {
            l.remove(id);
        }
    }
    sync_watchdog();
    d
}

/// Did Kinora lower any of these?
pub fn is_lowered(ids: &[ProcId]) -> bool {
    let l = LOWERED.lock();
    ids.iter().any(|i| l.contains_key(i))
}

/// Resume what Kinora suspended and restore the priorities it lowered (app exit); clears the
/// watchdog entry.
pub fn restore_all() {
    let s: Vec<ProcId> = SUSPENDED.lock().iter().copied().collect();
    if !s.is_empty() {
        resume(&s);
    }
    let l: Vec<ProcId> = LOWERED.lock().keys().copied().collect();
    if !l.is_empty() {
        restore_priority(&l);
    }
    sync_watchdog();
}

/// Body of `kinora.exe --startup-restore <list>` (run by the watchdog after a crash): resume /
/// restore the priority of each listed process whose creation time still matches. Returns the
/// number of processes put back.
pub fn restore_from_arg(list: &str) -> usize {
    let resume_fn = nt("NtResumeProcess");
    let mut n = 0;
    for (id, step) in decode_restore(list) {
        let ok = match step {
            RestoreStep::Resume => match (resume_fn, open(id, PROCESS_SUSPEND_RESUME)) {
                (Some(f), Some(h)) => (unsafe { f(h.0) }) >= 0,
                _ => false,
            },
            RestoreStep::Priority(class) => match open(id, PROCESS_SET_INFORMATION) {
                Some(h) => unsafe { SetPriorityClass(h.0, PROCESS_CREATION_FLAGS(class)) }.is_ok(),
                None => false,
            },
        };
        n += ok as usize;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_processes_are_never_touched() {
        let v = crate::procs::query();
        let csrss: Vec<ProcId> = v.iter().filter(|p| p.name.eq_ignore_ascii_case("csrss.exe")).map(|p| (p.pid, p.create)).collect();
        if !csrss.is_empty() {
            let d = suspend(&csrss);
            assert_eq!(d.locked, csrss.len());
            assert_eq!(d.ok, 0);
            assert_eq!(close_windows(&csrss), 0);
        }
        let system = vec![(4u32, 0i64)];
        assert_eq!(terminate(&system).locked, 1);
    }

    #[test]
    fn restore_list_round_trips() {
        let mut s = HashSet::new();
        s.insert((12u32, 1234567i64));
        let mut l = HashMap::new();
        l.insert((40u32, 99i64), 0x20u32);
        let text = encode_restore(&s, &l);
        assert_eq!(text, "12:1234567:r;40:99:p32");
        let mut back = decode_restore(&text);
        back.sort_by_key(|x| x.0);
        assert_eq!(back, vec![((12, 1234567), RestoreStep::Resume), ((40, 99), RestoreStep::Priority(32))]);
        assert!(decode_restore("junk;1:x:r;2:3:q").is_empty());
        // stale identities are never touched
        let me = std::process::id();
        assert_eq!(restore_from_arg(&format!("{me}:1:r;{me}:1:p32")), 0);
    }

    #[test]
    fn stale_identity_is_refused() {
        let me = std::process::id();
        assert!(open((me, 12345), PROCESS_QUERY_LIMITED_INFORMATION).is_none());
        let v = crate::procs::query();
        let real = v.iter().find(|p| p.pid == me).unwrap();
        assert!(alive((me, real.create)));
    }
}
