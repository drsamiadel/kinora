//! FPS counter: a tiny ETW real-time consumer (the PresentMon idea) that counts `Present()`
//! calls of the game process from the Microsoft-Windows-DXGI and -D3D9 providers. Starting a
//! real-time session needs administrator rights; without them [`start`] fails and the HUD says
//! "run as admin". Runs **only while the HUD is visible**, started and stopped from the HUD's
//! sampler worker (never the shell thread).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::thread::JoinHandle;

use parking_lot::Mutex;
use windows::core::{GUID, PWSTR};
use windows::Win32::Foundation::ERROR_ALREADY_EXISTS;
use windows::Win32::System::Diagnostics::Etw::*;

use kinora_shell_core::util;

const DXGI: GUID = GUID::from_u128(0xCA11C036_0102_4A2D_A6AD_F03CFED5D3C9);
const D3D9: GUID = GUID::from_u128(0x783ACA0A_790E_4D7F_8451_AA85050511C6);
const SESSION: &str = "Kinora-FPS";

static PID: AtomicU32 = AtomicU32::new(0);
static PRESENTS: AtomicU64 = AtomicU64::new(0);
static RUNNING: AtomicBool = AtomicBool::new(false);

struct Etw {
    session: CONTROLTRACE_HANDLE,
    consumer: PROCESSTRACE_HANDLE,
    thread: Option<JoinHandle<()>>,
    t0: f64,
    last_t: f64,
    last_count: u64,
    acc_presents: u64, // this game session, earlier HUD periods
    acc_secs: f64,
}

static ST: Mutex<Etw> = Mutex::new(Etw {
    session: CONTROLTRACE_HANDLE { Value: 0 },
    consumer: PROCESSTRACE_HANDLE { Value: 0 },
    thread: None,
    t0: 0.0,
    last_t: 0.0,
    last_count: 0,
    acc_presents: 0,
    acc_secs: 0.0,
});

#[repr(C)]
struct Props {
    p: EVENT_TRACE_PROPERTIES,
    name: [u16; 64],
}

fn props() -> Box<Props> {
    let mut pr: Box<Props> = Box::new(unsafe { std::mem::zeroed() });
    pr.p.Wnode.BufferSize = std::mem::size_of::<Props>() as u32;
    pr.p.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
    pr.p.Wnode.ClientContext = 1; // QPC timestamps
    pr.p.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
    pr.p.BufferSize = 64;
    pr.p.MinimumBuffers = 8;
    pr.p.FlushTimer = 1;
    pr.p.LoggerNameOffset = std::mem::offset_of!(Props, name) as u32;
    pr
}

unsafe extern "system" fn on_event(r: *mut EVENT_RECORD) {
    let r = unsafe { &*r };
    if r.EventHeader.ProcessId != PID.load(Ordering::Relaxed) {
        return;
    }
    let id = r.EventHeader.EventDescriptor.Id;
    let pg = r.EventHeader.ProviderId;
    if (pg == DXGI && (id == 42 || id == 55)) || (pg == D3D9 && id == 1) {
        PRESENTS.fetch_add(1, Ordering::Relaxed);
    }
}

fn invalid(h: PROCESSTRACE_HANDLE) -> bool {
    h.Value == 0 || h.Value == u64::MAX // INVALID_PROCESSTRACE_HANDLE
}

