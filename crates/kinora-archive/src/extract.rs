//! Extraction: every format through one [`Sink`] that keeps paths inside the target folder,
//! asks before overwriting, writes each file to a temporary name first, counts bytes for
//! progress and the zip-bomb budget, and stops on cancel.

use std::collections::HashSet;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::SystemTime;

use parking_lot::Mutex;

use crate::format::{self, Format};
use crate::list::{self, norm, selected, Listing};
use crate::names::NameEncoding;
use crate::safety::{self, BombInfo, Limits};
use crate::{stream, Error};

/// What to extract and where.
#[derive(Clone, Debug)]
pub struct ExtractRequest {
    /// The archive.
    pub archive: PathBuf,
    /// Target folder (created when missing).
    pub dest: PathBuf,
    /// Password, if any.
    pub password: Option<String>,
    /// Entry paths (files or folders) to extract; empty = everything.
    pub selection: Vec<String>,
    /// Folder of the archive to extract relative to (`""` = the archive root): entries are
    /// written without this prefix (what the browser shows as the current folder).
    pub base: String,
    /// Legacy name encoding (ZIP / tar).
    pub encoding: NameEncoding,
    /// Zip-bomb limits.
    pub limits: Limits,
}

impl ExtractRequest {
    /// Everything in `archive` into `dest`.
    pub fn all(archive: impl Into<PathBuf>, dest: impl Into<PathBuf>) -> ExtractRequest {
        ExtractRequest { archive: archive.into(), dest: dest.into(), password: None, selection: Vec::new(), base: String::new(), encoding: NameEncoding::Auto, limits: Limits::default() }
    }
}

/// An existing file in the way.
#[derive(Clone, Debug, PartialEq)]
pub struct Conflict {
    /// The file on disk.
    pub target: PathBuf,
    /// Its size.
    pub existing_size: u64,
    /// Its date.
    pub existing_modified: Option<SystemTime>,
    /// Size of the archive's file (`None` when unknown).
    pub new_size: Option<u64>,
    /// Date of the archive's file.
    pub new_modified: Option<SystemTime>,
}

/// What to do with an existing file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// Replace it.
    Overwrite,
    /// Keep it, do not extract this one.
    Skip,
    /// Extract under a new name (`name (2).ext`).
    Rename,
}

/// The user's answer to a [`Conflict`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConflictChoice {
    /// What to do.
    pub resolution: Resolution,
    /// Do the same for every later conflict of this job.
    pub all: bool,
}

/// Questions to the user during a job (blocking calls from the worker thread).
pub trait Ask: Send + Sync {
    /// A file exists.
    fn conflict(&self, c: &Conflict) -> ConflictChoice;
    /// The archive expands beyond the limits: go on?
    fn bomb(&self, b: &BombInfo) -> bool;
}

/// Answers without asking: skip existing files, refuse bombs (tests, non-interactive use).
pub struct NoAsk;
impl Ask for NoAsk {
    fn conflict(&self, _: &Conflict) -> ConflictChoice {
        ConflictChoice { resolution: Resolution::Skip, all: true }
    }
    fn bomb(&self, _: &BombInfo) -> bool {
        false
    }
}

/// Progress of a job.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    /// Bytes written (extract) / read (create).
    pub done: u64,
    /// Expected total, when known.
    pub total: Option<u64>,
    /// Files finished.
    pub files: u64,
    /// The entry being processed.
    pub current: String,
}

impl Progress {
    /// 0..=1 when the total is known.
    pub fn fraction(&self) -> Option<f64> {
        self.total.filter(|t| *t > 0).map(|t| (self.done as f64 / t as f64).min(1.0))
    }
}

/// Shared between a job's worker thread and whoever watches it.
pub struct Control {
    cancel: AtomicBool,
    done: AtomicU64,
    progress: Mutex<Progress>,
    ask: Box<dyn Ask>,
    changed: Box<dyn Fn() + Send + Sync>,
    /// Files this job wrote (a retry after a password question overwrites them silently).
    ours: Mutex<HashSet<PathBuf>>,
}

