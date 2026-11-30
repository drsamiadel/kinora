//! In-memory library over the [`Cache`]: surah list, reciters, translations and surah texts,
//! loaded on background threads on first request. Non-blocking getters return `None` while
//! loading; poll [`revision`] (cheap atomic) to know when something arrived.
//!
//! Also runs "download surah for offline" jobs ([`download_surah`], [`download_progress`]).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;

use crate::cache::{ayah_count, global_number, Cache};
use crate::models::{Edition, Surah, SurahEdition};
use crate::playlist::has_basmala;

/// The Quran-script edition every view and the notch use.
pub const ARABIC_EDITION: &str = "quran-uthmani";

#[derive(Default)]
struct Lib {
    surahs: Option<Arc<Vec<Surah>>>,
    reciters: Option<Arc<Vec<Edition>>>,
    translations: Option<Arc<Vec<Edition>>>,
    texts: HashMap<(u16, String), Arc<SurahEdition>>,
    pending: HashSet<String>,
    error: Option<String>,
    downloads: HashMap<(String, u16), Progress>,
}

/// Progress of an offline download.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    /// Ayah files present.
    pub done: u16,
    /// Ayah files needed.
    pub total: u16,
    /// Finished (successfully or not).
    pub finished: bool,
    /// Stopped by an error.
    pub failed: bool,
}

static LIB: LazyLock<Mutex<Lib>> = LazyLock::new(Default::default);
static REV: AtomicU64 = AtomicU64::new(1);
type CancelFlags = HashMap<(String, u16), Arc<AtomicBool>>;
static CANCEL: LazyLock<Mutex<CancelFlags>> = LazyLock::new(Default::default);

/// The shared cache.
pub fn cache() -> &'static Cache {
    static C: LazyLock<Cache> = LazyLock::new(Cache::default);
    &C
}

/// Bumped whenever something loaded / failed / progressed.
pub fn revision() -> u64 {
    REV.load(Ordering::Relaxed)
}

fn bump() {
    REV.fetch_add(1, Ordering::Relaxed);
}

/// Last load error (network down, …), cleared on the next success.
pub fn last_error() -> Option<String> {
    LIB.lock().error.clone()
}

/// Run `job` on a background-priority thread unless a job with the same key is running.
fn spawn_once(key: String, job: impl FnOnce() -> Result<(), String> + Send + 'static) {
    {
        let mut l = LIB.lock();
        if !l.pending.insert(key.clone()) {
            return;
        }
    }
    let k2 = key.clone();
    let spawned = std::thread::Builder::new().name("kinora-quran-load".into()).spawn(move || {
        crate::background_thread();
        let r = job();
        let mut l = LIB.lock();
        l.pending.remove(&k2);
        match r {
            Ok(()) => l.error = None,
            Err(e) => {
                log::warn!("quran: {e}");
                l.error = Some(e);
            }
        }
        drop(l);
        bump();
    });
    if spawned.is_err() {
        LIB.lock().pending.remove(&key);
    }
}

/// Is a load with this key running?
pub fn is_loading() -> bool {
    !LIB.lock().pending.is_empty()
}

// ---- lists ---------------------------------------------------------------------------------------

/// All 114 surahs (None while loading; starts the load).
pub fn surahs() -> Option<Arc<Vec<Surah>>> {
    if let Some(s) = LIB.lock().surahs.clone() {
        return Some(s);
    }
    spawn_once("surahs".into(), || {
        let l = cache().surahs()?;
        LIB.lock().surahs = Some(Arc::new(l));
        Ok(())
    });
    None
}

/// Blocking: the surah list (worker threads).
pub fn surahs_blocking() -> Result<Arc<Vec<Surah>>, String> {
    if let Some(s) = LIB.lock().surahs.clone() {
        return Ok(s);
    }
    let l = Arc::new(cache().surahs()?);
    LIB.lock().surahs = Some(l.clone());
    bump();
    Ok(l)
}

/// One surah's metadata (None while the list loads).
pub fn surah(n: u16) -> Option<Surah> {
    surahs().and_then(|l| l.get((n as usize).checked_sub(1)?).cloned())
}

/// Verse-by-verse reciters (None while loading).
pub fn reciters() -> Option<Arc<Vec<Edition>>> {
    if let Some(s) = LIB.lock().reciters.clone() {
        return Some(s);
    }
    spawn_once("reciters".into(), || {
        let l = cache().reciters()?;
        LIB.lock().reciters = Some(Arc::new(l));
        Ok(())
    });
    None
}

/// Translation editions (None while loading).
pub fn translations() -> Option<Arc<Vec<Edition>>> {
    if let Some(s) = LIB.lock().translations.clone() {
        return Some(s);
    }
    spawn_once("translations".into(), || {
        let l = cache().translations()?;
        LIB.lock().translations = Some(Arc::new(l));
        Ok(())
    });
    None
}

