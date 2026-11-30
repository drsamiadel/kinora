//! Disk cache in `%APPDATA%\Kinora\quran\` (or `%KINORA_DATA%\quran\`):
//!
//! ```text
//! quran\
//!   surahs.json                 raw body of GET /v1/surah
//!   reciters.json               raw body of GET /v1/edition?format=audio&type=versebyverse
//!   translations.json           raw body of GET /v1/edition?format=text&type=translation
//!   text\<edition>\<nnn>.json   compact SurahEdition (texts, audio URLs for reciters)
//!   audio\<reciter>\<gggg>.mp3  ayah MP3 by global ayah number (1..=6236)
//!   offline.json                ["ar.alafasy:18", …] surahs downloaded for offline: never evicted
//! ```
//!
//! Audio is size-capped (setting `quran.cacheMb`): least recently played files go first
//! (access = file modification time, refreshed on every play), offline surahs are kept.
//! Every function here does disk / network I/O: call from worker threads.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::api;
use crate::models::{parse_envelope, Edition, Surah, SurahEdition};

/// Ayah count of each surah (index 0 = surah 1). Sum = 6236.
pub const AYAH_COUNTS: [u16; 114] = [
    7, 286, 200, 176, 120, 165, 206, 75, 129, 109, 123, 111, 43, 52, 99, 128, 111, 110, 98, 135, 112, 78, 118, 64, 77, 227, 93, 88, 69,
    60, 34, 30, 73, 54, 45, 83, 182, 88, 75, 85, 54, 53, 89, 59, 37, 35, 38, 29, 18, 45, 60, 49, 62, 55, 78, 96, 29, 22, 24, 13, 14, 11,
    11, 18, 12, 12, 30, 52, 52, 44, 28, 28, 20, 56, 40, 31, 50, 40, 46, 42, 29, 19, 36, 25, 22, 17, 19, 26, 30, 20, 15, 21, 11, 8, 8, 19,
    5, 8, 8, 11, 11, 8, 3, 9, 5, 4, 7, 3, 6, 3, 5, 4, 5, 6,
];

/// Total ayahs in the Quran.
pub const TOTAL_AYAHS: u32 = 6236;

/// Ayah count of a surah (0 for an invalid number).
pub fn ayah_count(surah: u16) -> u16 {
    AYAH_COUNTS.get((surah as usize).wrapping_sub(1)).copied().unwrap_or(0)
}

/// Global number (1..=6236) of `surah:ayah`.
pub fn global_number(surah: u16, ayah: u16) -> u32 {
    let before: u32 = AYAH_COUNTS.iter().take((surah as usize).saturating_sub(1)).map(|&c| c as u32).sum();
    before + ayah as u32
}

/// `(surah, ayah)` of a global ayah number (None when out of range).
pub fn surah_of_global(global: u32) -> Option<(u16, u16)> {
    if global == 0 || global > TOTAL_AYAHS {
        return None;
    }
    let mut left = global;
    for (i, &c) in AYAH_COUNTS.iter().enumerate() {
        if left <= c as u32 {
            return Some((i as u16 + 1, left as u16));
        }
        left -= c as u32;
    }
    None
}

/// Edition id made safe for a folder name.
pub fn safe_id(id: &str) -> String {
    let s: String = id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c.to_ascii_lowercase() } else { '_' })
        .collect();
    let s = s.trim_matches('.').to_owned();
    if s.is_empty() {
        "_".into()
    } else {
        s
    }
}

/// The cache folder and its files.
#[derive(Clone, Debug)]
pub struct Cache {
    root: PathBuf,
}

impl Default for Cache {
    fn default() -> Self {
        Cache::new(kinora_shell_core::util::data_dir().join("quran"))
    }
}

