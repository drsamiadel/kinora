//! The job queue: one archive job at a time on a background-priority worker thread, questions
//! (overwrite, zip bomb, password) handed to the view and answered from it, finished jobs kept
//! for the view's result list. Also the requests the Explorer menu sends to the view.
//!
//! Every change bumps [`crate::SIGNAL`]; the view re-reads [`snapshot`].

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};
use parking_lot::Mutex;

use crate::create::{self, CreateRequest, Created};
use crate::extract::{self, Ask, Conflict, ConflictChoice, Control, ExtractRequest, Progress, Resolution, Summary};
use crate::safety::BombInfo;
use crate::{format, list, Error, SIGNAL};

/// A job.
#[derive(Clone, Debug)]
pub enum Task {
    /// Extract; `own_folder` = into a new folder named after the archive (decided when it runs,
    /// from the archive's contents), ignoring `dest`.
    Extract {
        /// What and where.
        req: ExtractRequest,
        /// "Extract to <name>\".
        own_folder: bool,
    },
    /// Make an archive.
    Create(CreateRequest),
}

impl Task {
    /// The archive this job reads or writes.
    pub fn archive(&self) -> &std::path::Path {
        match self {
            Task::Extract { req, .. } => &req.archive,
            Task::Create(c) => &c.dest,
        }
    }
    /// File name of [`Task::archive`].
    pub fn archive_name(&self) -> String {
        self.archive().file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }
    /// Is it an extraction?
    pub fn is_extract(&self) -> bool {
        matches!(self, Task::Extract { .. })
    }
    fn forget_password(&mut self) {
        match self {
            Task::Extract { req, .. } => req.password = None,
            Task::Create(c) => c.password = None,
        }
    }
}

/// A question waiting for the user.
#[derive(Clone, Debug, PartialEq)]
pub enum Question {
    /// A file exists.
    Conflict(Conflict),
    /// The archive expands beyond the limits.
    Bomb(BombInfo),
    /// A password (again, when `wrong`).
    Password {
        /// The archive.
        archive: PathBuf,
        /// The last one was wrong.
        wrong: bool,
    },
}

/// The user's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// To [`Question::Conflict`].
    Conflict(ConflictChoice),
    /// To [`Question::Bomb`]: go on?
    Bomb(bool),
    /// To [`Question::Password`]: `None` = give up.
    Password(Option<String>),
}

/// What a finished job produced.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// Extraction result.
    Extracted(Summary),
    /// The new archive.
    Created(Created),
}

/// A finished job.
#[derive(Clone, Debug)]
pub struct Finished {
    /// Job id.
    pub id: u64,
    /// The job (password removed).
    pub task: Task,
    /// Result.
    pub result: Result<Outcome, Error>,
}

/// The running job.
#[derive(Clone, Debug)]
pub struct Running {
    /// Job id.
    pub id: u64,
    /// The job (password removed).
    pub task: Task,
    /// Progress.
    pub progress: Progress,
    /// Waiting for an answer.
    pub question: Option<Question>,
}

/// State for the view.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// The job running now.
    pub running: Option<Running>,
    /// Waiting jobs (id, task without password).
    pub queued: Vec<(u64, Task)>,
    /// Finished jobs, newest last (at most [`KEEP_FINISHED`]).
    pub finished: Vec<Finished>,
}

/// Finished jobs kept for the view.
pub const KEEP_FINISHED: usize = 30;

#[derive(Default)]
struct Shared {
    queue: VecDeque<(u64, Task)>,
    running: Option<(u64, Task, Arc<Control>)>,
    question: Option<Question>,
    finished: Vec<Finished>,
    next_id: u64,
    worker: bool,
}

static SHARED: Mutex<Option<Shared>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut Shared) -> T) -> T {
    let mut g = SHARED.lock();
    f(g.get_or_insert_with(Shared::default))
}

fn channel() -> &'static (Sender<Answer>, Receiver<Answer>) {
    static C: OnceLock<(Sender<Answer>, Receiver<Answer>)> = OnceLock::new();
    C.get_or_init(crossbeam_channel::unbounded)
}

