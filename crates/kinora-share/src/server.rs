//! The share server: `std::net` only, one short-lived thread per connection (at most
//! [`MAX_CONNECTIONS`]), bound to **one LAN address** on a random port. Every URL starts with the
//! session token; peers outside the local subnet are refused. It stops by itself
//! [`Options::minutes`] after the start (later while a transfer is still running) or when the
//! owner calls [`Server::stop`] / drops it (the window closed).
//!
//! Routes under `/<token>/`: the page, `f/<i>` (inline / `?dl=1` download, `Range` supported),
//! `all.zip` (streamed), `upload?name=` (POST, raw body, when receiving is on).

use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};

use crate::http::{self, Range};
use crate::net::same_subnet;
use crate::page::{self, PageData, PageFile};
use crate::token;
use crate::zip;

/// Most simultaneous connections (phones open a few for previews + downloads).
pub const MAX_CONNECTIONS: u32 = 24;
/// Extra time granted when the deadline passes during a transfer.
const GRACE: Duration = Duration::from_secs(30);

/// A file offered for download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedFile {
    /// Full path.
    pub path: PathBuf,
    /// Name shown (unique within the share).
    pub name: String,
    /// Size when added.
    pub size: u64,
    /// Modification time (Unix seconds).
    pub mtime: u64,
}

/// A file received from the phone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Received {
    /// Saved as.
    pub path: PathBuf,
    /// Bytes.
    pub size: u64,
}

/// Why the server stopped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StopReason {
    /// Still running.
    #[default]
    Running,
    /// The owner stopped it (window closed / Stop).
    Stopped,
    /// The time ran out.
    Expired,
}

/// Live numbers for the window.
#[derive(Clone, Debug, Default)]
pub struct Status {
    /// Transfers in progress.
    pub active: u32,
    /// Completed downloads (files and zips).
    pub downloads: u32,
    /// Bytes sent.
    pub bytes_sent: u64,
    /// Files received.
    pub received: Vec<Received>,
    /// Devices that opened the page.
    pub peers: Vec<Ipv4Addr>,
    /// Connections refused (not on the local network).
    pub refused: u32,
    /// Seconds until the automatic stop (0 when stopped).
    pub seconds_left: u64,
    /// Stopped and why.
    pub reason: StopReason,
}

/// Start options.
#[derive(Clone, Debug)]
pub struct Options {
    /// Files to offer.
    pub files: Vec<PathBuf>,
    /// Accept uploads from the phone.
    pub upload: bool,
    /// Where uploads go (`Downloads\From phone`).
    pub upload_dir: PathBuf,
    /// Largest upload, bytes.
    pub max_upload: u64,
    /// Minutes until the automatic stop.
    pub minutes: u32,
    /// Address to listen on (a LAN address of this PC).
    pub ip: Ipv4Addr,
    /// Its on-link prefix (peers must be in the same subnet; 0 = any private address).
    pub prefix: u8,
    /// Page language when the phone's is not Arabic / English / Turkish.
    pub lang: String,
    /// PC name shown on the page.
    pub host: String,
}

struct Inner {
    token: String,
    ip: Ipv4Addr,
    prefix: u8,
    files: RwLock<Vec<SharedFile>>,
    upload: AtomicBool,
    upload_dir: PathBuf,
    max_upload: AtomicU64,
    lang: String,
    host: String,
    deadline: Mutex<Instant>,
    stop: AtomicBool,
    reason: Mutex<StopReason>,
    active: AtomicU32,
    conns: AtomicU32,
    downloads: AtomicU32,
    sent: AtomicU64,
    refused: AtomicU32,
    received: Mutex<Vec<Received>>,
    peers: Mutex<Vec<Ipv4Addr>>,
    addr: SocketAddr,
}

/// A running share. Dropping it stops the server.
pub struct Server {
    inner: Arc<Inner>,
    url: String,
    accept: Option<JoinHandle<()>>,
    timer: Option<JoinHandle<()>>,
}

fn mtime(p: &Path) -> u64 {
    std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0)
}