impl Control {
    /// `ask` answers questions; `changed` is called on progress (keep it cheap).
    pub fn new(ask: Box<dyn Ask>, changed: Box<dyn Fn() + Send + Sync>) -> Control {
        Control { cancel: AtomicBool::new(false), done: AtomicU64::new(0), progress: Mutex::new(Progress::default()), ask, changed, ours: Mutex::new(HashSet::new()) }
    }
    /// A control that never asks (skips existing files, refuses bombs).
    pub fn quiet() -> Control {
        Control::new(Box::new(NoAsk), Box::new(|| {}))
    }
    /// Ask the job to stop.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
    /// Was it asked to stop?
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
    /// Current progress.
    pub fn progress(&self) -> Progress {
        let mut p = self.progress.lock().clone();
        p.done = self.done.load(Ordering::Relaxed);
        p
    }
    /// The question interface.
    pub fn ask(&self) -> &dyn Ask {
        &*self.ask
    }
    pub(crate) fn reset(&self, total: Option<u64>) {
        self.done.store(0, Ordering::Relaxed);
        *self.progress.lock() = Progress { total, ..Default::default() };
        (self.changed)();
    }
    pub(crate) fn add(&self, n: u64) {
        self.done.fetch_add(n, Ordering::Relaxed);
        (self.changed)();
    }
    pub(crate) fn set_current(&self, name: &str) {
        self.progress.lock().current = name.to_owned();
        (self.changed)();
    }
    pub(crate) fn file_done(&self) {
        self.progress.lock().files += 1;
    }
    pub(crate) fn check(&self) -> Result<(), Error> {
        if self.cancelled() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// Result of a finished extraction.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    /// Target folder.
    pub dest: PathBuf,
    /// Files written.
    pub files: u64,
    /// Folders created.
    pub dirs: u64,
    /// Bytes written.
    pub bytes: u64,
    /// Existing files kept (user chose Skip).
    pub kept: u64,
    /// Entries not extracted: (entry path, English reason).
    pub skipped: Vec<(String, String)>,
}

const CANCEL_MSG: &str = "kinora: cancelled";
const BOMB_MSG: &str = "kinora: bomb";

fn io_cancel() -> std::io::Error {
    std::io::Error::other(CANCEL_MSG)
}

// ---- the sink ----------------------------------------------------------------------------------

/// Where entries go.
pub(crate) struct Sink<'a> {
    root: PathBuf,
    base: String,
    ctrl: &'a Control,
    all: Option<Resolution>,
    written: u64,
    budget: u64,
    bomb_ok: bool,
    archive_size: u64,
    entries: usize,
    pub(crate) sum: Summary,
}

/// A file about to be written: the final path and the temporary one.
pub(crate) struct Prepared {
    target: PathBuf,
    temp: PathBuf,
    mtime: Option<SystemTime>,
}

fn temp_for(target: &Path) -> PathBuf {
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    target.with_file_name(format!(".{name}.kinora-part"))
}

/// `name (2).ext`, `name (3).ext`, … — the first that does not exist.
pub fn unique_path(p: &Path) -> PathBuf {
    if std::fs::symlink_metadata(p).is_err() {
        return p.to_path_buf();
    }
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (name[..i].to_owned(), name[i..].to_owned()),
        _ => (name.clone(), String::new()),
    };
    for n in 2..100_000 {
        let c = p.with_file_name(format!("{stem} ({n}){ext}"));
        if std::fs::symlink_metadata(&c).is_err() {
            return c;
        }
    }
    p.to_path_buf()
}