/// Queue a job; returns its id.
pub fn submit(task: Task) -> u64 {
    let start = with(|s| {
        s.next_id += 1;
        let id = s.next_id;
        s.queue.push_back((id, task));
        let start = !s.worker;
        s.worker = true;
        (id, start)
    });
    if start.1 {
        let ok = std::thread::Builder::new().name("kinora-archive".into()).spawn(worker).is_ok();
        if !ok {
            with(|s| s.worker = false);
        }
    }
    SIGNAL.bump();
    start.0
}

/// Current state.
pub fn snapshot() -> Snapshot {
    with(|s| {
        let running = s.running.as_ref().map(|(id, t, c)| {
            let mut t = t.clone();
            t.forget_password();
            Running { id: *id, task: t, progress: c.progress(), question: s.question.clone() }
        });
        let queued = s
            .queue
            .iter()
            .map(|(id, t)| {
                let mut t = t.clone();
                t.forget_password();
                (*id, t)
            })
            .collect();
        Snapshot { running, queued, finished: s.finished.clone() }
    })
}

/// Answer the pending question.
pub fn answer(a: Answer) {
    with(|s| s.question = None);
    let _ = channel().0.send(a);
    SIGNAL.bump();
}

/// Stop job `id` (running or queued).
pub fn cancel(id: u64) {
    with(|s| {
        if let Some((rid, _, c)) = &s.running {
            if *rid == id {
                c.cancel();
            }
        }
        s.queue.retain(|(q, _)| *q != id);
    });
    SIGNAL.bump();
}

/// Forget the finished jobs.
pub fn clear_finished() {
    with(|s| s.finished.clear());
    SIGNAL.bump();
}

/// Is any job running or waiting?
pub fn busy() -> bool {
    with(|s| s.running.is_some() || !s.queue.is_empty())
}

/// Questions go to the view through [`Shared::question`]; the worker blocks on the channel.
struct ViewAsk {
    cancel_of: Arc<Mutex<Option<Arc<Control>>>>,
}

impl ViewAsk {
    fn wait(&self, q: Question) -> Option<Answer> {
        let rx = &channel().1;
        while rx.try_recv().is_ok() {}
        with(|s| s.question = Some(q));
        SIGNAL.bump();
        loop {
            if let Ok(a) = rx.recv_timeout(Duration::from_millis(200)) {
                return Some(a);
            }
            let cancelled = self.cancel_of.lock().as_ref().is_some_and(|c| c.cancelled());
            if cancelled {
                with(|s| s.question = None);
                SIGNAL.bump();
                return None;
            }
        }
    }
}

impl Ask for ViewAsk {
    fn conflict(&self, c: &Conflict) -> ConflictChoice {
        loop {
            match self.wait(Question::Conflict(c.clone())) {
                Some(Answer::Conflict(ch)) => return ch,
                None => return ConflictChoice { resolution: Resolution::Skip, all: true },
                _ => continue,
            }
        }
    }
    fn bomb(&self, b: &BombInfo) -> bool {
        loop {
            match self.wait(Question::Bomb(*b)) {
                Some(Answer::Bomb(ok)) => return ok,
                None => return false,
                _ => continue,
            }
        }
    }
}

fn ask_password(ask: &ViewAsk, archive: &std::path::Path, wrong: bool) -> Option<String> {
    loop {
        match ask.wait(Question::Password { archive: archive.to_path_buf(), wrong }) {
            Some(Answer::Password(p)) => return p.filter(|p| !p.is_empty()),
            None => return None,
            _ => continue,
        }
    }
}