/// Files (directories are skipped) with unique display names.
pub fn shared_files(paths: &[PathBuf], existing: &[SharedFile]) -> Vec<SharedFile> {
    let mut names: Vec<String> = existing.iter().map(|f| f.name.clone()).collect();
    let mut out = Vec::new();
    for p in paths {
        let Ok(md) = std::fs::metadata(p) else { continue };
        if !md.is_file() || existing.iter().chain(out.iter()).any(|f: &SharedFile| f.path == *p) {
            continue;
        }
        let base = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        names.push(base);
        let unique = zip::unique_names(&names);
        let name = unique.last().cloned().unwrap_or_default();
        *names.last_mut().unwrap() = name.clone();
        out.push(SharedFile { path: p.clone(), name, size: md.len(), mtime: mtime(p) });
    }
    out
}

fn background_thread() {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
        // SAFETY: affects only the calling thread.
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
        }
    }
}

impl Server {
    /// Bind and start serving.
    pub fn start(o: Options) -> Result<Server, String> {
        let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(o.ip), 0)).map_err(|e| format!("Could not start the server: {e}"))?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let token = token::new_token();
        let url = token::url(o.ip, addr.port(), &token);
        let files = shared_files(&o.files, &[]);
        let inner = Arc::new(Inner {
            token,
            ip: o.ip,
            prefix: o.prefix,
            files: RwLock::new(files),
            upload: AtomicBool::new(o.upload),
            upload_dir: o.upload_dir,
            max_upload: AtomicU64::new(o.max_upload),
            lang: o.lang,
            host: o.host,
            deadline: Mutex::new(Instant::now() + Duration::from_secs(o.minutes.max(1) as u64 * 60)),
            stop: AtomicBool::new(false),
            reason: Mutex::new(StopReason::Running),
            active: AtomicU32::new(0),
            conns: AtomicU32::new(0),
            downloads: AtomicU32::new(0),
            sent: AtomicU64::new(0),
            refused: AtomicU32::new(0),
            received: Mutex::new(Vec::new()),
            peers: Mutex::new(Vec::new()),
            addr,
        });
        let i2 = inner.clone();
        let accept = std::thread::Builder::new()
            .name("kinora-share-accept".into())
            .spawn(move || {
                background_thread();
                accept_loop(listener, i2)
            })
            .map_err(|e| e.to_string())?;
        let i3 = inner.clone();
        let timer = std::thread::Builder::new()
            .name("kinora-share-timer".into())
            .spawn(move || timer_loop(i3))
            .map_err(|e| e.to_string())?;
        log::info!("share: serving on {}:{}", o.ip, addr.port());
        Ok(Server { inner, url, accept: Some(accept), timer: Some(timer) })
    }

    /// The address to open on the phone.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Port in use.
    pub fn port(&self) -> u16 {
        self.inner.addr.port()
    }

    /// Files offered.
    pub fn files(&self) -> Vec<SharedFile> {
        self.inner.files.read().clone()
    }

    /// Offer more files (returns how many were new).
    pub fn add_files(&self, paths: &[PathBuf]) -> usize {
        let mut f = self.inner.files.write();
        let new = shared_files(paths, &f);
        let n = new.len();
        f.extend(new);
        n
    }

    /// Stop offering one file.
    pub fn remove_file(&self, path: &Path) {
        self.inner.files.write().retain(|f| f.path != path);
    }

    /// Accept uploads?
    pub fn set_upload(&self, on: bool) {
        self.inner.upload.store(on, Ordering::SeqCst);
    }

    /// Are uploads accepted?
    pub fn upload(&self) -> bool {
        self.inner.upload.load(Ordering::SeqCst)
    }

    /// Where uploads go.
    pub fn upload_dir(&self) -> &Path {
        &self.inner.upload_dir
    }

    /// Give the session `minutes` more from now.
    pub fn extend(&self, minutes: u32) {
        let mut d = self.inner.deadline.lock();
        let base = (*d).max(Instant::now());
        *d = base + Duration::from_secs(minutes as u64 * 60);
    }

    /// Live numbers.
    pub fn status(&self) -> Status {
        let i = &self.inner;
        let stopped = i.stop.load(Ordering::SeqCst);
        Status {
            active: i.active.load(Ordering::SeqCst),
            downloads: i.downloads.load(Ordering::SeqCst),
            bytes_sent: i.sent.load(Ordering::SeqCst),
            received: i.received.lock().clone(),
            peers: i.peers.lock().clone(),
            refused: i.refused.load(Ordering::SeqCst),
            seconds_left: if stopped { 0 } else { i.deadline.lock().saturating_duration_since(Instant::now()).as_secs() },
            reason: *i.reason.lock(),
        }
    }

    /// Has it stopped (by itself or by [`Server::stop`])?
    pub fn is_stopped(&self) -> bool {
        self.inner.stop.load(Ordering::SeqCst)
    }

    /// Stop now (idempotent). Running transfers end when their connection closes.
    pub fn stop(&self) {
        stop(&self.inner, StopReason::Stopped);
        if let Some(t) = &self.timer {
            t.thread().unpark();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
        // Threads are not joined: the accept loop ends on the wake-up connection, the timer on
        // unpark; never block the UI thread on them.
        if let Some(t) = self.timer.take() {
            t.thread().unpark();
        }
        self.accept.take();
    }
}