impl<'a> Sink<'a> {
    pub(crate) fn new(req: &ExtractRequest, ctrl: &'a Control, archive_size: u64, declared: Option<u64>, entries: usize) -> Result<Sink<'a>, Error> {
        // The target itself may be a link the user chose; links *below* it are never followed.
        std::fs::create_dir_all(&req.dest)?;
        let root = req.dest.clone();
        Ok(Sink {
            root: root.clone(),
            base: norm(&req.base),
            ctrl,
            all: None,
            written: 0,
            budget: req.limits.runtime_budget(declared, archive_size),
            bomb_ok: false,
            archive_size,
            entries,
            sum: Summary { dest: root, ..Default::default() },
        })
    }

    /// The bomb question was already answered "go on" before starting.
    pub(crate) fn approve_bomb(&mut self) {
        self.bomb_ok = true;
    }

    fn skip(&mut self, name: &str, why: &str) {
        self.sum.skipped.push((name.to_owned(), why.to_owned()));
    }

    /// Entry path relative to the request's base folder, made safe.
    fn rel(&mut self, name: &str) -> Option<PathBuf> {
        // `/x`, `\x`, `\\server\x`: refused (normalising would quietly make them relative).
        if name.starts_with(['/', '\\']) {
            self.skip(name, safety::Unsafe::Absolute.text());
            return None;
        }
        let n = norm(name);
        let rel = if self.base.is_empty() {
            n.as_str()
        } else {
            match n.strip_prefix(self.base.as_str()).and_then(|r| r.strip_prefix('/')) {
                Some(r) => r,
                None if n == self.base => return None,
                None => n.as_str(),
            }
        };
        match safety::safe_relative(rel) {
            Ok(p) => Some(p),
            Err(u) => {
                self.skip(name, u.text());
                None
            }
        }
    }

    pub(crate) fn dir(&mut self, name: &str) {
        let Some(rel) = self.rel(name) else { return };
        match safety::make_dir_inside(&self.root, &rel) {
            Ok(_) => self.sum.dirs += 1,
            Err(e) => self.skip(name, &format!("cannot create the folder: {e}")),
        }
    }

    pub(crate) fn link(&mut self, name: &str) {
        self.skip(name, "link (not extracted)");
    }

    pub(crate) fn special(&mut self, name: &str) {
        self.skip(name, "special file (not extracted)");
    }

    /// Check the budget before writing `size` more bytes (formats that write in one call).
    #[cfg_attr(not(feature = "rar"), allow(dead_code))]
    pub(crate) fn reserve(&mut self, size: u64) -> Result<(), Error> {
        if self.bomb_ok || self.written.saturating_add(size) <= self.budget {
            return Ok(());
        }
        let info = BombInfo { expanded: self.written.saturating_add(size), archive: self.archive_size, entries: self.entries, runtime: true };
        if self.ctrl.ask().bomb(&info) {
            self.bomb_ok = true;
            Ok(())
        } else {
            Err(Error::Cancelled)
        }
    }

    /// Resolve the target of a file entry: `None` = not extracted (unsafe name, kept file).
    pub(crate) fn prepare(&mut self, name: &str, size: Option<u64>, mtime: Option<SystemTime>) -> Result<Option<Prepared>, Error> {
        self.ctrl.check()?;
        self.ctrl.set_current(name);
        let Some(rel) = self.rel(name) else { return Ok(None) };
        let parent_rel = rel.parent().map(Path::to_path_buf).unwrap_or_default();
        let parent = match safety::make_dir_inside(&self.root, &parent_rel) {
            Ok(p) => p,
            Err(e) => {
                self.skip(name, &format!("cannot create the folder: {e}"));
                return Ok(None);
            }
        };
        let mut target = parent.join(rel.file_name().unwrap_or_default());
        if let Ok(meta) = std::fs::symlink_metadata(&target) {
            let ours = self.ctrl.ours.lock().contains(&target);
            let res = if ours {
                Resolution::Overwrite
            } else if let Some(r) = self.all {
                r
            } else {
                let c = Conflict {
                    target: target.clone(),
                    existing_size: meta.len(),
                    existing_modified: meta.modified().ok(),
                    new_size: size,
                    new_modified: mtime,
                };
                let choice = self.ctrl.ask().conflict(&c);
                self.ctrl.check()?;
                if choice.all {
                    self.all = Some(choice.resolution);
                }
                choice.resolution
            };
            match res {
                Resolution::Skip => {
                    self.sum.kept += 1;
                    return Ok(None);
                }
                // A folder (or link to one) is never replaced by a file.
                Resolution::Overwrite if meta.is_dir() => target = unique_path(&target),
                Resolution::Overwrite => {}
                Resolution::Rename => target = unique_path(&target),
            }
        }
        let temp = temp_for(&target);
        if std::fs::symlink_metadata(&temp).is_ok() {
            let _ = std::fs::remove_file(&temp);
        }
        Ok(Some(Prepared { target, temp, mtime }))
    }

    /// Move a written temporary file into place.
    pub(crate) fn commit(&mut self, p: Prepared, bytes: u64) -> Result<(), Error> {
        // Never leave a link the archive made (UnRAR writes the file itself).
        if safety::is_link(&p.temp) {
            let _ = std::fs::remove_file(&p.temp);
            self.skip(&p.target.display().to_string(), "link (not extracted)");
            return Ok(());
        }
        if let Some(t) = p.mtime {
            if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&p.temp) {
                let _ = f.set_modified(t);
            }
        }
        // `rename` replaces an existing file (or a link to one: the link, not its target).
        if let Err(e) = std::fs::rename(&p.temp, &p.target) {
            let _ = std::fs::remove_file(&p.temp);
            return Err(Error::Io(format!("{}: {e}", p.target.display())));
        }
        self.ctrl.ours.lock().insert(p.target);
        self.sum.files += 1;
        self.sum.bytes += bytes;
        self.ctrl.file_done();
        Ok(())
    }