impl Cache {
    /// Cache rooted at `root` (created lazily).
    pub fn new(root: PathBuf) -> Cache {
        Cache { root }
    }
    /// Root folder.
    pub fn root(&self) -> &Path {
        &self.root
    }
    /// Raw surah list.
    pub fn surahs_path(&self) -> PathBuf {
        self.root.join("surahs.json")
    }
    /// Raw reciter list.
    pub fn reciters_path(&self) -> PathBuf {
        self.root.join("reciters.json")
    }
    /// Raw translation list.
    pub fn translations_path(&self) -> PathBuf {
        self.root.join("translations.json")
    }
    /// Compact text of one surah in one edition.
    pub fn text_path(&self, edition: &str, surah: u16) -> PathBuf {
        self.root.join("text").join(safe_id(edition)).join(format!("{surah:03}.json"))
    }
    /// Folder of a reciter's MP3s.
    pub fn audio_dir(&self, reciter: &str) -> PathBuf {
        self.root.join("audio").join(safe_id(reciter))
    }
    /// One ayah MP3.
    pub fn audio_path(&self, reciter: &str, global: u32) -> PathBuf {
        self.audio_dir(reciter).join(format!("{global:04}.mp3"))
    }
    /// Offline list file.
    pub fn offline_path(&self) -> PathBuf {
        self.root.join("offline.json")
    }

    fn write(&self, path: &Path, data: &[u8]) {
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Err(e) = kinora_shell_core::util::write_atomic(path, data) {
            log::warn!("quran cache: write {}: {e}", path.display());
        }
    }

    fn read(&self, path: &Path) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    // ---- lists ----------------------------------------------------------------------------

    /// Cached surah list, if any.
    pub fn cached_surahs(&self) -> Option<Vec<Surah>> {
        parse_envelope::<Vec<Surah>>(&self.read(&self.surahs_path())?).ok().filter(|l| l.len() == 114)
    }

    /// Surah list (cache, else network).
    pub fn surahs(&self) -> Result<Vec<Surah>, String> {
        if let Some(l) = self.cached_surahs() {
            return Ok(l);
        }
        let (list, body) = api::fetch_surahs()?;
        if list.len() == 114 {
            self.write(&self.surahs_path(), body.as_bytes());
        }
        Ok(list)
    }

    /// Cached reciters, if any.
    pub fn cached_reciters(&self) -> Option<Vec<Edition>> {
        parse_envelope::<Vec<Edition>>(&self.read(&self.reciters_path())?).ok().filter(|l| !l.is_empty())
    }

    /// Verse-by-verse reciters (cache, else network).
    pub fn reciters(&self) -> Result<Vec<Edition>, String> {
        if let Some(l) = self.cached_reciters() {
            return Ok(l);
        }
        let (list, body) = api::fetch_reciters()?;
        self.write(&self.reciters_path(), body.as_bytes());
        Ok(list)
    }

    /// Cached translations, if any.
    pub fn cached_translations(&self) -> Option<Vec<Edition>> {
        parse_envelope::<Vec<Edition>>(&self.read(&self.translations_path())?).ok().filter(|l| !l.is_empty())
    }

    /// Translation editions (cache, else network).
    pub fn translations(&self) -> Result<Vec<Edition>, String> {
        if let Some(l) = self.cached_translations() {
            return Ok(l);
        }
        let (list, body) = api::fetch_translations()?;
        self.write(&self.translations_path(), body.as_bytes());
        Ok(list)
    }

    // ---- surah texts ---------------------------------------------------------------------------

    /// Cached text of a surah in an edition, if any.
    pub fn cached_text(&self, edition: &str, surah: u16) -> Option<SurahEdition> {
        let s: SurahEdition = serde_json::from_str(&self.read(&self.text_path(edition, surah))?).ok()?;
        (s.surah == surah && !s.texts.is_empty()).then_some(s)
    }

    /// Texts of a surah in several editions, fetching the missing ones in one request.
    /// The result is in the order of `editions`.
    pub fn surah_editions(&self, surah: u16, editions: &[&str]) -> Result<Vec<SurahEdition>, String> {
        let mut have: Vec<Option<SurahEdition>> = editions.iter().map(|e| self.cached_text(e, surah)).collect();
        let missing: Vec<&str> = editions.iter().zip(&have).filter(|(_, h)| h.is_none()).map(|(e, _)| *e).collect();
        if !missing.is_empty() {
            let fetched = api::fetch_surah(surah, &missing)?;
            for f in fetched {
                if let Ok(json) = serde_json::to_vec(&f) {
                    self.write(&self.text_path(&f.edition, surah), &json);
                }
                if let Some(i) = editions.iter().position(|e| *e == f.edition) {
                    have[i] = Some(f);
                }
            }
        }
        have.into_iter()
            .zip(editions)
            .map(|(h, e)| h.ok_or_else(|| format!("edition {e} missing in the response for surah {surah}")))
            .collect()
    }