fn stop(inner: &Inner, reason: StopReason) {
    if inner.stop.swap(true, Ordering::SeqCst) {
        return;
    }
    *inner.reason.lock() = reason;
    // Wake the blocking accept.
    let _ = TcpStream::connect_timeout(&inner.addr, Duration::from_millis(500));
    log::info!("share: stopped ({reason:?})");
}

fn timer_loop(inner: Arc<Inner>) {
    loop {
        if inner.stop.load(Ordering::SeqCst) {
            return;
        }
        let now = Instant::now();
        let due = *inner.deadline.lock();
        if now >= due {
            if inner.active.load(Ordering::SeqCst) > 0 {
                *inner.deadline.lock() = now + GRACE;
                continue;
            }
            stop(&inner, StopReason::Expired);
            return;
        }
        std::thread::park_timeout(due - now);
    }
}

fn accept_loop(listener: TcpListener, inner: Arc<Inner>) {
    for conn in listener.incoming() {
        if inner.stop.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = conn else { continue };
        let peer = match stream.peer_addr() {
            Ok(SocketAddr::V4(a)) => *a.ip(),
            _ => {
                let _ = stream.shutdown(Shutdown::Both);
                continue;
            }
        };
        if !peer_allowed(peer, inner.ip, inner.prefix) {
            inner.refused.fetch_add(1, Ordering::SeqCst);
            let _ = stream.shutdown(Shutdown::Both);
            continue;
        }
        if inner.conns.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
            let mut s = stream;
            let _ = s.write_all(http::response_head(503, &[("Retry-After", "2".into()), ("Content-Length", "0".into())]).as_bytes());
            continue;
        }
        inner.conns.fetch_add(1, Ordering::SeqCst);
        let i2 = inner.clone();
        let spawned = std::thread::Builder::new().name("kinora-share-conn".into()).stack_size(256 * 1024).spawn(move || {
            background_thread();
            let _ = handle(&i2, stream, peer);
            i2.conns.fetch_sub(1, Ordering::SeqCst);
        });
        if spawned.is_err() {
            inner.conns.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Fetch `<url>ping` from this PC (the share's own LAN address, as the phone would): proves the
/// server is listening on that address. It does not prove the firewall lets a phone in — Windows
/// does not filter a PC's connections to itself. `Err` with an English message.
pub fn self_test(url: &str) -> Result<(), String> {
    let rest = url.strip_prefix("http://").ok_or("Bad address")?;
    let (host, path) = rest.split_once('/').ok_or("Bad address")?;
    let addr: SocketAddr = host.parse().map_err(|_| "Bad address".to_owned())?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).map_err(|e| format!("Kinora could not reach its own address: {e}"))?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(3)));
    write!(s, "GET /{path}ping HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").map_err(|e| e.to_string())?;
    let mut head = [0u8; 16];
    let mut n = 0;
    while n < head.len() {
        match s.read(&mut head[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) => return Err(e.to_string()),
        }
    }
    if head[..n].starts_with(b"HTTP/1.1 200") {
        Ok(())
    } else {
        Err("The share server did not answer.".into())
    }
}

