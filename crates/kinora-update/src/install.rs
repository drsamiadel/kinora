//! Download, verify, unpack and apply an update.
//!
//! Windows does not let a program overwrite its own running `.exe`, but it does let it *rename*
//! it. So every file that cannot be overwritten (the running `kinora.exe`, a `bin\ffmpeg.exe`
//! that is recording, the browser helper started from the same exe) is renamed to `<name>.old`
//! first and the new file is copied in its place. The `.old` files are removed the next time
//! Kinora starts ([`remove_old_files`]). If anything fails half-way, the renamed files are put
//! back ([`apply`] is all-or-nothing as far as Windows allows).

use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::Release;

/// The executable inside the release zip (`Kinora/kinora.exe`).
pub const EXE: &str = "kinora.exe";
/// Suffix of files moved aside during an update.
const OLD: &str = "old";
/// Largest zip Kinora accepts (a sanity limit; releases are ~100 MB).
const MAX_ZIP: u64 = 1024 * 1024 * 1024;

/// `%TEMP%\Kinora-update`.
pub fn work_dir() -> PathBuf {
    std::env::temp_dir().join("Kinora-update")
}

/// Download `rel`'s zip into [`work_dir`]; `progress(done, total)` is called as bytes arrive.
/// Checks the size and, when GitHub publishes one, the SHA-256 digest.
pub fn download(rel: &Release, cancel: &AtomicBool, mut progress: impl FnMut(u64, u64)) -> Result<PathBuf, String> {
    if rel.size == 0 || rel.size > MAX_ZIP {
        return Err(format!("unexpected update size ({} bytes)", rel.size));
    }
    let dir = work_dir();
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let dst = dir.join(format!("Kinora-{}.zip", rel.version));
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(Duration::from_secs(3600)))
        .user_agent(crate::USER_AGENT)
        .http_status_as_error(false)
        .build()
        .into();
    let resp = agent.get(&rel.url).call().map_err(|e| format!("download: {e}"))?;
    let status = resp.status().as_u16();
    if status != 200 {
        return Err(format!("download: the server answered HTTP {status}"));
    }
    let mut file = fs::File::create(&dst).map_err(|e| e.to_string())?;
    let mut reader = resp.into_body().into_reader();
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    progress(0, rel.size);
    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(file);
            let _ = fs::remove_file(&dst);
            return Err("cancelled".into());
        }
        let n = reader.read(&mut buf).map_err(|e| format!("download: {e}"))?;
        if n == 0 {
            break;
        }
        done += n as u64;
        if done > rel.size {
            break;
        }
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        progress(done, rel.size);
    }
    drop(file);
    let bad = |msg: String| {
        let _ = fs::remove_file(&dst);
        Err(msg)
    };
    if done != rel.size {
        return bad(format!("the download is incomplete ({done} of {} bytes)", rel.size));
    }
    if let Some(want) = &rel.sha256 {
        let got = hex(&hasher.finalize());
        if !got.eq_ignore_ascii_case(want) {
            return bad("the download does not match its published SHA-256".into());
        }
    }
    Ok(dst)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Unpack `zip` into a fresh folder next to it and return the folder that holds `kinora.exe`