    pub(crate) fn abort(&mut self, p: &Prepared) {
        let _ = std::fs::remove_file(&p.temp);
    }

    /// Stream one file entry. Read errors: `Err(WrongPassword)` for encrypted entries,
    /// `Err(Corrupt)` otherwise (callers decide whether to go on).
    pub(crate) fn file(&mut self, name: &str, size: Option<u64>, mtime: Option<SystemTime>, encrypted: bool, data: &mut dyn Read) -> Result<(), Error> {
        let Some(p) = self.prepare(name, size, mtime)? else { return Ok(()) };
        let f = match std::fs::OpenOptions::new().write(true).create_new(true).open(&p.temp) {
            Ok(f) => f,
            Err(e) => {
                self.skip(name, &format!("cannot write: {e}"));
                return Ok(());
            }
        };
        let mut w = BufWriter::with_capacity(256 * 1024, f);
        let ctrl = self.ctrl;
        let res = {
            let written = &mut self.written;
            let budget = &mut self.budget;
            let bomb_ok = &mut self.bomb_ok;
            let (archive, entries) = (self.archive_size, self.entries);
            stream::copy_with(data, &mut w, &mut |n| {
                if ctrl.cancelled() {
                    return Err(io_cancel());
                }
                *written += n;
                ctrl.add(n);
                if !*bomb_ok && *written > *budget {
                    let info = BombInfo { expanded: *written, archive, entries, runtime: true };
                    if ctrl.ask().bomb(&info) {
                        *bomb_ok = true;
                        *budget = u64::MAX;
                    } else {
                        return Err(std::io::Error::other(BOMB_MSG));
                    }
                }
                Ok(())
            })
        };
        let res = res.and_then(|n| w.flush().map(|_| n));
        drop(w);
        match res {
            Ok(n) => self.commit(p, n),
            Err(e) => {
                self.abort(&p);
                let msg = e.to_string();
                if msg == CANCEL_MSG || msg == BOMB_MSG || ctrl.cancelled() {
                    Err(Error::Cancelled)
                } else if encrypted {
                    Err(Error::WrongPassword)
                } else {
                    Err(Error::Corrupt(format!("{name}: {msg}")))
                }
            }
        }
    }
}

// ---- entry points ------------------------------------------------------------------------------