/// Only devices on the same local subnet (and this PC itself, for testing) may connect.
pub fn peer_allowed(peer: Ipv4Addr, ip: Ipv4Addr, prefix: u8) -> bool {
    peer.is_loopback() || peer == ip || same_subnet(peer, ip, prefix)
}

/// RAII counter for transfers in progress.
struct Busy<'a>(&'a AtomicU32);
impl<'a> Busy<'a> {
    fn new(a: &'a AtomicU32) -> Busy<'a> {
        a.fetch_add(1, Ordering::SeqCst);
        Busy(a)
    }
}
impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn simple(w: &mut impl Write, code: u16, body: &str, ctype: &str) -> io::Result<()> {
    let head = http::response_head(code, &[("Content-Type", ctype.into()), ("Content-Length", body.len().to_string())]);
    w.write_all(head.as_bytes())?;
    w.write_all(body.as_bytes())?;
    w.flush()
}

fn handle(inner: &Inner, mut stream: TcpStream, peer: Ipv4Addr) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(60)))?;
    let _ = stream.set_nodelay(true);
    // Read the head.
    let mut buf = vec![0u8; 4096];
    let mut have = 0;
    let end = loop {
        if have == buf.len() {
            if buf.len() >= http::MAX_HEAD {
                return simple(&mut stream, 400, "Bad request", "text/plain");
            }
            buf.resize((buf.len() * 2).min(http::MAX_HEAD), 0);
        }
        let n = stream.read(&mut buf[have..])?;
        if n == 0 {
            return Ok(());
        }
        have += n;
        if let Some(e) = http::head_end(&buf[..have]) {
            break e;
        }
    };
    let Some(req) = http::parse_head(&buf[..end]) else { return simple(&mut stream, 400, "Bad request", "text/plain") };
    let early = buf[end..have].to_vec();
    if inner.stop.load(Ordering::SeqCst) {
        return simple(&mut stream, 404, "This link has expired.", "text/plain; charset=utf-8");
    }
    // Token first.
    let Some(first) = req.segments.first() else { return simple(&mut stream, 404, "Not found", "text/plain") };
    if !token::same(first, &inner.token) {
        return simple(&mut stream, 404, "Not found", "text/plain");
    }
    let rest: Vec<&str> = req.segments[1..].iter().map(String::as_str).collect();
    let head_only = req.method == "HEAD";
    match (req.method.as_str(), rest.as_slice()) {
        // The app's own reachability test ([`self_test`]): no page, no statistics.
        ("GET" | "HEAD", ["ping"]) => simple(&mut stream, 200, "ok", "text/plain"),
        ("GET" | "HEAD", []) => {
            if !req.path.ends_with('/') {
                let head = http::response_head(301, &[("Location", format!("/{}/", inner.token)), ("Content-Length", "0".into())]);
                return stream.write_all(head.as_bytes());
            }
            {
                let mut p = inner.peers.lock();
                if !p.contains(&peer) {
                    p.push(peer);
                }
            }
            let html = page_html(inner, req.header("accept-language"));
            let head = http::response_head(
                200,
                &[
                    ("Content-Type", "text/html; charset=utf-8".into()),
                    ("Content-Length", html.len().to_string()),
                    ("Content-Security-Policy", "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'".into()),
                ],
            );
            stream.write_all(head.as_bytes())?;
            if !head_only {
                stream.write_all(html.as_bytes())?;
            }
            Ok(())
        }
        ("GET" | "HEAD", ["f", idx]) => {
            let file = idx.parse::<usize>().ok().and_then(|i| inner.files.read().get(i).cloned());
            match file {
                Some(f) => send_file(inner, &mut stream, &f, req.header("range"), req.query.get("dl").is_some_and(|v| v == "1"), head_only),
                None => simple(&mut stream, 404, "Not found", "text/plain"),
            }
        }
        ("GET" | "HEAD", ["all.zip"]) => send_zip(inner, &mut stream, head_only),
        ("POST", ["upload"]) => {
            let name = req.query.get("name").cloned().unwrap_or_default();
            receive(inner, &mut stream, &req, &name, early)
        }
        (_, ["upload"]) | (_, ["f", _]) | (_, ["all.zip"]) | (_, []) => simple(&mut stream, 405, "Method not allowed", "text/plain"),
        _ => simple(&mut stream, 404, "Not found", "text/plain"),
    }
}