/// (the zip's `Kinora\` folder). Rejects absolute paths and `..` (zip-slip).
pub fn unpack(zip: &Path) -> Result<PathBuf, String> {
    let out = zip.with_extension("");
    if out.exists() {
        fs::remove_dir_all(&out).map_err(|e| format!("could not clear {}: {e}", out.display()))?;
    }
    fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let f = fs::File::open(zip).map_err(|e| e.to_string())?;
    let mut a = zip::ZipArchive::new(f).map_err(|e| format!("the update is not a valid zip: {e}"))?;
    let mut total = 0u64;
    for i in 0..a.len() {
        let mut e = a.by_index(i).map_err(|e| e.to_string())?;
        // Zips made on Windows may use backslashes.
        let name = e.name().map_err(|e| format!("the update is not a valid zip: {e}"))?.replace('\\', "/");
        let rel = safe_rel(&name).ok_or_else(|| format!("unsafe path in the update: {name}"))?;
        let path = out.join(&rel);
        if e.is_dir() || name.ends_with('/') {
            fs::create_dir_all(&path).map_err(|e| e.to_string())?;
            continue;
        }
        total += e.size();
        if total > 4 * MAX_ZIP {
            return Err("the update unpacks to more than expected".into());
        }
        if let Some(p) = path.parent() {
            fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        let mut w = fs::File::create(&path).map_err(|e| e.to_string())?;
        std::io::copy(&mut e, &mut w).map_err(|e| e.to_string())?;
    }
    find_root(&out).ok_or_else(|| format!("{EXE} is missing from the update"))
}

/// A zip entry name as a safe relative path (no root, drive, `..`), or `None`.
pub fn safe_rel(name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(s) => out.push(s),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// The folder (the unpacked root or one level below) that contains `kinora.exe`.
fn find_root(dir: &Path) -> Option<PathBuf> {
    if dir.join(EXE).is_file() {
        return Some(dir.to_path_buf());
    }
    fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find(|p| p.join(EXE).is_file())
}

/// Every file below `dir`, relative to it.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(r) = p.strip_prefix(dir) {
                out.push(r.to_path_buf());
            }
        }
    }
    out.sort();
    out
}

fn old_name(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".");
    s.push(OLD);
    PathBuf::from(s)
}

/// Copy every file of `src` into `dst` (the folder of the running Kinora), except those under
/// the top-level folders in `skip` (e.g. `bin`, to keep the FFmpeg already there). Files that
/// are in use are renamed to `<name>.old` first. On failure everything renamed is put back and
/// the error says which file failed.
pub fn apply(src: &Path, dst: &Path, skip: &[&str]) -> Result<usize, String> {
    let list: Vec<PathBuf> = files(src)
        .into_iter()
        .filter(|p| !p.components().next().is_some_and(|c| skip.iter().any(|s| c.as_os_str().eq_ignore_ascii_case(s))))
        .collect();
    if !list.iter().any(|p| p == Path::new(EXE)) {
        return Err(format!("{EXE} is missing from the update"));
    }
    // Can we write here at all (e.g. not Program Files without administrator rights)?
    let probe = dst.join(".kinora-update-probe");
    fs::write(&probe, b"ok").map_err(|e| format!("Kinora cannot write to its folder {} ({e})", dst.display()))?;
    let _ = fs::remove_file(&probe);

    let mut moved: Vec<(PathBuf, PathBuf)> = vec![];
    let mut created: Vec<PathBuf> = vec![];
    let undo = |moved: &[(PathBuf, PathBuf)], created: &[PathBuf]| {
        for p in created {
            let _ = fs::remove_file(p);
        }
        for (orig, old) in moved.iter().rev() {
            let _ = fs::remove_file(orig);
            let _ = fs::rename(old, orig);
        }
    };
    for rel in &list {
        let from = src.join(rel);
        let to = dst.join(rel);
        if let Some(p) = to.parent() {
            if let Err(e) = fs::create_dir_all(p) {
                undo(&moved, &created);
                return Err(format!("{}: {e}", p.display()));
            }
        }
        if to.exists() {
            // The running exe can never be overwritten: always move it aside. Others only
            // when a plain copy fails (in use).
            let is_exe = rel == Path::new(EXE);
            if is_exe || fs::copy(&from, &to).is_err() {
                let old = old_name(&to);
                let _ = fs::remove_file(&old);
                if let Err(e) = fs::rename(&to, &old) {
                    undo(&moved, &created);
                    return Err(format!("{} is in use and cannot be moved ({e})", to.display()));
                }
                moved.push((to.clone(), old));
                if let Err(e) = fs::copy(&from, &to) {
                    undo(&moved, &created);
                    return Err(format!("{}: {e}", to.display()));
                }
            }
        } else {
            if let Err(e) = fs::copy(&from, &to) {
                undo(&moved, &created);
                return Err(format!("{}: {e}", to.display()));
            }
            created.push(to);
        }
    }
    Ok(list.len())
}

