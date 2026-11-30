//! Whisper ggml models: the catalogue (official `ggerganov/whisper.cpp` Hugging Face repo), where
//! they live (`%APPDATA%\Kinora\models`), and the download — only ever started by the user —
//! with resume (`.part` file + HTTP range), cancel, progress and size + SHA-256 verification.

use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Model {
    /// Settings value / stable id.
    pub id: &'static str,
    pub file: &'static str,
    /// Exact size in bytes (from the repo).
    pub bytes: u64,
    /// SHA-256 listed by the repo (Git LFS object id).
    pub sha256: &'static str,
    /// English name for the UI.
    pub name: &'static str,
    /// English speed / accuracy note.
    pub note: &'static str,
}

pub const REPO: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main";

/// The models offered in Settings (index = the `captions.model` choice).
pub const MODELS: [Model; 3] = [
    Model {
        id: "base",
        file: "ggml-base.bin",
        bytes: 147_951_465,
        sha256: "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe",
        name: "Base",
        note: "about 150 MB, fast, OK accuracy",
    },
    Model {
        id: "small",
        file: "ggml-small.bin",
        bytes: 487_601_967,
        sha256: "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b",
        name: "Small",
        note: "about 490 MB, good for Arabic",
    },
    Model {
        id: "large-v3-turbo-q5",
        file: "ggml-large-v3-turbo-q5_0.bin",
        bytes: 574_041_195,
        sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
        name: "Large v3 turbo",
        note: "about 575 MB, best accuracy, slower",
    },
];

/// Tiny model, used by tests only (not offered in the UI).
pub const TINY: Model = Model {
    id: "tiny",
    file: "ggml-tiny.bin",
    bytes: 77_691_713,
    sha256: "be07e048e1e599ad46341c8d2a135645097a538221678b7acdd1b1919c6e1b21",
    name: "Tiny",
    note: "test model",
};

pub fn by_index(i: i32) -> Model {
    MODELS[(i.max(0) as usize).min(MODELS.len() - 1)]
}

/// `%APPDATA%\Kinora\models`.
pub fn models_dir() -> PathBuf {
    kinora_project::config_dir().join("models")
}

pub fn path_in(dir: &std::path::Path, m: &Model) -> PathBuf {
    dir.join(m.file)
}

pub fn path(m: &Model) -> PathBuf {
    path_in(&models_dir(), m)
}

/// Downloaded and complete (size check; the hash was checked when it was downloaded).
pub fn is_ready(m: &Model) -> bool {
    std::fs::metadata(path(m)).map(|x| x.len() == m.bytes).unwrap_or(false)
}

