//! Document identity: SHA-256 of the file's bytes, so annotations follow a PDF across renames and
//! moves. Hashes are remembered per (path, size, modified time) for the session.

use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::SystemTime;

/// Lower-case hex SHA-256 of a reader's bytes.
pub fn sha256_reader(mut r: impl Read) -> std::io::Result<String> {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

pub fn sha256_bytes(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}

fn hex(b: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        let _ = write!(s, "{x:02x}");
    }
    s
}

type Key = (PathBuf, u64, Option<SystemTime>);
static CACHE: LazyLock<Mutex<HashMap<Key, String>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// SHA-256 of a file (cached for unchanged files). Blocking: call from a worker thread.
pub fn file_sha256(path: &Path) -> std::io::Result<String> {
    let meta = std::fs::metadata(path)?;
    let key: Key = (path.to_path_buf(), meta.len(), meta.modified().ok());
    if let Some(h) = CACHE.lock().get(&key) {
        return Ok(h.clone());
    }
    let f = std::fs::File::open(path)?;
    let h = sha256_reader(std::io::BufReader::new(f))?;
    CACHE.lock().insert(key, h.clone());
    Ok(h)
}

/// Is `s` a 64-character lower-case hex digest (safe as a file name)?
pub fn is_digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_vectors() {
        assert_eq!(sha256_bytes(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(sha256_bytes(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_reader(&b"abc"[..]).unwrap(), sha256_bytes(b"abc"));
    }

    #[test]
    fn file_hash_survives_rename() {
        let dir = std::env::temp_dir().join(format!("kinora-pdf-hash-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let a = dir.join("a.pdf");
        let b = dir.join("renamed.pdf");
        std::fs::write(&a, b"%PDF-1.4 test").unwrap();
        let h1 = file_sha256(&a).unwrap();
        std::fs::rename(&a, &b).unwrap();
        let h2 = file_sha256(&b).unwrap();
        assert_eq!(h1, h2);
        assert!(is_digest(&h1));
        assert!(!is_digest("../x"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