/// Delete the `*.old` files a previous update left in `dir` (and below). Files still in use
/// stay until the next start.
pub fn remove_old_files(dir: &Path) -> usize {
    files(dir)
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case(OLD)))
        .filter(|p| fs::remove_file(dir.join(p)).is_ok())
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kinora-update-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn rejects_unsafe_zip_paths() {
        assert_eq!(safe_rel("Kinora/kinora.exe"), Some(PathBuf::from("Kinora").join("kinora.exe")));
        assert_eq!(safe_rel("./Kinora/lang/ar.app.txt").map(|p| p.components().count()), Some(3));
        assert_eq!(safe_rel("../evil.exe"), None);
        assert_eq!(safe_rel("Kinora/../../evil.exe"), None);
        assert_eq!(safe_rel("/abs/evil.exe"), None);
        assert_eq!(safe_rel("C:/Windows/evil.exe"), None);
        assert_eq!(safe_rel(""), None);
    }

    #[test]
    fn applies_and_moves_files_in_use_aside() {
        let src = tmp("src");
        let dst = tmp("dst");
        fs::create_dir_all(src.join("lang")).unwrap();
        fs::write(src.join(EXE), b"new exe").unwrap();
        fs::write(src.join("lang").join("ar.app.txt"), b"new lang").unwrap();
        fs::write(src.join("COPYRIGHT"), b"c").unwrap();
        fs::write(dst.join(EXE), b"old exe").unwrap();
        fs::create_dir_all(dst.join("lang")).unwrap();
        fs::write(dst.join("lang").join("ar.app.txt"), b"old lang").unwrap();
        fs::write(dst.join("user-file.txt"), b"keep").unwrap();

        fs::create_dir_all(src.join("bin")).unwrap();
        fs::write(src.join("bin").join("ffmpeg.exe"), b"new ffmpeg").unwrap();
        fs::create_dir_all(dst.join("bin")).unwrap();
        fs::write(dst.join("bin").join("ffmpeg.exe"), b"old ffmpeg").unwrap();
        assert_eq!(apply(&src, &dst, &["bin"]).unwrap(), 3);
        assert_eq!(fs::read(dst.join("bin").join("ffmpeg.exe")).unwrap(), b"old ffmpeg", "bin is kept");
        assert_eq!(fs::read(dst.join(EXE)).unwrap(), b"new exe");
        assert_eq!(fs::read(dst.join("lang").join("ar.app.txt")).unwrap(), b"new lang");
        assert_eq!(fs::read(dst.join("COPYRIGHT")).unwrap(), b"c");
        assert_eq!(fs::read(dst.join("user-file.txt")).unwrap(), b"keep", "files not in the update stay");
        // The exe is always moved aside (a running exe cannot be overwritten).
        assert_eq!(fs::read(old_name(&dst.join(EXE))).unwrap(), b"old exe");

        assert_eq!(remove_old_files(&dst), 1);
        assert!(!old_name(&dst.join(EXE)).exists());
        let _ = fs::remove_dir_all(&src);
        let _ = fs::remove_dir_all(&dst);
    }

    #[test]
    fn refuses_an_update_without_the_exe() {
        let src = tmp("noexe");
        let dst = tmp("noexe-dst");
        fs::write(src.join("readme.txt"), b"x").unwrap();
        assert!(apply(&src, &dst, &[]).is_err());
        assert!(!dst.join("readme.txt").exists());
        let _ = fs::remove_dir_all(&src);
        let _ = fs::remove_dir_all(&dst);
    }

    #[test]
    fn unpacks_a_release_zip() {
        let d = tmp("zip");
        let zpath = d.join("Kinora-9.9.9.zip");
        {
            let f = fs::File::create(&zpath).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let o = zip::write::SimpleFileOptions::default();
            z.start_file("Kinora\\kinora.exe", o).unwrap();
            z.write_all(b"exe").unwrap();
            z.start_file("Kinora/bin/ffmpeg.exe", o).unwrap();
            z.write_all(b"ff").unwrap();
            z.finish().unwrap();
        }
        let root = unpack(&zpath).unwrap();
        assert_eq!(fs::read(root.join(EXE)).unwrap(), b"exe");
        assert_eq!(fs::read(root.join("bin").join("ffmpeg.exe")).unwrap(), b"ff");
        let _ = fs::remove_dir_all(&d);
    }
}
