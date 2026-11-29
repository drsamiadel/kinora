//! The download engine: queue, job threads, connection workers, resume, retries.
//!
//! * **Queue** — every download is a [`Job`]; at most [`Config::max_active`] run at once, the
//!   others wait as [`Status::Queued`] in the order they were added. A running job owns one
//!   *job thread* (`kinora-dl-<id>`), which probes the server, starts the connection workers,
//!   watches speed / ETA, saves the state every few seconds and decides what happens next.
//! * **Probe** — one `GET` with `Range: bytes=<first missing byte>-`. A `206` with a known total
//!   means ranges work: the file is cut into segments ([`crate::segment::plan`]) and the probe's
//!   body becomes the first connection (no extra request). A `200` (or an unknown size) means
//!   one connection, written sequentially; such downloads restart from zero after a failure.
//! * **Connections** — each worker downloads one segment with `Range: bytes=pos-(end-1)`,
//!   writes at its offset into one pre-allocated sparse `<name>.kpart` file and, when done,
//!   takes a free segment or splits the busiest one ([`crate::segment::next_work`]).
//! * **Resume** — the segment positions are saved in the job's JSON file; on resume the probe
//!   must answer `206` with the same total and the same ETag / Last-Modified (only the size
//!   after "Refresh address"), else the download restarts from zero (the file changed).
//! * **Failures** — a connection retries a few times with backoff; when every connection gave
//!   up, the job waits (2 s, 4 s … 60 s) and tries again, up to [`Config::max_retries`] times
//!   in a row without progress (network loss). 404 / 403 / bad addresses fail at once.
//! * **Speed limit** — one [`Limiter`] for all connections of all downloads.
//! * Every thread runs in Windows' background mode (low CPU and I/O priority).

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};

use crate::http::{same_entity, status_error, Info, Net, NetError};
use crate::limiter::Limiter;
use crate::naming;
use crate::segment::{self, Segment, Work};
use crate::state::{self, Kind, Record, Status};

/// Engine settings (the app builds them from Settings › Downloads).
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// Where the job files live (`%APPDATA%\Kinora\downloads`).
    pub state_dir: PathBuf,
    /// Default folder for new downloads.
    pub download_dir: PathBuf,
    /// Connections per download (1–16).
    pub connections: usize,
    /// Downloads running at the same time (1–10).
    pub max_active: usize,
    /// Global speed limit, bytes per second (0 = unlimited).
    pub speed_limit: u64,
    /// Sort new downloads into category subfolders (Video, Music, Compressed…).
    pub categories: bool,
    /// Use Windows' proxy settings.
    pub system_proxy: bool,
    /// Compute SHA-256 after each download.
    pub sha256: bool,
    /// Job-level retries in a row without progress before giving up.
    pub max_retries: u32,
    /// Smallest piece worth its own connection.
    pub min_piece: u64,
    /// Start downloads that were queued / running when Kinora closed.
    pub resume_at_start: bool,
    /// Run workers in Windows' background mode (low CPU + I/O priority).
    pub low_priority: bool,
    /// Backoff unit (tests shorten it).
    pub backoff: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            state_dir: std::env::temp_dir().join("kinora-downloads"),
            download_dir: std::env::temp_dir(),
            connections: 8,
            max_active: 3,
            speed_limit: 0,
            categories: false,
            system_proxy: true,
            sha256: false,
            max_retries: 20,
            min_piece: segment::MIN_PIECE,
            resume_at_start: true,
            low_priority: true,
            backoff: Duration::from_secs(1),
        }
    }
}

/// A new file download.
#[derive(Clone, Debug, Default)]
pub struct NewDownload {
    /// `http(s)://` address.
    pub url: String,
    /// Folder (default: [`Config::download_dir`], with category subfolders when enabled).
    pub dir: Option<PathBuf>,
    /// Connections (default: [`Config::connections`]).
    pub connections: Option<usize>,
    /// Add paused instead of queued.
    pub paused: bool,
}

/// What a running download is doing right now.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Phase {
    /// Nothing (not running).
    #[default]
    Idle,
    /// Asking the server.
    Connecting,
    /// Receiving data.
    Receiving,
    /// Waiting before the next try.
    Retrying {
        /// Seconds left.
        secs: u32,
        /// Try number.
        attempt: u32,
    },
    /// Pausing / cancelling (connections are closing).
    Stopping,
    /// Renaming / merging.
    Finishing,
}

/// A download as the UI sees it.
#[derive(Clone, Debug)]
pub struct Snapshot {
    /// Id.
    pub id: u64,
    /// File or video.
    pub kind: Kind,
    /// Address.
    pub url: String,
    /// File name (or video title; empty until known).
    pub name: String,
    /// Final path once known.
    pub path: Option<PathBuf>,
    /// Folder.
    pub dir: PathBuf,
    /// Total bytes when known.
    pub size: Option<u64>,
    /// Bytes done.
    pub done: u64,
    /// List state.
    pub status: Status,
    /// What a running download does.
    pub phase: Phase,
    /// Last error (English, `" — "` + detail).
    pub error: Option<String>,
    /// Bytes per second (smoothed).
    pub speed: f64,
    /// Seconds left.
    pub eta: Option<u64>,
    /// Segments sorted by start (for the per-connection bar).
    pub segments: Vec<Segment>,
    /// Open connections.
    pub connections: usize,
    /// Ranges / resume supported.
    pub resumable: bool,
    /// SHA-256 (hex) when computed.
    pub sha256: Option<String>,
    /// SHA-256 being computed.
    pub hashing: bool,
    /// Added (unix seconds).
    pub added: u64,
    /// Finished (unix seconds).
    pub finished: Option<u64>,
    /// Video options and playlist progress.
    pub video: Option<crate::video::VideoJob>,
}