fn page_html(inner: &Inner, accept_lang: Option<&str>) -> String {
    let files = inner.files.read().clone();
    let zip_size = (files.len() > 1).then(|| zip_plan(&files).total());
    let d = PageData {
        host: inner.host.clone(),
        files: files.iter().map(|f| PageFile { name: f.name.clone(), size: f.size }).collect(),
        zip_size,
        upload: inner.upload.load(Ordering::SeqCst),
        max_upload: inner.max_upload.load(Ordering::SeqCst),
        seconds_left: inner.deadline.lock().saturating_duration_since(Instant::now()).as_secs(),
        lang: page::pick_lang(accept_lang, &inner.lang),
    };
    page::render(&d)
}

fn zip_plan(files: &[SharedFile]) -> zip::Plan {
    let entries: Vec<zip::Entry> = files.iter().map(|f| zip::Entry { name: f.name.clone(), size: f.size, mtime: f.mtime }).collect();
    zip::Plan::new(&entries)
}

/// Copy `n` bytes from `src` to `w`, counting them as sent.
fn pump(inner: &Inner, src: &mut impl Read, w: &mut impl Write, mut n: u64) -> io::Result<()> {
    let mut buf = vec![0u8; 256 * 1024];
    while n > 0 {
        let want = n.min(buf.len() as u64) as usize;
        let got = src.read(&mut buf[..want])?;
        if got == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "file shrank"));
        }
        w.write_all(&buf[..got])?;
        inner.sent.fetch_add(got as u64, Ordering::Relaxed);
        n -= got as u64;
    }
    Ok(())
}

fn send_file(inner: &Inner, stream: &mut TcpStream, f: &SharedFile, range: Option<&str>, download: bool, head_only: bool) -> io::Result<()> {
    let Ok(mut file) = std::fs::File::open(&f.path) else { return simple(stream, 404, "The file is no longer there.", "text/plain; charset=utf-8") };
    let len = file.metadata().map(|m| m.len()).unwrap_or(f.size);
    let ctype = http::content_type(&f.name);
    let disp = http::disposition(&f.name, download);
    let (code, start, count, cr) = match http::parse_range(range, len) {
        Range::Full => (200, 0, len, None),
        Range::Part { start, end } => (206, start, end - start + 1, Some(format!("bytes {start}-{end}/{len}"))),
        Range::Unsatisfiable => {
            let head = http::response_head(416, &[("Content-Range", format!("bytes */{len}")), ("Content-Length", "0".into())]);
            return stream.write_all(head.as_bytes());
        }
    };
    let mut hdrs = vec![("Content-Type", ctype.to_owned()), ("Content-Length", count.to_string()), ("Accept-Ranges", "bytes".into()), ("Content-Disposition", disp)];
    if let Some(cr) = cr {
        hdrs.push(("Content-Range", cr));
    }
    stream.write_all(http::response_head(code, &hdrs).as_bytes())?;
    if head_only || count == 0 {
        return Ok(());
    }
    let _busy = Busy::new(&inner.active);
    file.seek(SeekFrom::Start(start))?;
    let mut w = BufWriter::with_capacity(256 * 1024, &mut *stream);
    pump(inner, &mut file, &mut w, count)?;
    w.flush()?;
    if download && start + count == len {
        inner.downloads.fetch_add(1, Ordering::SeqCst);
    }
    Ok(())
}