/// Start counting presents of `pid` (admin only). Worker thread.
pub fn start(pid: u32) -> bool {
    stop();
    if !crate::boost::elevated() || pid == 0 {
        return false;
    }
    PID.store(pid, Ordering::SeqCst);
    PRESENTS.store(0, Ordering::SeqCst);
    let name = util::wide(SESSION);
    let mut st = ST.lock();
    unsafe {
        let mut pr = props();
        let mut session = CONTROLTRACE_HANDLE::default();
        let mut r = StartTraceW(&mut session, windows::core::PCWSTR(name.as_ptr()), &mut pr.p);
        if r == ERROR_ALREADY_EXISTS {
            // left over from a crash: stop and retry
            let mut stop = props();
            let _ = ControlTraceW(CONTROLTRACE_HANDLE::default(), windows::core::PCWSTR(name.as_ptr()), &mut stop.p, EVENT_TRACE_CONTROL_STOP);
            pr = props();
            r = StartTraceW(&mut session, windows::core::PCWSTR(name.as_ptr()), &mut pr.p);
        }
        if r.0 != 0 {
            return false;
        }
        st.session = session;
        for g in [DXGI, D3D9] {
            let _ = EnableTraceEx2(session, &g, EVENT_CONTROL_CODE_ENABLE_PROVIDER.0, TRACE_LEVEL_VERBOSE as u8, u64::MAX, 0, 0, None);
        }
        let mut lf: EVENT_TRACE_LOGFILEW = std::mem::zeroed();
        let mut lname = util::wide(SESSION);
        lf.LoggerName = PWSTR(lname.as_mut_ptr());
        lf.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        lf.Anonymous2.EventRecordCallback = Some(on_event);
        let consumer = OpenTraceW(&mut lf);
        if invalid(consumer) {
            drop(st);
            stop_session();
            return false;
        }
        st.consumer = consumer;
        let h = consumer;
        st.thread = std::thread::Builder::new()
            .name("kinora-game-etw".into())
            .spawn(move || {
                crate::boost::background_thread(true);
                let _ = ProcessTrace(&[h], None, None); // blocks until the session stops
            })
            .ok();
    }
    RUNNING.store(true, Ordering::SeqCst);
    let now = util::now();
    st.t0 = now;
    st.last_t = now;
    st.last_count = 0;
    true
}

/// Follow another process (launcher → game).
pub fn set_pid(pid: u32) {
    PID.store(pid, Ordering::SeqCst);
}

fn stop_session() {
    let mut st = ST.lock();
    let name = util::wide(SESSION);
    unsafe {
        if st.session.Value != 0 {
            let mut pr = props();
            let _ = ControlTraceW(st.session, windows::core::PCWSTR(name.as_ptr()), &mut pr.p, EVENT_TRACE_CONTROL_STOP);
            st.session = CONTROLTRACE_HANDLE::default();
        }
        if !invalid(st.consumer) {
            let _ = CloseTrace(st.consumer);
            st.consumer = PROCESSTRACE_HANDLE::default();
        }
    }
    let t = st.thread.take();
    drop(st);
    if let Some(t) = t {
        let _ = t.join();
    }
}

/// Stop counting (keeps the session average).
pub fn stop() {
    if RUNNING.swap(false, Ordering::SeqCst) {
        let mut st = ST.lock();
        st.acc_presents += PRESENTS.load(Ordering::SeqCst);
        st.acc_secs += util::now() - st.t0;
    }
    stop_session();
}

/// Is the counter running?
pub fn running() -> bool {
    RUNNING.load(Ordering::SeqCst)
}

/// Presents per second since the previous call (`None` if unknown).
pub fn sample() -> Option<f64> {
    if !running() {
        return None;
    }
    let mut st = ST.lock();
    let t = util::now();
    let c = PRESENTS.load(Ordering::SeqCst);
    let dt = t - st.last_t;
    if dt < 0.2 {
        return None;
    }
    let fps = (c.saturating_sub(st.last_count)) as f64 / dt;
    st.last_t = t;
    st.last_count = c;
    Some(fps)
}

/// A game session starts: forget the previous average.
pub fn session_reset() {
    let mut st = ST.lock();
    st.acc_presents = 0;
    st.acc_secs = 0.0;
}

/// Average FPS over the time the counter ran this session (`None` if unknown).
pub fn session_average() -> Option<f64> {
    let st = ST.lock();
    let (mut secs, mut c) = (st.acc_secs, st.acc_presents);
    if running() {
        secs += util::now() - st.t0;
        c += PRESENTS.load(Ordering::SeqCst);
    }
    (secs >= 2.0 && c > 0).then(|| c as f64 / secs)
}