impl Snapshot {
    /// 0..1 when the size is known.
    pub fn fraction(&self) -> Option<f64> {
        match self.size {
            Some(0) => Some(1.0),
            Some(s) => Some((self.done as f64 / s as f64).clamp(0.0, 1.0)),
            None => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Ctl {
    Run = 0,
    Pause = 1,
    Cancel = 2,
    Remove = 3,
    RemoveWithFile = 4,
    Requeue = 5,
    Shutdown = 6,
}

impl Ctl {
    fn from(v: u8) -> Ctl {
        match v {
            1 => Ctl::Pause,
            2 => Ctl::Cancel,
            3 => Ctl::Remove,
            4 => Ctl::RemoveWithFile,
            5 => Ctl::Requeue,
            6 => Ctl::Shutdown,
            _ => Ctl::Run,
        }
    }
}

/// Mutable state of a job (one lock: the segments and who works on them change together).
pub(crate) struct JobState {
    pub rec: Record,
    /// `busy[i]`: segment `i` has a connection.
    pub busy: Vec<bool>,
    pub phase: Phase,
    pub speed: f64,
    pub eta: Option<u64>,
    pub conns: usize,
    pub hashing: bool,
    samples: VecDeque<(Instant, u64)>,
}

pub(crate) struct Job {
    pub id: u64,
    pub st: Mutex<JobState>,
    ctl: AtomicU8,
    running: AtomicBool,
    /// Bytes received (for the speed).
    pub bytes: AtomicU64,
}

impl Job {
    fn new(rec: Record) -> Job {
        Job {
            id: rec.id,
            st: Mutex::new(JobState { rec, busy: Vec::new(), phase: Phase::Idle, speed: 0.0, eta: None, conns: 0, hashing: false, samples: VecDeque::new() }),
            ctl: AtomicU8::new(Ctl::Run as u8),
            running: AtomicBool::new(false),
            bytes: AtomicU64::new(0),
        }
    }
    pub(crate) fn ctl(&self) -> Ctl {
        Ctl::from(self.ctl.load(Ordering::SeqCst))
    }
    fn set_ctl(&self, c: Ctl) {
        self.ctl.store(c as u8, Ordering::SeqCst);
    }
    /// Should the job stop (pause, cancel, remove, shutdown, refreshed address)?
    pub(crate) fn stopping(&self) -> bool {
        self.ctl() != Ctl::Run
    }
    pub(crate) fn set_phase(&self, p: Phase) {
        self.st.lock().phase = p;
        crate::SIGNAL.bump();
    }
    fn snapshot(&self) -> Snapshot {
        let st = self.st.lock();
        let r = &st.rec;
        let mut segments = r.segments.clone();
        segments.sort_by_key(|s| s.start);
        let running = self.running.load(Ordering::SeqCst);
        Snapshot {
            id: r.id,
            kind: r.kind,
            url: r.url.clone(),
            name: r.name.clone(),
            path: r.path.clone(),
            dir: r.dir.clone(),
            size: r.size,
            done: r.downloaded(),
            status: r.status,
            phase: if running { st.phase } else { Phase::Idle },
            error: r.error.clone(),
            speed: if running { st.speed } else { 0.0 },
            eta: if running { st.eta } else { None },
            segments,
            connections: if running { st.conns } else { 0 },
            resumable: r.resumable,
            sha256: r.sha256.clone(),
            hashing: st.hashing,
            added: r.added,
            finished: r.finished,
            video: r.video.clone(),
        }
    }
}

pub(crate) struct Inner {
    pub cfg: RwLock<Config>,
    jobs: Mutex<Vec<Arc<Job>>>,
    next_id: AtomicU64,
    pub limiter: Limiter,
    net: RwLock<Arc<Net>>,
    naming: Mutex<()>,
    on_complete: RwLock<Option<Arc<dyn Fn(&Snapshot) + Send + Sync>>>,
    shutting_down: AtomicBool,
}

/// The download manager. Cheap to clone; every method may be called from any thread and
/// returns at once (network and disk work happens on the engine's own threads).
#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Put the calling thread into Windows' background mode (low CPU and I/O priority).
#[cfg_attr(not(windows), allow(unused_variables))]
pub(crate) fn lower_priority(on: bool) {
    #[cfg(windows)]
    if on {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
        // SAFETY: pseudo handle of the current thread.
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
        }
    }
}

/// Free bytes on the volume of `dir`.
fn free_space(dir: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let w = kinora_shell_core::util::wide(&dir.to_string_lossy());
        let mut free = 0u64;
        // SAFETY: valid NUL-terminated path and out pointer.
        unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), Some(&mut free), None, None) }.ok()?;
        Some(free)
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        None
    }
}

/// Mark a file sparse, so writing far into a pre-sized file does not zero-fill the gap first.
fn make_sparse(f: &File) {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Ioctl::FSCTL_SET_SPARSE;
        use windows::Win32::System::IO::DeviceIoControl;
        let mut ret = 0u32;
        // SAFETY: valid file handle; no buffers.
        unsafe {
            let _ = DeviceIoControl(HANDLE(f.as_raw_handle() as _), FSCTL_SET_SPARSE, None, 0, None, 0, Some(&mut ret), None);
        }
    }
    #[cfg(not(windows))]
    let _ = f;
}

fn write_all_at(f: &File, mut buf: &[u8], mut pos: u64) -> std::io::Result<()> {
    #[cfg(windows)]
    use std::os::windows::fs::FileExt;
    #[cfg(unix)]
    use std::os::unix::fs::FileExt;
    while !buf.is_empty() {
        #[cfg(windows)]
        let n = f.seek_write(buf, pos)?;
        #[cfg(unix)]
        let n = f.write_at(buf, pos)?;
        if n == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::WriteZero, "write returned 0"));
        }
        buf = &buf[n..];
        pos += n as u64;
    }
    Ok(())
}

/// Move files to the Recycle Bin (silent).
pub(crate) fn recycle(paths: &[PathBuf]) -> bool {
    let paths: Vec<&PathBuf> = paths.iter().filter(|p| p.exists()).collect();
    if paths.is_empty() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::UI::Shell::{SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, FO_DELETE, SHFILEOPSTRUCTW};
        let mut list: Vec<u16> = Vec::new();
        for p in &paths {
            list.extend(p.as_os_str().encode_wide());
            list.push(0);
        }
        list.push(0);
        let mut op = SHFILEOPSTRUCTW {
            wFunc: FO_DELETE,
            pFrom: PCWSTR(list.as_ptr()),
            fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOF_WANTNUKEWARNING).0 as u16,
            ..Default::default()
        };
        // SAFETY: double-NUL-terminated list alive for the call.
        let r = unsafe { SHFileOperationW(&mut op) };
        r == 0 && !op.fAnyOperationsAborted.as_bool()
    }
    #[cfg(not(windows))]
    {
        paths.iter().all(|p| std::fs::remove_file(p).is_ok())
    }
}

/// How one attempt ended (job level).
pub(crate) enum Attempt {
    Stop,
    Retry(String),
    Fatal(String),
    Restart,
}

fn net_attempt(e: NetError) -> Attempt {
    match e {
        NetError::Retry(m) => Attempt::Retry(m),
        NetError::Fatal(m) => Attempt::Fatal(m),
    }
}