fn send_zip(inner: &Inner, stream: &mut TcpStream, head_only: bool) -> io::Result<()> {
    let files = inner.files.read().clone();
    if files.is_empty() {
        return simple(stream, 404, "Nothing to download.", "text/plain; charset=utf-8");
    }
    let plan = zip_plan(&files);
    let name = format!("Kinora {}.zip", inner.host);
    let hdrs = [("Content-Type", "application/zip".to_owned()), ("Content-Length", plan.total().to_string()), ("Content-Disposition", http::disposition(&name, true))];
    stream.write_all(http::response_head(200, &hdrs).as_bytes())?;
    if head_only {
        return Ok(());
    }
    let _busy = Busy::new(&inner.active);
    let counted = CountingWriter { w: BufWriter::with_capacity(256 * 1024, &mut *stream), inner };
    let mut counted = counted;
    plan.write(&mut counted, |i| Ok(Box::new(std::fs::File::open(&files[i].path)?) as Box<dyn Read>))?;
    counted.flush()?;
    inner.downloads.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

struct CountingWriter<'a, W: Write> {
    w: W,
    inner: &'a Inner,
}

impl<W: Write> Write for CountingWriter<'_, W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = self.w.write(b)?;
        self.inner.sent.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }
}

/// Where an upload is written: `dir\name`, `dir\name (2)`, … (never overwrites).
pub fn upload_target(dir: &Path, name: &str) -> PathBuf {
    let safe = http::safe_file_name(name);
    let first = dir.join(&safe);
    if !first.exists() && !part_path(&first).exists() {
        return first;
    }
    let (stem, ext) = match safe.rsplit_once('.') {
        Some((a, b)) if !a.is_empty() => (a.to_owned(), format!(".{b}")),
        _ => (safe.clone(), String::new()),
    };
    (2..10_000).map(|i| dir.join(format!("{stem} ({i}){ext}"))).find(|p| !p.exists() && !part_path(p).exists()).unwrap_or(first)
}