fn worker() {
    crate::low_priority(|| loop {
        let next = with(|s| {
            let n = s.queue.pop_front();
            if n.is_none() {
                s.worker = false;
            }
            n
        });
        let Some((id, task)) = next else { break };
        let slot: Arc<Mutex<Option<Arc<Control>>>> = Arc::new(Mutex::new(None));
        let ask = ViewAsk { cancel_of: slot.clone() };
        let ctrl = Arc::new(Control::new(Box::new(ViewAsk { cancel_of: slot.clone() }), Box::new(|| SIGNAL.bump())));
        *slot.lock() = Some(ctrl.clone());
        with(|s| s.running = Some((id, task.clone(), ctrl.clone())));
        SIGNAL.bump();
        let (task, result) = run(task, &ctrl, &ask);
        let mut task = task;
        task.forget_password();
        with(|s| {
            s.running = None;
            s.question = None;
            s.finished.push(Finished { id, task, result });
            let n = s.finished.len();
            if n > KEEP_FINISHED {
                s.finished.drain(..n - KEEP_FINISHED);
            }
        });
        SIGNAL.bump();
    });
}

fn run(task: Task, ctrl: &Control, ask: &ViewAsk) -> (Task, Result<Outcome, Error>) {
    match task {
        Task::Extract { mut req, own_folder } => {
            if own_folder {
                let l = list::list(&format::first_volume(&req.archive), req.password.as_deref(), req.encoding).ok();
                req.dest = extract::folder_target(&req.archive, l.as_ref());
            }
            let r = loop {
                match extract::extract(&req, ctrl) {
                    Err(e @ (Error::PasswordNeeded | Error::WrongPassword)) => {
                        let wrong = e == Error::WrongPassword || req.password.is_some();
                        match ask_password(ask, &req.archive, wrong) {
                            Some(p) => req.password = Some(p),
                            None => break Err(Error::Cancelled),
                        }
                    }
                    r => break r,
                }
            };
            // An empty "own folder" left by a failed / cancelled job goes away again.
            if r.is_err() && own_folder {
                let _ = std::fs::remove_dir(&req.dest);
            }
            (Task::Extract { req, own_folder }, r.map(Outcome::Extracted))
        }
        Task::Create(c) => {
            let r = create::create(&c, ctrl).map(Outcome::Created);
            (Task::Create(c), r)
        }
    }
}

// ---- Explorer shortcuts --------------------------------------------------------------------------

/// Distinct archives of `paths` (later RAR volumes collapse onto the first one).
fn archives(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    paths.iter().filter(|p| p.is_file()).map(|p| format::first_volume(p)).filter(|p| seen.insert(p.to_string_lossy().to_lowercase())).collect()
}

/// "Extract here": each archive into its own folder's directory.
pub fn extract_here(paths: &[PathBuf]) -> usize {
    let a = archives(paths);
    for p in &a {
        let dest = p.parent().map(PathBuf::from).unwrap_or_default();
        submit(Task::Extract { req: ExtractRequest::all(p.clone(), dest), own_folder: false });
    }
    a.len()
}

/// "Extract to <name>\": each archive into a folder named after it.
pub fn extract_to_folders(paths: &[PathBuf]) -> usize {
    let a = archives(paths);
    for p in &a {
        submit(Task::Extract { req: ExtractRequest::all(p.clone(), PathBuf::new()), own_folder: true });
    }
    a.len()
}

/// "Add to <name>.zip" / ".7z": one archive with every path, next to the first one.
pub fn add_to(paths: Vec<PathBuf>, fmt: create::CreateFormat) -> Option<u64> {
    let paths: Vec<PathBuf> = paths.into_iter().filter(|p| p.exists()).collect();
    if paths.is_empty() {
        return None;
    }
    Some(submit(Task::Create(create::quick_request(paths, fmt))))
}

// ---- requests for the view -----------------------------------------------------------------------

/// Something the view should show.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// Open this archive in the browser.
    Open(PathBuf),
    /// Start a new archive with these paths ("Compress…").
    Compose(Vec<PathBuf>),
}

static REQUESTS: Mutex<Vec<Request>> = Mutex::new(Vec::new());

/// Hand a request to the view (it reads it when it opens or on the next signal).
pub fn request(r: Request) {
    REQUESTS.lock().push(r);
    SIGNAL.bump();
}

/// Take the pending requests.
pub fn take_requests() -> Vec<Request> {
    std::mem::take(&mut *REQUESTS.lock())
}