/// How a job thread ended.
pub(crate) enum Outcome {
    Done,
    Stopped,
    Failed(String),
}

impl Engine {
    /// Load the saved downloads from `cfg.state_dir`. Downloads that were running when
    /// Kinora closed are queued again (paused when `cfg.resume_at_start` is off); nothing
    /// starts before [`Engine::kick`] or another call that schedules.
    pub fn new(cfg: Config) -> Engine {
        let _ = std::fs::create_dir_all(&cfg.state_dir);
        let mut jobs = Vec::new();
        let mut max_id = 0;
        for mut rec in state::load_all(&cfg.state_dir) {
            max_id = max_id.max(rec.id);
            if rec.status == Status::Downloading {
                rec.status = Status::Queued;
            }
            if rec.status == Status::Queued && !cfg.resume_at_start {
                rec.status = Status::Paused;
            }
            jobs.push(Arc::new(Job::new(rec)));
        }
        let net = Arc::new(Net::new(cfg.system_proxy));
        let limiter = Limiter::new(cfg.speed_limit);
        Engine {
            inner: Arc::new(Inner {
                cfg: RwLock::new(cfg),
                jobs: Mutex::new(jobs),
                next_id: AtomicU64::new(max_id.max(unix_now()) + 1),
                limiter,
                net: RwLock::new(net),
                naming: Mutex::new(()),
                on_complete: RwLock::new(None),
                shutting_down: AtomicBool::new(false),
            }),
        }
    }

    /// Current settings.
    pub fn config(&self) -> Config {
        self.inner.cfg.read().clone()
    }

    /// Apply new settings (speed limit and slots at once; connections for new downloads).
    pub fn set_config(&self, cfg: Config) {
        let proxy_changed = self.inner.cfg.read().system_proxy != cfg.system_proxy;
        self.inner.limiter.set_rate(cfg.speed_limit);
        if proxy_changed {
            *self.inner.net.write() = Arc::new(Net::new(cfg.system_proxy));
        }
        *self.inner.cfg.write() = cfg;
        schedule(&self.inner);
    }

    /// Called (on an engine thread) when a download completes.
    pub fn set_on_complete(&self, f: impl Fn(&Snapshot) + Send + Sync + 'static) {
        *self.inner.on_complete.write() = Some(Arc::new(f));
    }

    /// Start queued downloads (up to the limit).
    pub fn kick(&self) {
        schedule(&self.inner);
    }

    fn job(&self, id: u64) -> Option<Arc<Job>> {
        self.inner.jobs.lock().iter().find(|j| j.id == id).cloned()
    }