/// Display name of a reciter / edition id: `(english, native)`; falls back to the built-in
/// list, then the id.
pub fn edition_names(id: &str) -> (String, String) {
    let l = LIB.lock();
    for list in [&l.reciters, &l.translations].into_iter().flatten() {
        if let Some(e) = list.iter().find(|e| e.identifier == id) {
            return (e.english_name.clone(), e.name.clone());
        }
    }
    drop(l);
    if let Some(r) = crate::RECITERS.iter().find(|r| r.0 == id) {
        return (r.1.to_owned(), r.2.to_owned());
    }
    (id.to_owned(), String::new())
}

// ---- texts ---------------------------------------------------------------------------------------

/// Text of a surah in an edition (None while loading; starts the load).
pub fn text(surah: u16, edition: &str) -> Option<Arc<SurahEdition>> {
    if edition.is_empty() || ayah_count(surah) == 0 {
        return None;
    }
    if let Some(t) = LIB.lock().texts.get(&(surah, edition.to_owned())).cloned() {
        return Some(t);
    }
    let ed = edition.to_owned();
    spawn_once(format!("text:{surah}:{ed}"), move || {
        texts_blocking(surah, &[&ed]).map(|_| ())
    });
    None
}

/// Blocking: texts of a surah in several editions, in the given order (one request for the
/// missing ones).
pub fn texts_blocking(surah: u16, editions: &[&str]) -> Result<Vec<Arc<SurahEdition>>, String> {
    let mut out: Vec<Option<Arc<SurahEdition>>> = {
        let l = LIB.lock();
        editions.iter().map(|e| l.texts.get(&(surah, (*e).to_owned())).cloned()).collect()
    };
    let missing: Vec<&str> = editions.iter().zip(&out).filter(|(_, o)| o.is_none()).map(|(e, _)| *e).collect();
    if !missing.is_empty() {
        let got = cache().surah_editions(surah, &missing)?;
        let mut l = LIB.lock();
        for g in got {
            let g = Arc::new(g);
            l.texts.insert((surah, g.edition.clone()), g.clone());
            if let Some(i) = editions.iter().position(|e| *e == g.edition) {
                out[i] = Some(g);
            }
        }
        drop(l);
        bump();
    }
    out.into_iter().zip(editions).map(|(o, e)| o.ok_or_else(|| format!("no {e} text for surah {surah}"))).collect()
}

/// Forget everything loaded (after clearing the disk cache).
pub fn reset() {
    let mut l = LIB.lock();
    l.texts.clear();
    l.surahs = None;
    l.reciters = None;
    l.translations = None;
    l.downloads.clear();
    drop(l);
    bump();
}

// ---- offline downloads ---------------------------------------------------------------------------

/// Progress of the offline download of `surah` for `reciter` (None = never started this run).
pub fn download_progress(reciter: &str, surah: u16) -> Option<Progress> {
    LIB.lock().downloads.get(&(reciter.to_owned(), surah)).copied()
}

/// Is the whole surah on disk for this reciter? (Disk check; call sparingly.)
pub fn is_offline(reciter: &str, surah: u16) -> bool {
    cache().surah_complete(reciter, surah)
}

/// Stop a running offline download.
pub fn cancel_download(reciter: &str, surah: u16) {
    if let Some(f) = CANCEL.lock().get(&(reciter.to_owned(), surah)) {
        f.store(true, Ordering::Relaxed);
    }
}

/// Download every ayah of `surah` (plus the basmala) for `reciter` in the background and mark
/// the surah offline (never evicted by the cache cap). Progress: [`download_progress`].
pub fn download_surah(reciter: &str, surah: u16) {
    let n = ayah_count(surah);
    if n == 0 || reciter.is_empty() {
        return;
    }
    let reciter = reciter.to_owned();
    if LIB.lock().pending.contains(&format!("download:{reciter}:{surah}")) {
        return; // already running
    }
    let key = (reciter.clone(), surah);
    let cancel = Arc::new(AtomicBool::new(false));
    CANCEL.lock().insert(key.clone(), cancel.clone());
    LIB.lock().downloads.insert(key.clone(), Progress { done: 0, total: n, finished: false, failed: false });
    bump();
    spawn_once(format!("download:{reciter}:{surah}"), move || {
        let set = |p: Progress| {
            LIB.lock().downloads.insert(key.clone(), p);
            bump();
        };
        let mut p = Progress { done: 0, total: n, finished: false, failed: false };
        let res = (|| -> Result<(), String> {
            let audio = texts_blocking(surah, &[&reciter])?.remove(0);
            if has_basmala(surah) {
                if let Ok(t) = texts_blocking(1, &[&reciter]) {
                    if let Some(url) = t[0].audio_url(1) {
                        let _ = cache().audio(&reciter, 1, url);
                    }
                }
            }
            for a in 1..=n {
                if cancel.load(Ordering::Relaxed) {
                    return Err("download cancelled".into());
                }
                let g = global_number(surah, a);
                let url = audio.audio_url(a).ok_or_else(|| format!("no audio URL for {surah}:{a}"))?;
                cache().audio(&reciter, g, url)?;
                p.done = a;
                set(p);
            }
            cache().set_offline(&reciter, surah, true);
            Ok(())
        })();
        p.finished = true;
        p.failed = res.is_err();
        set(p);
        CANCEL.lock().remove(&(reciter.clone(), surah));
        res
    });
}
