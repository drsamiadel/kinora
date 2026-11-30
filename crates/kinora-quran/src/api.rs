//! Blocking HTTP client for alquran.cloud (call from worker threads only).
//!
//! Endpoints used:
//!
//! | What | Request |
//! |---|---|
//! | surah list | `GET /v1/surah` |
//! | reciters | `GET /v1/edition?format=audio&type=versebyverse` |
//! | translations | `GET /v1/edition?format=text&type=translation` |
//! | text + audio URLs of a surah | `GET /v1/surah/{n}/editions/{e1},{e2},…` |
//! | ayah MP3 | the `audio` URL of each ayah (`cdn.islamic.network`) |

use std::io::{Read, Write};
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use crate::models::{parse_envelope, ApiSurahEdition, Edition, Surah, SurahEdition};

/// API root.
pub const BASE: &str = "https://api.alquran.cloud/v1";

/// Largest JSON body we accept (a long surah in three editions is ~1.5 MB).
const JSON_LIMIT: u64 = 16 * 1024 * 1024;
/// Largest ayah MP3 we accept.
const AUDIO_LIMIT: u64 = 32 * 1024 * 1024;

static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(90)))
        .user_agent(concat!("Kinora/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
});

fn get_text(url: &str) -> Result<String, String> {
    let mut resp = AGENT.get(url).call().map_err(|e| format!("{url}: {e}"))?;
    resp.body_mut().with_config().limit(JSON_LIMIT).read_to_string().map_err(|e| format!("{url}: {e}"))
}

/// `GET /v1/surah`.
pub fn fetch_surahs() -> Result<(Vec<Surah>, String), String> {
    let body = get_text(&format!("{BASE}/surah"))?;
    let list: Vec<Surah> = parse_envelope(&body)?;
    Ok((list, body))
}

/// `GET /v1/edition?format=audio&type=versebyverse` (reciters with per-ayah audio).
pub fn fetch_reciters() -> Result<(Vec<Edition>, String), String> {
    let body = get_text(&format!("{BASE}/edition?format=audio&type=versebyverse"))?;
    let list: Vec<Edition> = parse_envelope(&body)?;
    Ok((list, body))
}

/// `GET /v1/edition?format=text&type=translation`.
pub fn fetch_translations() -> Result<(Vec<Edition>, String), String> {
    let body = get_text(&format!("{BASE}/edition?format=text&type=translation"))?;
    let list: Vec<Edition> = parse_envelope(&body)?;
    Ok((list, body))
}

/// URL of `GET /v1/surah/{n}/editions/{…}`.
pub fn surah_url(surah: u16, editions: &[&str]) -> String {
    format!("{BASE}/surah/{surah}/editions/{}", editions.join(","))
}

/// Parse the body of [`surah_url`] into compact per-edition texts.
pub fn parse_surah_editions(body: &str) -> Result<Vec<SurahEdition>, String> {
    // A single edition is returned as an object, several as an array.
    if let Ok(list) = parse_envelope::<Vec<ApiSurahEdition>>(body) {
        return Ok(list.iter().map(SurahEdition::from_api).collect());
    }
    let one: ApiSurahEdition = parse_envelope(body)?;
    Ok(vec![SurahEdition::from_api(&one)])
}

/// `GET /v1/surah/{n}/editions/{e1},{e2},…`.
pub fn fetch_surah(surah: u16, editions: &[&str]) -> Result<Vec<SurahEdition>, String> {
    if editions.is_empty() {
        return Ok(Vec::new());
    }
    parse_surah_editions(&get_text(&surah_url(surah, editions))?)
}

/// Download `url` to `dest` (written to a temp file, then renamed, so a cut download never
/// leaves a broken MP3). Returns the size.
pub fn download(url: &str, dest: &Path) -> Result<u64, String> {
    if !url.starts_with("https://") {
        return Err(format!("refusing non-HTTPS URL {url}"));
    }
    let mut resp = AGENT.get(url).call().map_err(|e| format!("{url}: {e}"))?;
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = dest.with_extension("part");
    let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
    let mut reader = resp.body_mut().with_config().limit(AUDIO_LIMIT).reader();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                drop(f);
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("{url}: {e}"));
            }
        };
        if let Err(e) = f.write_all(&buf[..n]) {
            drop(f);
            let _ = std::fs::remove_file(&tmp);
            return Err(e.to_string());
        }
        total += n as u64;
    }
    drop(f);
    if total == 0 {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{url}: empty response"));
    }
    std::fs::rename(&tmp, dest).map_err(|e| e.to_string())?;
    Ok(total)
}