    pub(crate) fn add_record(&self, mut rec: Record) -> u64 {
        let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst);
        rec.id = id;
        rec.version = state::VERSION;
        rec.added = unix_now();
        let dir = self.inner.cfg.read().state_dir.clone();
        if let Err(e) = state::save(&dir, &rec) {
            log::warn!("downloads: cannot save {id}: {e}");
        }
        self.inner.jobs.lock().push(Arc::new(Job::new(rec)));
        crate::SIGNAL.bump();
        schedule(&self.inner);
        id
    }

    /// Queue a file download. An unfinished download of the same address is resumed instead
    /// (its id is returned).
    pub fn add(&self, req: NewDownload) -> Result<u64, String> {
        if !naming::is_http_url(&req.url) {
            return Err("Enter an http:// or https:// address.".into());
        }
        let url = naming::normalize_url(&req.url);
        let dup = self.inner.jobs.lock().iter().find(|j| {
            let st = j.st.lock();
            st.rec.kind == Kind::File && st.rec.url == url && st.rec.status != Status::Completed
        }).cloned();
        if let Some(j) = dup {
            if !req.paused {
                self.resume(j.id);
            }
            return Ok(j.id);
        }
        let cfg = self.config();
        let rec = Record {
            kind: Kind::File,
            url,
            categorize: req.dir.is_none() && cfg.categories,
            dir: req.dir.unwrap_or(cfg.download_dir),
            connections: req.connections.unwrap_or(cfg.connections).clamp(1, 16),
            status: if req.paused { Status::Paused } else { Status::Queued },
            ..Default::default()
        };
        Ok(self.add_record(rec))
    }

    /// Every download, oldest first.
    pub fn list(&self) -> Vec<Snapshot> {
        let jobs: Vec<Arc<Job>> = self.inner.jobs.lock().clone();
        jobs.iter().map(|j| j.snapshot()).collect()
    }

    /// One download.
    pub fn get(&self, id: u64) -> Option<Snapshot> {
        self.job(id).map(|j| j.snapshot())
    }

    /// Is anything queued or running?
    pub fn has_active(&self) -> bool {
        let jobs: Vec<Arc<Job>> = self.inner.jobs.lock().clone();
        jobs.iter().any(|j| j.running.load(Ordering::SeqCst) || j.st.lock().rec.status.is_active())
    }

    /// Pause (connections close; the progress is kept).
    pub fn pause(&self, id: u64) {
        let Some(j) = self.job(id) else { return };
        if j.running.load(Ordering::SeqCst) {
            j.set_ctl(Ctl::Pause);
            j.set_phase(Phase::Stopping);
        } else {
            let mut st = j.st.lock();
            if st.rec.status == Status::Queued {
                st.rec.status = Status::Paused;
                drop(st);
                self.inner.save(&j);
            }
        }
        crate::SIGNAL.bump();
    }

    /// Resume / retry / restart a paused, failed or canceled download.
    pub fn resume(&self, id: u64) {
        let Some(j) = self.job(id) else { return };
        {
            let mut st = j.st.lock();
            if st.rec.status == Status::Completed {
                return;
            }
            // Still running (a pause that has not taken effect yet): just keep going; if the
            // connections already closed, the job thread queues it again when it ends.
            let running = j.running.load(Ordering::SeqCst);
            j.set_ctl(Ctl::Run);
            st.rec.status = if running { Status::Downloading } else { Status::Queued };
            st.rec.error = None;
        }
        self.inner.save(&j);
        crate::SIGNAL.bump();
        schedule(&self.inner);
    }

    /// Pause everything that is queued or running.
    pub fn pause_all(&self) {
        let ids: Vec<u64> = self.inner.jobs.lock().iter().map(|j| j.id).collect();
        for id in ids {
            self.pause(id);
        }
    }

    /// Resume everything paused or failed.
    pub fn resume_all(&self) {
        let ids: Vec<u64> = self.list().into_iter().filter(|s| matches!(s.status, Status::Paused | Status::Failed)).map(|s| s.id).collect();
        for id in ids {
            self.resume(id);
        }
    }

    /// Stop and delete the partial data (the entry stays, "Resume" starts over).
    pub fn cancel(&self, id: u64) {
        let Some(j) = self.job(id) else { return };
        if j.running.load(Ordering::SeqCst) {
            j.set_ctl(Ctl::Cancel);
            j.set_phase(Phase::Stopping);
        } else if j.st.lock().rec.status != Status::Completed {
            cancel_cleanup(&j);
            self.inner.save(&j);
        }
        crate::SIGNAL.bump();
    }

    /// Remove from the list (partial data deleted); `with_file`: the finished file goes to the
    /// Recycle Bin too.
    pub fn remove(&self, id: u64, with_file: bool) {
        let j = {
            let mut jobs = self.inner.jobs.lock();
            let Some(i) = jobs.iter().position(|j| j.id == id) else { return };
            jobs.remove(i)
        };
        if j.running.load(Ordering::SeqCst) {
            j.set_ctl(if with_file { Ctl::RemoveWithFile } else { Ctl::Remove });
        } else {
            remove_cleanup(&self.inner, &j, with_file);
        }
        crate::SIGNAL.bump();
        schedule(&self.inner);
    }

    /// Forget finished downloads (their files stay).
    pub fn clear_completed(&self) {
        let dir = self.config().state_dir;
        let removed: Vec<Arc<Job>> = {
            let mut jobs = self.inner.jobs.lock();
            let (done, keep): (Vec<_>, Vec<_>) = jobs.drain(..).partition(|j| {
                let st = j.st.lock();
                st.rec.status == Status::Completed && !st.hashing
            });
            *jobs = keep;
            done
        };
        for j in removed {
            state::delete(&dir, j.id);
        }
        crate::SIGNAL.bump();
    }

    /// "Refresh address": continue the same download from a new (unexpired) address. On
    /// resume only the size has to match.
    pub fn refresh_url(&self, id: u64, url: &str) -> Result<(), String> {
        if !naming::is_http_url(url) {
            return Err("Enter an http:// or https:// address.".into());
        }
        let Some(j) = self.job(id) else { return Err("This download no longer exists.".into()) };
        let running = j.running.load(Ordering::SeqCst);
        {
            let mut st = j.st.lock();
            if st.rec.status == Status::Completed {
                return Err("This download is already complete.".into());
            }
            st.rec.url = naming::normalize_url(url);
            st.rec.refreshed = true;
            st.rec.error = None;
            if !running && st.rec.status == Status::Failed {
                st.rec.status = Status::Queued;
            }
        }
        if running {
            j.set_ctl(Ctl::Requeue);
        }
        self.inner.save(&j);
        crate::SIGNAL.bump();
        schedule(&self.inner);
        Ok(())
    }

    /// Compute the SHA-256 of a finished download (background thread; shown in the list).
    pub fn compute_sha256(&self, id: u64) {
        if let Some(j) = self.job(id) {
            start_hash(&self.inner, &j);
        }
    }

    /// Stop everything for app exit: running downloads are saved as queued (they resume at
    /// the next start when allowed). Waits up to `wait` for the connections to close.
    pub fn shutdown(&self, wait: Duration) {
        self.inner.shutting_down.store(true, Ordering::SeqCst);
        let jobs: Vec<Arc<Job>> = self.inner.jobs.lock().clone();
        for j in &jobs {
            if j.running.load(Ordering::SeqCst) {
                j.set_ctl(Ctl::Shutdown);
            }
        }
        let until = Instant::now() + wait;
        while Instant::now() < until && jobs.iter().any(|j| j.running.load(Ordering::SeqCst)) {
            std::thread::sleep(Duration::from_millis(25));
        }
        for j in &jobs {
            if j.running.load(Ordering::SeqCst) {
                let mut st = j.st.lock();
                st.rec.status = Status::Queued;
            }
            self.inner.save(j);
        }
    }

    /// Start again after [`Engine::shutdown`] (tests).
    pub fn restart_after_shutdown(&self) {
        self.inner.shutting_down.store(false, Ordering::SeqCst);
        schedule(&self.inner);
    }
}

impl Inner {
    pub(crate) fn net(&self) -> Arc<Net> {
        self.net.read().clone()
    }

    pub(crate) fn save(&self, j: &Job) {
        if matches!(j.ctl(), Ctl::Remove | Ctl::RemoveWithFile) {
            return;
        }
        let rec = j.st.lock().rec.clone();
        let dir = self.cfg.read().state_dir.clone();
        if let Err(e) = state::save(&dir, &rec) {
            log::warn!("downloads: cannot save {}: {e}", rec.id);
        }
    }

    /// Is `p` reserved by another download?
    pub(crate) fn path_taken(&self, p: &Path, except: u64) -> bool {
        let jobs: Vec<Arc<Job>> = self.jobs.lock().clone();
        let lp = p.to_string_lossy().to_lowercase();
        jobs.iter().filter(|j| j.id != except).any(|j| j.st.lock().rec.path.as_ref().is_some_and(|q| q.to_string_lossy().to_lowercase() == lp))
    }
}

fn schedule(inner: &Arc<Inner>) {
    if inner.shutting_down.load(Ordering::SeqCst) {
        return;
    }
    let max = inner.cfg.read().max_active.max(1);
    let jobs: Vec<Arc<Job>> = inner.jobs.lock().clone();
    let mut running = jobs.iter().filter(|j| j.running.load(Ordering::SeqCst)).count();
    for j in jobs {
        if running >= max {
            break;
        }
        if j.running.load(Ordering::SeqCst) || j.st.lock().rec.status != Status::Queued {
            continue;
        }
        if j.running.swap(true, Ordering::SeqCst) {
            continue;
        }
        running += 1;
        j.set_ctl(Ctl::Run);
        {
            let mut st = j.st.lock();
            st.rec.status = Status::Downloading;
            st.phase = Phase::Connecting;
            st.samples.clear();
            st.speed = 0.0;
            st.eta = None;
        }
        let inner2 = inner.clone();
        let j2 = j.clone();
        let spawned = std::thread::Builder::new().name(format!("kinora-dl-{}", j.id)).spawn(move || run_job(inner2, j2));
        if spawned.is_err() {
            j.running.store(false, Ordering::SeqCst);
            let mut st = j.st.lock();
            st.rec.status = Status::Failed;
            st.rec.error = Some("Could not start the download.".into());
        }
    }
    crate::SIGNAL.bump();
}