fn part_path(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

/// Read and drop a small request body so closing the socket does not reset the connection
/// before the client has read the error reply.
fn drain(stream: &mut TcpStream, already: usize, len: Option<u64>) {
    let Some(len) = len else { return };
    if len > 1024 * 1024 {
        return;
    }
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut left = len.saturating_sub(already as u64);
    let mut buf = [0u8; 16 * 1024];
    while left > 0 {
        let want = left.min(buf.len() as u64) as usize;
        match stream.read(&mut buf[..want]) {
            Ok(0) | Err(_) => break,
            Ok(n) => left -= n as u64,
        }
    }
}

fn receive(inner: &Inner, stream: &mut TcpStream, req: &http::Request, name: &str, early: Vec<u8>) -> io::Result<()> {
    if !inner.upload.load(Ordering::SeqCst) {
        drain(stream, early.len(), req.content_length());
        return simple(stream, 403, "Receiving files is off on the PC.", "text/plain; charset=utf-8");
    }
    let Some(len) = req.content_length() else { return simple(stream, 411, "Length required", "text/plain") };
    if len > inner.max_upload.load(Ordering::SeqCst) {
        return simple(stream, 413, "The file is too large.", "text/plain; charset=utf-8");
    }
    if std::fs::create_dir_all(&inner.upload_dir).is_err() {
        return simple(stream, 503, "Could not create the folder on the PC.", "text/plain; charset=utf-8");
    }
    let _busy = Busy::new(&inner.active);
    let target = upload_target(&inner.upload_dir, name);
    let part = part_path(&target);
    let result = (|| -> io::Result<u64> {
        let mut out = io::BufWriter::with_capacity(256 * 1024, std::fs::File::create(&part)?);
        let mut left = len;
        let first = early.len().min(left as usize);
        out.write_all(&early[..first])?;
        left -= first as u64;
        let mut buf = vec![0u8; 256 * 1024];
        stream.set_read_timeout(Some(Duration::from_secs(60)))?;
        while left > 0 {
            if inner.stop.load(Ordering::SeqCst) {
                return Err(io::Error::other("stopped"));
            }
            let want = left.min(buf.len() as u64) as usize;
            let n = stream.read(&mut buf[..want])?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "upload cut"));
            }
            out.write_all(&buf[..n])?;
            left -= n as u64;
        }
        out.flush()?;
        drop(out);
        std::fs::rename(&part, &target)?;
        Ok(len)
    })();
    match result {
        Ok(size) => {
            inner.received.lock().push(Received { path: target.clone(), size });
            let body = serde_json::json!({ "ok": true, "name": target.file_name().map(|n| n.to_string_lossy().into_owned()) }).to_string();
            simple(stream, 201, &body, "application/json")
        }
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            let _ = simple(stream, 400, "Upload failed", "text/plain");
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kinora-share-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn get(port: u16, path: &str, extra: &str) -> (String, Vec<u8>) {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(s, "GET {path} HTTP/1.1\r\nHost: x\r\n{extra}\r\n").unwrap();
        let mut v = Vec::new();
        s.read_to_end(&mut v).unwrap();
        let end = http::head_end(&v).unwrap();
        (String::from_utf8_lossy(&v[..end]).into_owned(), v[end..].to_vec())
    }

    fn server(dir: &Path, files: Vec<PathBuf>, upload: bool) -> Server {
        Server::start(Options {
            files,
            upload,
            upload_dir: dir.join("From phone"),
            max_upload: 1000,
            minutes: 10,
            ip: Ipv4Addr::LOCALHOST,
            prefix: 8,
            lang: "en".into(),
            host: "TESTPC".into(),
        })
        .unwrap()
    }

    #[test]
    fn serves_page_files_ranges_and_zip() {
        let dir = tmp("serve");
        let a = dir.join("a.txt");
        std::fs::write(&a, b"0123456789").unwrap();
        let b = dir.join("صورة.png");
        std::fs::write(&b, vec![7u8; 300]).unwrap();
        let s = server(&dir, vec![a.clone(), b.clone(), dir.clone()], false);
        assert_eq!(s.files().len(), 2, "folders skipped");
        let tok = s.url().trim_end_matches('/').rsplit('/').next().unwrap().to_owned();
        let port = s.port();

        let (h, body) = get(port, &format!("/{tok}/"), "Accept-Language: ar\r\n");
        assert!(h.starts_with("HTTP/1.1 200"), "{h}");
        let html = String::from_utf8(body).unwrap();
        assert!(html.contains("\"lang\":\"ar\"") && html.contains("صورة.png"));
        assert!(get(port, &format!("/{tok}"), "").0.starts_with("HTTP/1.1 301"));
        assert!(get(port, "/WRONGTOKENWRONGTOKEN12/", "").0.starts_with("HTTP/1.1 404"));
        assert!(get(port, "/", "").0.starts_with("HTTP/1.1 404"));

        let (h, body) = get(port, &format!("/{tok}/f/0?dl=1"), "");
        assert!(h.starts_with("HTTP/1.1 200") && h.contains("attachment"));
        assert_eq!(body, b"0123456789");
        let (h, body) = get(port, &format!("/{tok}/f/0"), "Range: bytes=2-4\r\n");
        assert!(h.starts_with("HTTP/1.1 206") && h.contains("Content-Range: bytes 2-4/10"), "{h}");
        assert_eq!(body, b"234");
        let (h, _) = get(port, &format!("/{tok}/f/0"), "Range: bytes=50-\r\n");
        assert!(h.starts_with("HTTP/1.1 416"));
        assert!(get(port, &format!("/{tok}/f/9"), "").0.starts_with("HTTP/1.1 404"));

        let (h, z) = get(port, &format!("/{tok}/all.zip"), "");
        assert!(h.starts_with("HTTP/1.1 200"));
        let len: usize = h.lines().find_map(|l| l.strip_prefix("Content-Length: ")).unwrap().trim().parse().unwrap();
        assert_eq!(z.len(), len);
        assert_eq!(&z[..4], &[0x50, 0x4b, 0x03, 0x04]);

        let st = s.status();
        assert_eq!(st.downloads, 2);
        assert!(st.bytes_sent >= 10 + 3 + z.len() as u64);
        assert_eq!(st.peers, vec![Ipv4Addr::LOCALHOST]);
        assert!(st.seconds_left > 500);

        // Upload is off.
        let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(c, "POST /{tok}/upload?name=x.txt HTTP/1.1\r\nContent-Length: 3\r\n\r\nabc").unwrap();
        let mut v = String::new();
        c.read_to_string(&mut v).unwrap();
        assert!(v.starts_with("HTTP/1.1 403"));

        s.stop();
        assert!(s.is_stopped());
        assert_eq!(s.status().reason, StopReason::Stopped);
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn receives_uploads_with_limit() {
        let dir = tmp("upload");
        let s = server(&dir, vec![], true);
        let tok = s.url().trim_end_matches('/').rsplit('/').next().unwrap().to_owned();
        let post = |name: &str, body: &[u8], len: usize| {
            let mut c = TcpStream::connect(("127.0.0.1", s.port())).unwrap();
            write!(c, "POST /{tok}/upload?name={} HTTP/1.1\r\nContent-Length: {len}\r\n\r\n", http::percent_encode(name)).unwrap();
            let _ = c.write_all(body);
            let mut v = String::new();
            let _ = c.read_to_string(&mut v);
            v
        };
        assert!(post("..\\evil.txt", b"hello", 5).starts_with("HTTP/1.1 201"));
        assert!(post("..\\evil.txt", b"again", 5).starts_with("HTTP/1.1 201"));
        assert!(post("big.bin", b"", 5000).starts_with("HTTP/1.1 413"));
        let up = dir.join("From phone");
        assert_eq!(std::fs::read(up.join("evil.txt")).unwrap(), b"hello");
        assert_eq!(std::fs::read(up.join("evil (2).txt")).unwrap(), b"again");
        assert!(!dir.join("evil.txt").exists());
        assert_eq!(s.status().received.len(), 2);
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn self_test_pings_without_counting_a_peer() {
        let dir = tmp("selftest");
        let s = server(&dir, vec![], false);
        assert_eq!(self_test(s.url()), Ok(()));
        let tok = s.url().trim_end_matches('/').rsplit('/').next().unwrap().to_owned();
        assert!(get(s.port(), &format!("/{tok}/ping"), "").0.starts_with("HTTP/1.1 200"));
        assert!(s.status().peers.is_empty(), "the PC's own test is not a phone");
        // wrong token / bad url
        assert!(get(s.port(), "/WRONGTOKENWRONGTOKEN12/ping", "").0.starts_with("HTTP/1.1 404"));
        assert!(self_test("ftp://x").is_err());
        s.stop();
        assert!(self_test(s.url()).is_err(), "stopped server does not answer 200");
    }

    #[test]
    fn expiry_and_peers() {
        let dir = tmp("expiry");
        let s = server(&dir, vec![], false);
        *s.inner.deadline.lock() = Instant::now();
        if let Some(t) = &s.timer {
            t.thread().unpark();
        }
        for _ in 0..50 {
            if s.is_stopped() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(s.status().reason, StopReason::Expired);
        assert!(peer_allowed(Ipv4Addr::new(192, 168, 1, 9), Ipv4Addr::new(192, 168, 1, 2), 24));
        assert!(!peer_allowed(Ipv4Addr::new(8, 8, 8, 8), Ipv4Addr::new(192, 168, 1, 2), 24));
        assert!(peer_allowed(Ipv4Addr::LOCALHOST, Ipv4Addr::new(192, 168, 1, 2), 24));
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn upload_names_never_overwrite() {
        let dir = tmp("names");
        assert_eq!(upload_target(&dir, "a.jpg"), dir.join("a.jpg"));
        std::fs::write(dir.join("a.jpg"), b"x").unwrap();
        assert_eq!(upload_target(&dir, "a.jpg"), dir.join("a (2).jpg"));
        assert_eq!(upload_target(&dir, "../../a.jpg"), dir.join("a (2).jpg"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