    // ---- audio ------------------------------------------------------------------------------------

    /// Is this ayah MP3 on disk?
    pub fn has_audio(&self, reciter: &str, global: u32) -> bool {
        std::fs::metadata(self.audio_path(reciter, global)).map(|m| m.len() > 0).unwrap_or(false)
    }

    /// Mark a file as just used (LRU).
    pub fn touch(&self, path: &Path) {
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(path) {
            let _ = f.set_modified(SystemTime::now());
        }
    }

    /// Path of an ayah MP3, downloading it from `url` when missing.
    pub fn audio(&self, reciter: &str, global: u32, url: &str) -> Result<PathBuf, String> {
        let p = self.audio_path(reciter, global);
        if self.has_audio(reciter, global) {
            return Ok(p);
        }
        api::download(url, &p)?;
        Ok(p)
    }

    /// Surahs downloaded for offline use (`"reciter:surah"`).
    pub fn offline(&self) -> BTreeSet<String> {
        self.read(&self.offline_path()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// Add / remove a surah from the offline list.
    pub fn set_offline(&self, reciter: &str, surah: u16, on: bool) {
        let mut set = self.offline();
        let key = offline_key(reciter, surah);
        let changed = if on { set.insert(key) } else { set.remove(&key) };
        if changed {
            if let Ok(json) = serde_json::to_vec(&set) {
                self.write(&self.offline_path(), &json);
            }
        }
    }

    /// Is every ayah of the surah on disk for this reciter?
    pub fn surah_complete(&self, reciter: &str, surah: u16) -> bool {
        let n = ayah_count(surah);
        n > 0 && (1..=n).all(|a| self.has_audio(reciter, global_number(surah, a)))
    }

    /// Total size of the cache folder in bytes.
    pub fn size(&self) -> u64 {
        dir_size(&self.root)
    }

    /// Delete everything (texts, lists, audio, offline marks).
    pub fn clear(&self) -> std::io::Result<()> {
        match std::fs::remove_dir_all(&self.root) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Delete least recently used ayah MP3s until audio uses at most `max_bytes` (0 =
    /// unlimited). Files of offline surahs and paths in `keep` are never deleted. Returns the
    /// bytes freed.
    pub fn enforce_cap(&self, max_bytes: u64, keep: &[PathBuf]) -> u64 {
        if max_bytes == 0 {
            return 0;
        }
        let offline = self.offline();
        let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
        let mut total = 0u64;
        let Ok(reciters) = std::fs::read_dir(self.root.join("audio")) else { return 0 };
        for r in reciters.flatten() {
            let rname = r.file_name().to_string_lossy().into_owned();
            let Ok(list) = std::fs::read_dir(r.path()) else { continue };
            for f in list.flatten() {
                let Ok(md) = f.metadata() else { continue };
                if !md.is_file() {
                    continue;
                }
                total += md.len();
                let path = f.path();
                let pinned = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .and_then(|s| s.parse::<u32>().ok())
                    .and_then(surah_of_global)
                    .map(|(s, _)| offline.contains(&offline_key(&rname, s)))
                    .unwrap_or(false);
                if pinned || keep.contains(&path) {
                    continue;
                }
                files.push((md.modified().unwrap_or(SystemTime::UNIX_EPOCH), md.len(), path));
            }
        }
        plan_eviction(&mut files, total, max_bytes)
            .into_iter()
            .map(|(len, p)| if std::fs::remove_file(&p).is_ok() { len } else { 0 })
            .sum()
    }
}

/// Key in the offline list.
pub fn offline_key(reciter: &str, surah: u16) -> String {
    format!("{}:{surah}", safe_id(reciter))
}

/// Pick the oldest files to delete so `total` drops to `max` or below. `files` is
/// `(last used, size, path)` of deletable files; returns `(size, path)` to delete.
pub fn plan_eviction(files: &mut [(SystemTime, u64, PathBuf)], total: u64, max: u64) -> Vec<(u64, PathBuf)> {
    files.sort_by_key(|(t, _, _)| *t);
    let mut out = Vec::new();
    let mut left = total;
    for (_, len, p) in files.iter() {
        if left <= max {
            break;
        }
        out.push((*len, p.clone()));
        left = left.saturating_sub(*len);
    }
    out
}

fn dir_size(p: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(p) else { return 0 };
    rd.flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}