fn cancel_cleanup(j: &Job) {
    let mut st = j.st.lock();
    if st.rec.kind == Kind::Video {
        crate::video::delete_partials(&st.rec);
    } else if let Some(part) = st.rec.part() {
        let _ = std::fs::remove_file(part);
    }
    st.rec.reset_progress();
    st.rec.status = Status::Canceled;
    st.rec.error = None;
}

fn remove_cleanup(inner: &Inner, j: &Job, with_file: bool) {
    let rec = j.st.lock().rec.clone();
    if rec.status != Status::Completed {
        if rec.kind == Kind::Video {
            crate::video::delete_partials(&rec);
        } else if let Some(part) = rec.part() {
            let _ = std::fs::remove_file(part);
        }
    } else if with_file {
        let mut files: Vec<PathBuf> = rec.path.iter().cloned().collect();
        if let Some(v) = &rec.video {
            files.extend(v.files.iter().cloned());
        }
        files.dedup();
        recycle(&files);
    }
    state::delete(&inner.cfg.read().state_dir, rec.id);
}

fn run_job(inner: Arc<Inner>, job: Arc<Job>) {
    let low = inner.cfg.read().low_priority;
    lower_priority(low);
    let kind = job.st.lock().rec.kind;
    let outcome = match kind {
        Kind::File => run_file(&inner, &job),
        Kind::Video => crate::video::run(&inner, &job),
    };
    finish(&inner, &job, outcome);
}

fn finish(inner: &Arc<Inner>, job: &Arc<Job>, outcome: Outcome) {
    let ctl = job.ctl();
    let mut completed = false;
    match ctl {
        Ctl::Remove | Ctl::RemoveWithFile => {
            if matches!(outcome, Outcome::Done) {
                job.st.lock().rec.status = Status::Completed;
            }
            remove_cleanup(inner, job, ctl == Ctl::RemoveWithFile);
        }
        _ => {
            {
                let mut st = job.st.lock();
                st.phase = Phase::Idle;
                st.conns = 0;
                st.speed = 0.0;
                st.eta = None;
                st.busy.clear();
                match outcome {
                    Outcome::Done => {
                        st.rec.status = Status::Completed;
                        st.rec.error = None;
                        completed = true;
                    }
                    Outcome::Failed(m) => {
                        st.rec.status = Status::Failed;
                        st.rec.error = Some(m);
                    }
                    Outcome::Stopped => match ctl {
                        Ctl::Pause => st.rec.status = Status::Paused,
                        Ctl::Shutdown | Ctl::Requeue | Ctl::Run => st.rec.status = Status::Queued,
                        _ => {}
                    },
                }
            }
            if !completed && matches!(ctl, Ctl::Cancel) {
                cancel_cleanup(job);
            }
            if matches!(ctl, Ctl::Requeue) {
                job.set_ctl(Ctl::Run);
            }
            inner.save(job);
        }
    }
    job.running.store(false, Ordering::SeqCst);
    crate::SIGNAL.bump();
    if completed {
        if inner.cfg.read().sha256 && job.st.lock().rec.kind == Kind::File {
            start_hash(inner, job);
        }
        let cb = inner.on_complete.read().clone();
        if let Some(cb) = cb {
            cb(&job.snapshot());
        }
    }
    schedule(inner);
}

fn start_hash(inner: &Arc<Inner>, job: &Arc<Job>) {
    let path = {
        let mut st = job.st.lock();
        if st.hashing || st.rec.status != Status::Completed {
            return;
        }
        let Some(p) = st.rec.path.clone() else { return };
        st.hashing = true;
        p
    };
    crate::SIGNAL.bump();
    let inner = inner.clone();
    let job = job.clone();
    let low = inner.cfg.read().low_priority;
    let _ = std::thread::Builder::new().name("kinora-dl-sha256".into()).spawn(move || {
        lower_priority(low);
        let r = crate::checksum::sha256_file(&path, &|| matches!(job.ctl(), Ctl::Remove | Ctl::RemoveWithFile));
        {
            let mut st = job.st.lock();
            st.hashing = false;
            if let Ok(h) = r {
                st.rec.sha256 = Some(h);
            }
        }
        inner.save(&job);
        crate::SIGNAL.bump();
    });
}

/// Update speed / ETA from the byte counter (called about twice a second).
pub(crate) fn sample(job: &Job) {
    let now = Instant::now();
    let total = job.bytes.load(Ordering::Relaxed);
    let mut st = job.st.lock();
    st.samples.push_back((now, total));
    while st.samples.len() > 2 && now.duration_since(st.samples[0].0) > Duration::from_secs(5) {
        st.samples.pop_front();
    }
    let (t0, b0) = st.samples[0];
    let dt = now.duration_since(t0).as_secs_f64();
    if dt >= 0.4 {
        st.speed = (total - b0) as f64 / dt;
    }
    let left = st.rec.size.map(|s| s.saturating_sub(st.rec.downloaded()));
    st.eta = match left {
        Some(l) if st.speed > 1.0 => Some((l as f64 / st.speed).ceil() as u64),
        _ => None,
    };
    if st.phase == Phase::Connecting && total > 0 {
        st.phase = Phase::Receiving;
    }
}

/// Wait while `stop()` is false; returns false when stopped.
pub(crate) fn sleep_unless(d: Duration, stop: &dyn Fn() -> bool) -> bool {
    let until = Instant::now() + d;
    loop {
        if stop() {
            return false;
        }
        let now = Instant::now();
        if now >= until {
            return true;
        }
        std::thread::sleep((until - now).min(Duration::from_millis(100)));
    }
}

/// Job-level retry wait: 2, 4, 8 … 60 units.
pub(crate) fn retry_wait(cfg: &Config, attempt: u32) -> Duration {
    cfg.backoff * (1u32 << attempt.min(6)).min(60)
}