/// Delete a downloaded model (and any partial download).
pub fn delete(m: &Model) -> std::io::Result<()> {
    let _ = std::fs::remove_file(part_path(&path(m)));
    match std::fs::remove_file(path(m)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn part_path(p: &std::path::Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

/// Progress of the running download (one at a time, shared by Settings and the editor).
#[derive(Debug, Clone, Default)]
pub struct DownloadState {
    pub model: Option<&'static str>,
    pub done: u64,
    pub total: u64,
    pub running: bool,
    pub verifying: bool,
    /// Last result: Ok(model id) or an error line.
    pub result: Option<Result<&'static str, String>>,
}

static STATE: Mutex<Option<(DownloadState, Arc<AtomicBool>)>> = Mutex::new(None);

pub fn state() -> DownloadState {
    STATE.lock().as_ref().map(|s| s.0.clone()).unwrap_or_default()
}

pub fn cancel() {
    if let Some((_, c)) = STATE.lock().as_ref() {
        c.store(true, Ordering::Relaxed);
    }
}

fn update(f: impl FnOnce(&mut DownloadState)) {
    if let Some((s, _)) = STATE.lock().as_mut() {
        f(s);
    }
}

/// Start downloading `m` on a background thread (no-op when a download runs). `on_change` is
/// called from that thread when the state changes noticeably (about every 1 %).
pub fn start_download(m: Model, on_change: impl Fn() + Send + 'static) {
    {
        let mut g = STATE.lock();
        if g.as_ref().is_some_and(|s| s.0.running) {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        *g = Some((DownloadState { model: Some(m.id), total: m.bytes, running: true, ..Default::default() }, cancel));
    }
    let cancel = STATE.lock().as_ref().map(|s| s.1.clone()).unwrap();
    std::thread::Builder::new()
        .name("kinora-model-download".into())
        .spawn(move || {
            let r = download_to(&models_dir(), &m, &cancel, &mut |done| {
                update(|s| s.done = done);
            }, &|| {
                update(|s| s.verifying = true);
                on_change();
            }, &on_change);
            update(|s| {
                s.running = false;
                s.verifying = false;
                s.result = Some(r.map(|_| m.id));
            });
            on_change();
        })
        .ok();
}

/// Download `m` into `dir` (resuming a `.part` file), verify size and SHA-256, then rename into
/// place. Errors are short lines; "cancelled" on cancel (the `.part` file is kept for resume).
pub fn download_to(
    dir: &std::path::Path,
    m: &Model,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
    verifying: &dyn Fn(),
    tick: &dyn Fn(),
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let dst = path_in(dir, m);
    if std::fs::metadata(&dst).map(|x| x.len() == m.bytes).unwrap_or(false) {
        return Ok(dst);
    }
    let part = part_path(&dst);
    let mut have = std::fs::metadata(&part).map(|x| x.len()).unwrap_or(0);
    if have > m.bytes {
        let _ = std::fs::remove_file(&part);
        have = 0;
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(Duration::from_secs(3 * 3600)))
        .user_agent(concat!("Kinora/", env!("CARGO_PKG_VERSION")))
        .http_status_as_error(false)
        .build()
        .into();
    let url = format!("{REPO}/{}", m.file);
    if have < m.bytes {
        let mut req = agent.get(&url);
        if have > 0 {
            req = req.header("Range", &format!("bytes={have}-"));
        }
        let resp = req.call().map_err(|e| format!("download: {e}"))?;
        let status = resp.status().as_u16();
        let append = match status {
            206 => true,
            200 => {
                have = 0;
                false
            }
            416 => true, // already complete
            s => return Err(format!("download: the server answered HTTP {s}")),
        };
        if status != 416 {
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .append(append)
                .truncate(!append)
                .open(&part)
                .map_err(|e| e.to_string())?;
            let mut reader = resp.into_body().into_reader();
            let mut buf = vec![0u8; 256 * 1024];
            let mut last_tick = have;
            progress(have);
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err("cancelled".into());
                }
                let n = reader.read(&mut buf).map_err(|e| format!("download: {e}"))?;
                if n == 0 {
                    break;
                }
                file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                have += n as u64;
                progress(have);
                if have - last_tick > m.bytes / 100 {
                    last_tick = have;
                    tick();
                }
            }
            file.flush().map_err(|e| e.to_string())?;
        }
    }
    let len = std::fs::metadata(&part).map(|x| x.len()).unwrap_or(0);
    if len != m.bytes {
        return Err(format!("download incomplete ({len} of {} bytes); press Download again to resume", m.bytes));
    }
    verifying();
    let mut f = std::fs::File::open(&part).map_err(|e| e.to_string())?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    drop(f);
    let got: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if got != m.sha256 {
        let _ = std::fs::remove_file(&part);
        return Err("the downloaded file is damaged (checksum mismatch); it was removed, try again".into());
    }
    std::fs::rename(&part, &dst).map_err(|e| e.to_string())?;
    Ok(dst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogue() {
        assert_eq!(by_index(0).id, "base");
        assert_eq!(by_index(9).id, "large-v3-turbo-q5");
        assert!(MODELS.iter().all(|m| m.sha256.len() == 64 && m.bytes > 100_000_000));
        assert!(part_path(std::path::Path::new("a/ggml-base.bin")).ends_with("ggml-base.bin.part"));
    }

    /// Downloads ggml-tiny (78 MB) into KINORA_MODEL_DIR. `cargo test -p kinora-captions -- --ignored download`
    #[test]
    #[ignore]
    fn download_tiny() {
        let dir = PathBuf::from(std::env::var("KINORA_MODEL_DIR").expect("KINORA_MODEL_DIR"));
        let c = AtomicBool::new(false);
        let p = download_to(&dir, &TINY, &c, &mut |_| {}, &|| {}, &|| {}).unwrap();
        assert_eq!(std::fs::metadata(p).unwrap().len(), TINY.bytes);
    }
}