/// Extract as `req` says. Asks before going past the zip-bomb limits (declared sizes) and when
/// files exist; `Err(PasswordNeeded)` before writing anything when selected entries are
/// encrypted and no password was given.
pub fn extract(req: &ExtractRequest, ctrl: &Control) -> Result<Summary, Error> {
    let archive = format::first_volume(&req.archive);
    let fmt = format::detect(&archive).ok_or(Error::NotArchive)?;
    let archive_size = std::fs::metadata(&archive)?.len();
    let pw = req.password.as_deref().filter(|p| !p.is_empty());
    // Header formats: list first (cheap) for the totals, the bomb check and the password.
    let listing: Option<Listing> = match fmt {
        Format::Zip | Format::SevenZ | Format::Rar => Some(list::list(&archive, pw, req.encoding)?),
        _ => None,
    };
    let mut pre_approved = false;
    let (declared, count) = match &listing {
        Some(l) => {
            let chosen: Vec<&list::Entry> = l.entries.iter().filter(|e| selected(&e.path, &req.selection)).collect();
            if pw.is_none() && (l.encrypted_names || chosen.iter().any(|e| e.encrypted && !e.is_dir)) {
                return Err(Error::PasswordNeeded);
            }
            let total: u64 = chosen.iter().map(|e| e.size).sum();
            if req.limits.exceeded(total, archive_size, chosen.len()) {
                let info = BombInfo { expanded: total, archive: archive_size, entries: chosen.len(), runtime: false };
                if !ctrl.ask().bomb(&info) {
                    return Err(Error::Cancelled);
                }
                pre_approved = true;
            }
            if fmt == Format::Zip {
                if let Some(p) = pw {
                    check_zip_password(&archive, l, &req.selection, p)?;
                }
            }
            (Some(total), chosen.len())
        }
        None => (None, 0),
    };
    ctrl.reset(declared);
    let mut sink = Sink::new(req, ctrl, archive_size, declared, count)?;
    if pre_approved {
        sink.approve_bomb();
    }
    let r = match fmt {
        Format::Zip => extract_zip(&archive, req, pw, &mut sink),
        Format::SevenZ => extract_7z(&archive, req, pw, &mut sink),
        #[cfg(feature = "rar")]
        Format::Rar => extract_rar(&archive, req, pw, &mut sink),
        #[cfg(not(feature = "rar"))]
        Format::Rar => Err(Error::Unsupported("RAR (this build has no UnRAR)".into())),
        f if f.is_tar() => extract_tar(&archive, f, req, &mut sink),
        f => extract_single(&archive, f, &mut sink),
    };
    r.map(|_| sink.sum)
}

/// Try the password on the first selected encrypted ZIP entry (AES has a check value: a wrong
/// password is caught before anything is written).
fn check_zip_password(archive: &Path, l: &Listing, sel: &[String], pw: &str) -> Result<(), Error> {
    let Some(i) = l.entries.iter().position(|e| e.encrypted && !e.is_dir && selected(&e.path, sel)) else { return Ok(()) };
    let mut z = list::open_zip(archive)?;
    // `l.entries` skips empty names; find the zip index by name.
    let want = &l.entries[i].path;
    let enc = list::zip_encoding(&z, NameEncoding::Auto);
    let idx = (0..z.len()).find(|&k| z.by_index_data(k).map(|e| norm(&crate::names::decode(e.name_raw(), false, enc)) == *want).unwrap_or(false));
    if let Some(k) = idx {
        let mut f = z.by_index_decrypt(k, pw.as_bytes()).map_err(list::zip_err)?;
        let mut buf = [0u8; 1];
        if f.read(&mut buf).is_err() {
            return Err(Error::WrongPassword);
        }
    }
    Ok(())
}