fn run_file(inner: &Arc<Inner>, job: &Arc<Job>) -> Outcome {
    let mut attempt_no = 0u32;
    let mut restarts = 0u32;
    loop {
        if job.stopping() {
            return Outcome::Stopped;
        }
        job.set_phase(Phase::Connecting);
        let before = job.st.lock().rec.downloaded();
        let r = attempt(inner, job).and_then(|()| finalize(inner, job));
        match r {
            Ok(()) => return Outcome::Done,
            Err(Attempt::Stop) => return Outcome::Stopped,
            Err(Attempt::Fatal(m)) => return Outcome::Failed(m),
            Err(Attempt::Restart) => {
                restarts += 1;
                if restarts > 3 {
                    return Outcome::Failed("The file keeps changing on the server.".into());
                }
                log::info!("downloads: {} changed on the server, starting over", job.id);
                {
                    let mut st = job.st.lock();
                    if let Some(part) = st.rec.part() {
                        let _ = std::fs::remove_file(part);
                    }
                    st.rec.reset_progress();
                }
                inner.save(job);
            }
            Err(Attempt::Retry(m)) => {
                let progressed = job.st.lock().rec.downloaded() > before;
                attempt_no = if progressed { 1 } else { attempt_no + 1 };
                let cfg = inner.cfg.read().clone();
                if attempt_no > cfg.max_retries {
                    return Outcome::Failed(m);
                }
                log::info!("downloads: {} attempt {attempt_no} failed: {m}", job.id);
                {
                    let mut st = job.st.lock();
                    st.rec.error = Some(m);
                    st.conns = 0;
                    st.speed = 0.0;
                }
                inner.save(job);
                let wait = retry_wait(&cfg, attempt_no);
                let until = Instant::now() + wait;
                loop {
                    let left = until.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    job.set_phase(Phase::Retrying { secs: left.as_secs_f64().ceil() as u32, attempt: attempt_no });
                    if !sleep_unless(left.min(Duration::from_millis(500)), &|| job.stopping()) {
                        return Outcome::Stopped;
                    }
                }
            }
        }
    }
}

/// Reserve the final path (name from the server, category folder, " (2)" when taken).
fn ensure_path(inner: &Arc<Inner>, job: &Arc<Job>, info: &Info) -> Result<PathBuf, Attempt> {
    let _g = inner.naming.lock();
    let (url, dir, categorize) = {
        let st = job.st.lock();
        if let Some(p) = &st.rec.path {
            return Ok(p.clone());
        }
        (st.rec.url.clone(), st.rec.dir.clone(), st.rec.categorize)
    };
    let url_for_name = if info.final_url.is_empty() { url } else { info.final_url.clone() };
    let name = naming::sanitize(&naming::choose_name(info.file_name.as_deref(), &url_for_name, info.content_type.as_deref()));
    let dir = match (categorize, naming::category(&name)) {
        (true, Some(c)) => dir.join(c),
        _ => dir,
    };
    std::fs::create_dir_all(&dir).map_err(|e| Attempt::Fatal(format!("Could not create the folder — {e}")))?;
    let path = naming::unique_path(&dir, &name, |p| inner.path_taken(p, job.id));
    {
        let mut st = job.st.lock();
        st.rec.name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(name);
        st.rec.path = Some(path.clone());
    }
    inner.save(job);
    Ok(path)
}

fn attempt(inner: &Arc<Inner>, job: &Arc<Job>) -> Result<(), Attempt> {
    let (url, rec) = {
        let st = job.st.lock();
        (st.rec.url.clone(), st.rec.clone())
    };
    let resume = rec.resumable && rec.size.is_some() && !rec.segments.is_empty() && rec.path.is_some();
    if resume && segment::all_complete(&rec.segments) {
        return Ok(());
    }
    let start = if resume { segment::first_missing(&rec.segments).unwrap_or(0) } else { 0 };
    let net = inner.net();
    let mut resp = net.get(&url, Some((start, None))).map_err(net_attempt)?;
    let mut info = Info::of(&resp);
    if info.status == 416 && start == 0 {
        resp = net.get(&url, None).map_err(net_attempt)?;
        info = Info::of(&resp);
    }
    if info.status != 200 && info.status != 206 {
        return Err(net_attempt(status_error(info.status)));
    }
    if job.stopping() {
        return Err(Attempt::Stop);
    }
    let ranged = info.status == 206 && info.range.is_some_and(|r| r.0 == start && r.2.is_some());
    let cfg = inner.cfg.read().clone();

    if resume {
        let size = rec.size.unwrap_or(0);
        let ok = ranged && info.total() == Some(size) && (rec.refreshed || same_entity(rec.etag.as_deref(), rec.last_modified.as_deref(), &info));
        if !ok {
            return Err(Attempt::Restart);
        }
        let part = rec.part().unwrap_or_default();
        let file = match OpenOptions::new().read(true).write(true).open(&part) {
            Ok(f) if f.metadata().map(|m| m.len()).unwrap_or(0) == size => f,
            _ => return Err(Attempt::Restart),
        };
        {
            let mut st = job.st.lock();
            st.rec.refreshed = false;
            if info.etag.is_some() {
                st.rec.etag = info.etag.clone();
            }
            if info.last_modified.is_some() {
                st.rec.last_modified = info.last_modified.clone();
            }
            st.rec.error = None;
        }
        inner.save(job);
        let body = resp.into_body().into_reader();
        return run_segments(inner, job, file, size, Some((start, body)));
    }

    // Fresh start.
    let path = ensure_path(inner, job, &info)?;
    let part = naming::part_path(&path);
    let total = info.total();
    if let (Some(t), Some(dir)) = (total, path.parent()) {
        if free_space(dir).is_some_and(|f| f < t) {
            return Err(Attempt::Fatal("Not enough free space on the drive.".into()));
        }
    }
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&part).map_err(|e| Attempt::Fatal(format!("Could not create the file — {e}")))?;
    let body = resp.into_body().into_reader();
    if ranged && total.unwrap_or(0) > 0 {
        let size = total.unwrap_or(0);
        make_sparse(&file);
        file.set_len(size).map_err(|e| Attempt::Fatal(format!("Could not create the file — {e}")))?;
        let segs = segment::plan(size, rec.connections.max(1), cfg.min_piece);
        {
            let mut st = job.st.lock();
            st.rec.size = Some(size);
            st.rec.etag = info.etag.clone();
            st.rec.last_modified = info.last_modified.clone();
            st.rec.resumable = true;
            st.rec.segments = segs;
            st.rec.written = 0;
            st.rec.refreshed = false;
            st.rec.error = None;
        }
        inner.save(job);
        run_segments(inner, job, file, size, Some((0, body)))
    } else {
        {
            let mut st = job.st.lock();
            st.rec.size = total;
            st.rec.etag = info.etag.clone();
            st.rec.last_modified = info.last_modified.clone();
            st.rec.resumable = false;
            st.rec.segments.clear();
            st.rec.written = 0;
            st.rec.refreshed = false;
            st.rec.error = None;
        }
        inner.save(job);
        run_single(inner, job, file, body)
    }
}

type Body = ureq::BodyReader<'static>;

/// Why a connection stopped working on its segment.
enum SegFail {
    Retry(String),
    Fatal(String),
    Changed,
}

enum SegEnd {
    Done,
    Stop,
    Fail(SegFail),
}

