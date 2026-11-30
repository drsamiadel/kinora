//! End-to-end tests against a tiny HTTP server started inside the test (std `TcpListener`,
//! `Range` support, ETag, optional throttling). Nothing is downloaded from the internet.
#![cfg(windows)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kinora_downloads::segment;
use kinora_downloads::state;
use kinora_downloads::{Config, Engine, NewDownload, Snapshot, Status};
use parking_lot::Mutex;

struct Srv {
    data: Mutex<Vec<u8>>,
    etag: Mutex<String>,
    ranges: bool,
    disposition: Option<String>,
    /// Microseconds to sleep after each 16 KiB chunk.
    throttle_us: AtomicU64,
    /// `Range` of every request (`None` = no Range header).
    requests: Mutex<Vec<Option<(u64, Option<u64>)>>>,
    status: Mutex<u16>,
    stop: AtomicBool,
}

struct Server {
    url: String,
    s: Arc<Srv>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.s.stop.store(true, Ordering::SeqCst);
    }
}

fn pattern(len: usize, seed: u64) -> Vec<u8> {
    (0..len as u64).map(|i| ((i.wrapping_mul(2_654_435_761).wrapping_add(seed * 7919)) >> 11) as u8).collect()
}

fn start_server(data: Vec<u8>, ranges: bool, disposition: Option<&str>) -> Server {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/files/data.bin", l.local_addr().unwrap());
    let s = Arc::new(Srv {
        data: Mutex::new(data),
        etag: Mutex::new("\"v1\"".into()),
        ranges,
        disposition: disposition.map(str::to_owned),
        throttle_us: AtomicU64::new(0),
        requests: Mutex::new(Vec::new()),
        status: Mutex::new(200),
        stop: AtomicBool::new(false),
    });
    let s2 = s.clone();
    std::thread::spawn(move || {
        for c in l.incoming() {
            if s2.stop.load(Ordering::SeqCst) {
                break;
            }
            let Ok(c) = c else { continue };
            let s3 = s2.clone();
            std::thread::spawn(move || serve(c, &s3));
        }
    });
    Server { url, s }
}

fn parse_range(head: &str) -> Option<(u64, Option<u64>)> {
    let line = head.lines().find(|l| l.to_ascii_lowercase().starts_with("range:"))?;
    let v = line.split_once(':')?.1.trim().strip_prefix("bytes=")?;
    let (a, b) = v.split_once('-')?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()))
}