fn extract_zip(archive: &Path, req: &ExtractRequest, pw: Option<&str>, sink: &mut Sink) -> Result<(), Error> {
    let mut z = list::open_zip(archive)?;
    let legacy = list::zip_encoding(&z, req.encoding);
    for i in 0..z.len() {
        sink.ctrl.check()?;
        let (raw, is_dir, link, encrypted, size, mtime) = {
            let e = z.by_index_data(i).map_err(list::zip_err)?;
            (crate::names::decode(e.name_raw(), false, legacy), e.is_dir(), e.is_symlink(), e.encrypted(), e.size(), list::zip_time(e.last_modified()))
        };
        let name = norm(&raw);
        if name.is_empty() || !selected(&name, &req.selection) {
            continue;
        }
        if is_dir {
            sink.dir(&raw);
            continue;
        }
        if link {
            sink.link(&raw);
            continue;
        }
        let file = if encrypted {
            let Some(p) = pw else { return Err(Error::PasswordNeeded) };
            z.by_index_decrypt(i, p.as_bytes())
        } else {
            z.by_index(i)
        };
        let mut f = match file {
            Ok(f) => f,
            Err(e) => match list::zip_err(e) {
                e @ (Error::WrongPassword | Error::PasswordNeeded) => return Err(e),
                e => {
                    sink.skip(&name, &e.to_string());
                    continue;
                }
            },
        };
        match sink.file(&raw, Some(size), mtime, encrypted, &mut f) {
            Ok(()) => {}
            // A damaged entry: note it, go on with the others.
            Err(Error::Corrupt(m)) => sink.skip(&name, &m),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn extract_7z(archive: &Path, req: &ExtractRequest, pw: Option<&str>, sink: &mut Sink) -> Result<(), Error> {
    use sevenz_rust2::EntryDecision;
    let have = pw.is_some();
    let mut r = sevenz_rust2::ArchiveReader::open(archive, list::sz_password(pw)).map_err(|e| list::sz_err(e, have))?;
    // Decoding is CPU-bound: one thread (background priority) keeps the PC responsive.
    r.set_thread_count(1);
    let mut remaining = r.archive().files.iter().filter(|f| !f.is_anti_item && selected(&norm(&f.name), &req.selection)).count();
    let mut failure: Option<Error> = None;
    let res = r.for_each_entries_with_decision(|entry, data| {
        if remaining == 0 {
            return Ok(EntryDecision::Stop);
        }
        if sink.ctrl.cancelled() {
            failure = Some(Error::Cancelled);
            return Ok(EntryDecision::Stop);
        }
        let raw = entry.name.clone();
        let name = norm(&raw);
        if entry.is_anti_item || name.is_empty() || !selected(&name, &req.selection) {
            return Ok(EntryDecision::Continue);
        }
        remaining -= 1;
        if entry.is_directory {
            sink.dir(&raw);
        } else if list::attr_is_link(entry.windows_attributes, entry.has_windows_attributes) {
            sink.link(&raw);
        } else {
            let mtime = if entry.has_last_modified_date { crate::wintime::from_nt(u64::from(entry.last_modified_date)) } else { None };
            if let Err(e) = sink.file(&raw, Some(entry.size), mtime, have, data) {
                failure = Some(e);
                return Ok(EntryDecision::Stop);
            }
        }
        Ok(EntryDecision::Continue)
    });
    if let Some(e) = failure {
        return Err(e);
    }
    res.map_err(|e| list::sz_err(e, have))
}

#[cfg(feature = "rar")]
fn extract_rar(archive: &Path, req: &ExtractRequest, pw: Option<&str>, sink: &mut Sink) -> Result<(), Error> {
    let have = pw.is_some();
    let arc = match pw {
        Some(p) => unrar::Archive::with_password(archive, p.as_bytes()),
        None => unrar::Archive::new(archive),
    };
    let mut open = arc.open_for_processing().map_err(|e| list::rar_err(e, have))?;
    loop {
        sink.ctrl.check()?;
        let Some(h) = open.read_header().map_err(|e| list::rar_err(e, have))? else { break };
        let e = h.entry();
        let raw = e.filename.to_string_lossy().into_owned();
        let name = norm(&raw);
        let (is_dir, link, size, mtime, encrypted) = (e.is_directory(), list::rar_is_link(e.file_attr), e.unpacked_size, list::rar_time(e.file_time), e.is_encrypted());
        if name.is_empty() || !selected(&name, &req.selection) {
            open = h.skip().map_err(|e| list::rar_err(e, have))?;
            continue;
        }
        if is_dir || link {
            if is_dir {
                sink.dir(&raw);
            } else {
                sink.link(&raw);
            }
            open = h.skip().map_err(|e| list::rar_err(e, have))?;
            continue;
        }
        if encrypted && !have {
            return Err(Error::PasswordNeeded);
        }
        sink.reserve(size)?;
        let Some(p) = sink.prepare(&raw, Some(size), mtime)? else {
            open = h.skip().map_err(|e| list::rar_err(e, have))?;
            continue;
        };
        match h.extract_to(&p.temp) {
            Ok(next) => {
                open = next;
                let n = std::fs::metadata(&p.temp).map(|m| m.len()).unwrap_or(size);
                sink.written += n;
                sink.ctrl.add(n);
                sink.commit(p, n)?;
            }
            Err(err) => {
                sink.abort(&p);
                let e = list::rar_err(err, have);
                return Err(if encrypted && matches!(e, Error::Corrupt(_)) { Error::WrongPassword } else { e });
            }
        }
    }
    Ok(())
}

fn extract_tar(archive: &Path, fmt: Format, req: &ExtractRequest, sink: &mut Sink) -> Result<(), Error> {
    let r = stream::open_stream(archive, fmt.stream().unwrap_or(format::Stream::None))?;
    let mut a = tar::Archive::new(r);
    let entries = a.entries().map_err(|e| Error::Corrupt(e.to_string()))?;
    for e in entries {
        sink.ctrl.check()?;
        let mut e = e.map_err(|e| Error::Corrupt(e.to_string()))?;
        let raw = list::tar_name(&e.path_bytes());
        let name = norm(&raw);
        if name.is_empty() || !selected(&name, &req.selection) {
            continue;
        }
        match list::tar_kind(e.header().entry_type()) {
            Some((true, _)) => sink.dir(&raw),
            Some((false, true)) => sink.link(&raw),
            Some((false, false)) => {
                let size = e.size();
                let mtime = e.header().mtime().ok().filter(|t| *t > 0).map(|t| std::time::UNIX_EPOCH + std::time::Duration::from_secs(t));
                // A broken stream cannot go on: tar errors end the extraction.
                sink.file(&raw, Some(size), mtime, false, &mut e)?;
            }
            None => sink.special(&raw),
        }
    }
    Ok(())
}

fn extract_single(archive: &Path, fmt: Format, sink: &mut Sink) -> Result<(), Error> {
    let name = list::single_name(archive, fmt);
    let mut r = stream::open_stream(archive, fmt.stream().unwrap_or(format::Stream::None))?;
    let size = if fmt == Format::Gz { stream::gzip_isize(archive) } else { None };
    sink.file(&name, size, None, false, &mut r)
}

// ---- Explorer shortcuts ------------------------------------------------------------------------

/// Target folder for "Extract to <name>\": `<folder of the archive>\<base name>`; when every
/// entry already sits in one top folder of that name, the archive's folder itself (no
/// `name\name\…`).
pub fn folder_target(archive: &Path, listing: Option<&Listing>) -> PathBuf {
    let parent = archive.parent().map(Path::to_path_buf).unwrap_or_default();
    let base = format::base_name(archive);
    if let Some(l) = listing {
        let top = |p: &str| p.split('/').next().unwrap_or("").to_owned();
        let tops: HashSet<String> = l.entries.iter().map(|e| top(&e.path).to_lowercase()).collect();
        let single_dir = tops.len() == 1 && l.entries.iter().any(|e| e.path.contains('/') || e.is_dir);
        if single_dir && tops.contains(&base.to_lowercase()) {
            return parent;
        }
    }
    parent.join(base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_names() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("ملف.txt");
        assert_eq!(unique_path(&p), p);
        std::fs::write(&p, "x").unwrap();
        assert_eq!(unique_path(&p), d.path().join("ملف (2).txt"));
        let q = d.path().join("noext");
        std::fs::write(&q, "x").unwrap();
        assert_eq!(unique_path(&q), d.path().join("noext (2)"));
    }
}