struct SegCtx {
    inner: Arc<Inner>,
    job: Arc<Job>,
    net: Arc<Net>,
    file: File,
    url: String,
    size: u64,
    min_piece: u64,
    low: bool,
    abort: AtomicBool,
    failure: Mutex<Option<SegFail>>,
    active: AtomicUsize,
}

impl SegCtx {
    fn stopping(&self) -> bool {
        self.job.stopping() || self.abort.load(Ordering::SeqCst)
    }
    fn fail(&self, f: SegFail) {
        let mut cur = self.failure.lock();
        let rank = |f: &SegFail| match f {
            SegFail::Retry(_) => 0,
            SegFail::Changed => 1,
            SegFail::Fatal(_) => 2,
        };
        if !matches!(f, SegFail::Retry(_)) {
            self.abort.store(true, Ordering::SeqCst);
        }
        if cur.as_ref().is_none_or(|c| rank(&f) >= rank(c)) {
            *cur = Some(f);
        }
    }
}

/// Connection retries before a worker gives its segment up.
const SEG_TRIES: u32 = 4;

/// Give a free connection work: a free segment or a split of the busiest one.
fn claim(st: &mut JobState, min_piece: u64) -> Option<usize> {
    st.busy.resize(st.rec.segments.len(), false);
    match segment::next_work(&st.rec.segments, &st.busy, min_piece)? {
        Work::Take(i) => {
            st.busy[i] = true;
            Some(i)
        }
        Work::Split { from, at } => {
            let j = segment::apply_split(&mut st.rec.segments, from, at);
            st.busy.push(true);
            Some(j)
        }
    }
}

fn run_segments(inner: &Arc<Inner>, job: &Arc<Job>, file: File, size: u64, initial: Option<(u64, Body)>) -> Result<(), Attempt> {
    let cfg = inner.cfg.read().clone();
    let ctx = Arc::new(SegCtx {
        inner: inner.clone(),
        job: job.clone(),
        net: inner.net(),
        file,
        url: job.st.lock().rec.url.clone(),
        size,
        min_piece: cfg.min_piece,
        low: cfg.low_priority,
        abort: AtomicBool::new(false),
        failure: Mutex::new(None),
        active: AtomicUsize::new(0),
    });
    let mut starts: Vec<(usize, Option<Body>)> = Vec::new();
    {
        let mut st = job.st.lock();
        let want = st.rec.connections.clamp(1, 16);
        st.busy = vec![false; st.rec.segments.len()];
        if let Some((start, body)) = initial {
            if let Some(i) = st.rec.segments.iter().position(|s| !s.is_complete() && s.pos == start) {
                st.busy[i] = true;
                starts.push((i, Some(body)));
            }
        }
        while starts.len() < want {
            match claim(&mut st, cfg.min_piece) {
                Some(i) => starts.push((i, None)),
                None => break,
            }
        }
        st.phase = Phase::Receiving;
    }
    let mut handles = Vec::new();
    for (i, body) in starts {
        let c = ctx.clone();
        match std::thread::Builder::new().name(format!("kinora-dl-{}-c", job.id)).spawn(move || worker(c, i, body)) {
            Ok(h) => handles.push(h),
            Err(_) => job.st.lock().busy[i] = false,
        }
    }
    monitor(inner, job, &handles, &|| ctx.active.load(Ordering::SeqCst));
    for h in handles {
        let _ = h.join();
    }
    let _ = ctx.file.sync_all();
    let complete = segment::all_complete(&job.st.lock().rec.segments);
    inner.save(job);
    if complete {
        return Ok(());
    }
    if job.stopping() {
        return Err(Attempt::Stop);
    }
    let failure = ctx.failure.lock().take();
    match failure {
        Some(SegFail::Fatal(m)) => Err(Attempt::Fatal(m)),
        Some(SegFail::Changed) => Err(Attempt::Restart),
        Some(SegFail::Retry(m)) => Err(Attempt::Retry(m)),
        None => Err(Attempt::Retry("Connection problem".into())),
    }
}

/// Watch running workers: speed, ETA, connection count, a save every 3 s.
fn monitor(inner: &Arc<Inner>, job: &Job, handles: &[std::thread::JoinHandle<()>], active: &dyn Fn() -> usize) {
    let mut last_save = Instant::now();
    let mut last_bump = Instant::now();
    while handles.iter().any(|h| !h.is_finished()) {
        std::thread::sleep(Duration::from_millis(100));
        if last_bump.elapsed() >= Duration::from_millis(500) {
            sample(job);
            job.st.lock().conns = active();
            crate::SIGNAL.bump();
            last_bump = Instant::now();
        }
        if last_save.elapsed() >= Duration::from_secs(3) {
            inner.save(job);
            last_save = Instant::now();
        }
    }
    sample(job);
}

fn worker(ctx: Arc<SegCtx>, mut idx: usize, mut body: Option<Body>) {
    lower_priority(ctx.low);
    ctx.active.fetch_add(1, Ordering::SeqCst);
    loop {
        let end = download_segment(&ctx, idx, body.take());
        let mut st = ctx.job.st.lock();
        if let Some(b) = st.busy.get_mut(idx) {
            *b = false;
        }
        match end {
            SegEnd::Done => {}
            SegEnd::Stop => break,
            SegEnd::Fail(f) => {
                drop(st);
                ctx.fail(f);
                break;
            }
        }
        if ctx.stopping() {
            break;
        }
        match claim(&mut st, ctx.min_piece) {
            Some(j) => idx = j,
            None => break,
        }
    }
    ctx.active.fetch_sub(1, Ordering::SeqCst);
}