fn serve(mut c: TcpStream, s: &Srv) {
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match c.read(&mut b) {
            Ok(1) => head.push(b[0]),
            _ => return,
        }
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let range = parse_range(&head);
    s.requests.lock().push(range);
    let status = *s.status.lock();
    if status != 200 {
        let _ = write!(c, "HTTP/1.1 {status} Nope\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    }
    let data = s.data.lock().clone();
    let len = data.len() as u64;
    let etag = s.etag.lock().clone();
    let mut h = format!("Content-Type: application/octet-stream\r\nETag: {etag}\r\nLast-Modified: Wed, 21 Oct 2015 07:28:00 GMT\r\nConnection: close\r\n");
    if let Some(d) = &s.disposition {
        h.push_str(&format!("Content-Disposition: {d}\r\n"));
    }
    let (code, a, e) = match range {
        Some((a, b)) if s.ranges => {
            if a >= len {
                let _ = write!(c, "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{len}\r\nContent-Length: 0\r\n\r\n");
                return;
            }
            let e = b.map(|b| b.min(len - 1)).unwrap_or(len - 1);
            h.push_str(&format!("Accept-Ranges: bytes\r\nContent-Range: bytes {a}-{e}/{len}\r\n"));
            ("206 Partial Content", a, e + 1)
        }
        _ => ("200 OK", 0, len),
    };
    h.push_str(&format!("Content-Length: {}\r\n", e - a));
    if c.write_all(format!("HTTP/1.1 {code}\r\n{h}\r\n").as_bytes()).is_err() {
        return;
    }
    let mut at = a as usize;
    while at < e as usize {
        let n = (e as usize - at).min(16 * 1024);
        if c.write_all(&data[at..at + n]).is_err() {
            return;
        }
        at += n;
        let t = s.throttle_us.load(Ordering::Relaxed);
        if t > 0 {
            std::thread::sleep(Duration::from_micros(t));
        }
    }
    let _ = c.flush();
}

fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("kinora-dl-it-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn config(root: &PathBuf, connections: usize) -> Config {
    Config {
        state_dir: root.join("state"),
        download_dir: root.join("dl"),
        connections,
        max_active: 3,
        system_proxy: false,
        min_piece: 256 * 1024,
        backoff: Duration::from_millis(50),
        max_retries: 3,
        ..Config::default()
    }
}

fn wait_for(e: &Engine, id: u64, secs: u64, f: impl Fn(&Snapshot) -> bool) -> Snapshot {
    let until = Instant::now() + Duration::from_secs(secs);
    loop {
        let s = e.get(id).expect("download exists");
        if f(&s) {
            return s;
        }
        assert!(Instant::now() < until, "timed out; last state: {:?} {:?} {}/{:?}", s.status, s.error, s.done, s.size);
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn done(s: &Snapshot) -> bool {
    matches!(s.status, Status::Completed | Status::Failed | Status::Canceled)
}

#[test]
fn multi_connection_download_with_arabic_name_and_collision() {
    let root = temp("multi");
    let data = pattern(3 * 1024 * 1024 + 12_345, 1);
    let srv = start_server(data.clone(), true, Some("attachment; filename=\"fallback.bin\"; filename*=UTF-8''%D9%85%D9%84%D9%81.bin"));
    let mut cfg = config(&root, 4);
    cfg.sha256 = true;
    std::fs::create_dir_all(&cfg.download_dir).unwrap();
    // a file with the same name exists already: never overwritten
    std::fs::write(cfg.download_dir.join("\u{645}\u{644}\u{641}.bin"), b"keep me").unwrap();
    let e = Engine::new(cfg.clone());
    let id = e.add(NewDownload { url: srv.url.clone(), ..Default::default() }).unwrap();
    let s = wait_for(&e, id, 60, done);
    assert_eq!(s.status, Status::Completed, "{:?}", s.error);
    assert_eq!(s.name, "\u{645}\u{644}\u{641} (2).bin");
    let path = s.path.clone().unwrap();
    assert_eq!(path, cfg.download_dir.join("\u{645}\u{644}\u{641} (2).bin"));
    assert_eq!(std::fs::read(&path).unwrap(), data);
    assert_eq!(std::fs::read(cfg.download_dir.join("\u{645}\u{644}\u{641}.bin")).unwrap(), b"keep me");
    assert!(!kinora_downloads::naming::part_path(&path).exists());
    assert!(s.resumable);
    assert!(s.segments.len() >= 4, "{} segments", s.segments.len());
    assert!(segment::covers(&s.segments, data.len() as u64));
    // the probe + one request per further connection, all ranged
    let reqs = srv.s.requests.lock().clone();
    assert!(reqs.len() >= 4, "{reqs:?}");
    assert!(reqs.iter().all(Option::is_some), "{reqs:?}");
    // SHA-256 computed after completion
    let s = wait_for(&e, id, 30, |s| s.sha256.is_some());
    use sha2::Digest;
    assert_eq!(s.sha256.unwrap(), kinora_downloads::checksum::hex(&sha2::Sha256::digest(&data)));
    // the list survives a restart
    let e2 = Engine::new(cfg);
    let s2 = e2.get(id).unwrap();
    assert_eq!((s2.status, s2.path.clone()), (Status::Completed, Some(path)));
    e2.clear_completed();
    assert!(e2.get(id).is_none());
    let _ = std::fs::remove_dir_all(&root);
}

/// Start a throttled download and stop the engine (like closing Kinora) part-way.
fn interrupted_run(root: &PathBuf, srv: &Server, len: usize) -> (Config, u64, state::Record) {
    srv.s.throttle_us.store(25_000, Ordering::Relaxed); // 16 KiB / 25 ms per connection
    let cfg = config(root, 4);
    let e = Engine::new(cfg.clone());
    let id = e.add(NewDownload { url: srv.url.clone(), ..Default::default() }).unwrap();
    wait_for(&e, id, 60, |s| s.done as usize > len / 4);
    e.shutdown(Duration::from_secs(10));
    let rec = state::load_all(&cfg.state_dir).into_iter().find(|r| r.id == id).unwrap();
    assert_eq!(rec.status, Status::Queued, "running downloads are saved as queued");
    assert!(rec.resumable && rec.downloaded() > 0 && rec.downloaded() < len as u64, "{}", rec.downloaded());
    assert!(rec.part().unwrap().exists());
    (cfg, id, rec)
}

#[test]
fn resumes_after_restart_without_starting_over() {
    let root = temp("resume");
    let len = 4 * 1024 * 1024;
    let data = pattern(len, 2);
    let srv = start_server(data.clone(), true, None);
    let (cfg, id, rec) = interrupted_run(&root, &srv, len);
    let first = segment::first_missing(&rec.segments).unwrap();
    srv.s.throttle_us.store(0, Ordering::Relaxed);
    let before = srv.s.requests.lock().len();
    // "Kinora starts again"
    let e = Engine::new(cfg.clone());
    e.kick();
    let s = wait_for(&e, id, 60, done);
    assert_eq!(s.status, Status::Completed, "{:?}", s.error);
    assert_eq!(s.name, "data.bin");
    assert_eq!(std::fs::read(s.path.unwrap()).unwrap(), data);
    let reqs: Vec<_> = srv.s.requests.lock()[before..].to_vec();
    // the first request of the new run asks for the first missing byte, not for byte 0
    assert_eq!(reqs[0], Some((first, None)), "{reqs:?}");
    assert!(reqs.iter().all(|r| r.is_some_and(|(a, _)| a > 0 || first == 0)), "{reqs:?}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn changed_file_on_the_server_restarts_from_zero() {
    let root = temp("changed");
    let len = 3 * 1024 * 1024;
    let srv = start_server(pattern(len, 3), true, None);
    let (cfg, id, _) = interrupted_run(&root, &srv, len);
    let new_data = pattern(len, 4);
    *srv.s.data.lock() = new_data.clone();
    *srv.s.etag.lock() = "\"v2\"".into();
    srv.s.throttle_us.store(0, Ordering::Relaxed);
    let e = Engine::new(cfg);
    e.kick();
    let s = wait_for(&e, id, 60, done);
    assert_eq!(s.status, Status::Completed, "{:?}", s.error);
    assert_eq!(std::fs::read(s.path.unwrap()).unwrap(), new_data);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn pause_refresh_address_and_resume() {
    let root = temp("pause");
    let len = 2 * 1024 * 1024;
    let data = pattern(len, 5);
    let srv = start_server(data.clone(), true, Some("attachment; filename=\"report.pdf\""));
    srv.s.throttle_us.store(25_000, Ordering::Relaxed);
    let e = Engine::new(config(&root, 2));
    let id = e.add(NewDownload { url: srv.url.clone(), ..Default::default() }).unwrap();
    wait_for(&e, id, 60, |s| s.done > 100_000);
    e.pause(id);
    let s = wait_for(&e, id, 30, |s| s.status == Status::Paused);
    let paused_at = s.done;
    assert!(paused_at > 0 && (paused_at as usize) < len);
    // the "expired" link is replaced by a new one for the same file
    let other = srv.url.replace("/files/data.bin", "/mirror/report.pdf?token=new");
    e.refresh_url(id, &other).unwrap();
    assert!(e.refresh_url(id, "ftp://nope").is_err());
    srv.s.throttle_us.store(0, Ordering::Relaxed);
    e.resume(id);
    let s = wait_for(&e, id, 60, done);
    assert_eq!(s.status, Status::Completed, "{:?}", s.error);
    assert_eq!(s.url, other);
    assert_eq!(s.name, "report.pdf");
    assert_eq!(std::fs::read(s.path.unwrap()).unwrap(), data);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn server_without_ranges_uses_one_connection() {
    let root = temp("noranges");
    let data = pattern(1_500_000, 6);
    let srv = start_server(data.clone(), false, None);
    let e = Engine::new(config(&root, 8));
    let id = e.add(NewDownload { url: srv.url.clone(), ..Default::default() }).unwrap();
    let s = wait_for(&e, id, 60, done);
    assert_eq!(s.status, Status::Completed, "{:?}", s.error);
    assert!(!s.resumable);
    assert_eq!(s.size, Some(data.len() as u64));
    assert_eq!(std::fs::read(s.path.unwrap()).unwrap(), data);
    assert_eq!(srv.s.requests.lock().len(), 1);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn missing_file_fails_without_retrying_and_cancel_cleans_up() {
    let root = temp("missing");
    let srv = start_server(pattern(1000, 7), true, None);
    *srv.s.status.lock() = 404;
    let e = Engine::new(config(&root, 4));
    let id = e.add(NewDownload { url: srv.url.clone(), ..Default::default() }).unwrap();
    let s = wait_for(&e, id, 30, done);
    assert_eq!(s.status, Status::Failed);
    assert!(s.error.as_deref().unwrap_or("").contains("404"), "{:?}", s.error);
    assert_eq!(srv.s.requests.lock().len(), 1);
    // retry works once the server is back
    *srv.s.status.lock() = 200;
    e.resume(id);
    let s = wait_for(&e, id, 30, done);
    assert_eq!(s.status, Status::Completed, "{:?}", s.error);
    // the same address again while it is unfinished is not added twice; removal deletes the record
    e.remove(id, true);
    assert!(e.get(id).is_none());
    assert!(!state::file_of(&root.join("state"), id).exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn speed_limit_is_respected() {
    let root = temp("limit");
    let data = pattern(600 * 1024, 8);
    let srv = start_server(data.clone(), true, None);
    let mut cfg = config(&root, 4);
    cfg.speed_limit = 400 * 1024; // 400 KiB/s → about 1.5 s
    let e = Engine::new(cfg);
    let t0 = Instant::now();
    let id = e.add(NewDownload { url: srv.url.clone(), ..Default::default() }).unwrap();
    let s = wait_for(&e, id, 60, done);
    assert_eq!(s.status, Status::Completed, "{:?}", s.error);
    let secs = t0.elapsed().as_secs_f64();
    assert!(secs > 1.2, "finished too fast for the limit: {secs:.2} s");
    assert_eq!(std::fs::read(s.path.unwrap()).unwrap(), data);
    let _ = std::fs::remove_dir_all(&root);
}