fn download_segment(ctx: &SegCtx, idx: usize, mut body: Option<Body>) -> SegEnd {
    let mut tries = 0u32;
    let chunk = ctx.inner.limiter.chunk();
    let mut buf = vec![0u8; chunk];
    loop {
        if ctx.stopping() {
            return SegEnd::Stop;
        }
        let (pos, end) = {
            let st = ctx.job.st.lock();
            let s = st.rec.segments[idx];
            (s.pos, s.end)
        };
        if pos >= end {
            return SegEnd::Done;
        }
        let mut reader = match body.take() {
            Some(b) => b,
            None => match ctx.net.get(&ctx.url, Some((pos, Some(end - 1)))) {
                Ok(resp) => {
                    let info = Info::of(&resp);
                    match info.status {
                        206 => match info.range {
                            Some((a, _, t)) if a == pos && t.is_none_or(|t| t == ctx.size) => resp.into_body().into_reader(),
                            _ => return SegEnd::Fail(SegFail::Changed),
                        },
                        200 => return SegEnd::Fail(SegFail::Changed),
                        s => match status_error(s) {
                            NetError::Fatal(m) => return SegEnd::Fail(SegFail::Fatal(m)),
                            NetError::Retry(m) => {
                                tries += 1;
                                if tries > SEG_TRIES {
                                    return SegEnd::Fail(SegFail::Retry(m));
                                }
                                let wait = ctx.inner.cfg.read().backoff * tries;
                                if !sleep_unless(wait, &|| ctx.stopping()) {
                                    return SegEnd::Stop;
                                }
                                continue;
                            }
                        },
                    }
                }
                Err(NetError::Fatal(m)) => return SegEnd::Fail(SegFail::Fatal(m)),
                Err(NetError::Retry(m)) => {
                    tries += 1;
                    if tries > SEG_TRIES {
                        return SegEnd::Fail(SegFail::Retry(m));
                    }
                    let wait = ctx.inner.cfg.read().backoff * tries;
                    if !sleep_unless(wait, &|| ctx.stopping()) {
                        return SegEnd::Stop;
                    }
                    continue;
                }
            },
        };
        let err = loop {
            if ctx.stopping() {
                return SegEnd::Stop;
            }
            match reader.read(&mut buf) {
                Ok(0) => break "The server closed the connection early".to_owned(),
                Ok(n) => {
                    ctx.inner.limiter.take(n, &|| ctx.stopping());
                    let (wpos, allowed) = {
                        let st = ctx.job.st.lock();
                        let s = st.rec.segments[idx];
                        (s.pos, (n as u64).min(s.end.saturating_sub(s.pos)) as usize)
                    };
                    if allowed > 0 {
                        if let Err(e) = write_all_at(&ctx.file, &buf[..allowed], wpos) {
                            return SegEnd::Fail(SegFail::Fatal(format!("Could not write the file — {e}")));
                        }
                    }
                    let complete = {
                        let mut st = ctx.job.st.lock();
                        let s = &mut st.rec.segments[idx];
                        s.pos += allowed as u64;
                        s.is_complete()
                    };
                    ctx.job.bytes.fetch_add(allowed as u64, Ordering::Relaxed);
                    tries = 0;
                    if complete {
                        return SegEnd::Done;
                    }
                }
                Err(e) => break format!("Connection problem — {e}"),
            }
        };
        drop(reader);
        tries += 1;
        if tries > SEG_TRIES {
            return SegEnd::Fail(SegFail::Retry(err));
        }
        let wait = ctx.inner.cfg.read().backoff * tries;
        if !sleep_unless(wait, &|| ctx.stopping()) {
            return SegEnd::Stop;
        }
    }
}

/// One connection, written in order (servers without ranges / unknown size).
fn run_single(inner: &Arc<Inner>, job: &Arc<Job>, file: File, body: Body) -> Result<(), Attempt> {
    let result: Arc<Mutex<Option<Result<(), Attempt>>>> = Arc::new(Mutex::new(None));
    let (inner2, job2, result2) = (inner.clone(), job.clone(), result.clone());
    let low = inner.cfg.read().low_priority;
    job.st.lock().conns = 1;
    job.set_phase(Phase::Receiving);
    let h = std::thread::Builder::new()
        .name(format!("kinora-dl-{}-c", job.id))
        .spawn(move || {
            lower_priority(low);
            let r = single_loop(&inner2, &job2, &file, body);
            let _ = file.sync_all();
            *result2.lock() = Some(r);
        })
        .map_err(|e| Attempt::Retry(format!("Could not start the download — {e}")))?;
    monitor(inner, job, std::slice::from_ref(&h), &|| 1);
    let _ = h.join();
    inner.save(job);
    let r = result.lock().take();
    r.unwrap_or(Err(Attempt::Retry("Connection problem".into())))
}

fn single_loop(inner: &Inner, job: &Job, file: &File, mut reader: Body) -> Result<(), Attempt> {
    let mut buf = vec![0u8; inner.limiter.chunk()];
    loop {
        if job.stopping() {
            return Err(Attempt::Stop);
        }
        match reader.read(&mut buf) {
            Ok(0) => {
                let mut st = job.st.lock();
                let written = st.rec.written;
                return match st.rec.size {
                    Some(s) if written < s => Err(Attempt::Retry("The server closed the connection early".into())),
                    _ => {
                        st.rec.size = Some(written);
                        Ok(())
                    }
                };
            }
            Ok(n) => {
                inner.limiter.take(n, &|| job.stopping());
                let pos = job.st.lock().rec.written;
                write_all_at(file, &buf[..n], pos).map_err(|e| Attempt::Fatal(format!("Could not write the file — {e}")))?;
                job.st.lock().rec.written += n as u64;
                job.bytes.fetch_add(n as u64, Ordering::Relaxed);
            }
            Err(e) => return Err(Attempt::Retry(format!("Connection problem — {e}"))),
        }
    }
}

/// Rename `<name>.kpart` to the final name (another " (2)" if the name got taken meanwhile).
fn finalize(inner: &Arc<Inner>, job: &Arc<Job>) -> Result<(), Attempt> {
    job.set_phase(Phase::Finishing);
    let rec = job.st.lock().rec.clone();
    let Some(path) = rec.path.clone() else { return Err(Attempt::Restart) };
    let part = naming::part_path(&path);
    let len = std::fs::metadata(&part).map(|m| m.len()).map_err(|_| Attempt::Restart)?;
    if rec.resumable && Some(len) != rec.size {
        return Err(Attempt::Restart);
    }
    let target = {
        let _g = inner.naming.lock();
        if path.exists() {
            let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
            naming::unique_path(&dir, &rec.name, |p| inner.path_taken(p, job.id))
        } else {
            path.clone()
        }
    };
    let mut err = None;
    for i in 0..10 {
        match std::fs::rename(&part, &target) {
            Ok(()) => {
                err = None;
                break;
            }
            Err(e) => {
                err = Some(e);
                // antivirus scanners briefly lock new files
                std::thread::sleep(Duration::from_millis(100 * (i + 1)));
            }
        }
    }
    if let Some(e) = err {
        return Err(Attempt::Fatal(format!("Could not rename the finished file — {e}")));
    }
    {
        let mut st = job.st.lock();
        st.rec.path = Some(target.clone());
        st.rec.name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        st.rec.finished = Some(unix_now());
        if st.rec.size.is_none() {
            st.rec.size = Some(len);
        }
        if !st.rec.resumable {
            st.rec.written = len;
        }
    }
    Ok(())
}
