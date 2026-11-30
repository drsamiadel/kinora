//! Ayah of the day: one ayah per local date (deterministic: the same date always gives the same
//! ayah), with Tafsir al-Muyassar (`ar.muyassar` from alquran.cloud) and the Quran tool's
//! translation. Texts go through `kinora_quran::library`, so they are cached in the Quran
//! cache folder and work offline afterwards; the entry is kept in the history.

use kinora_quran::cache::surah_of_global;
use kinora_quran::library::{self, ARABIC_EDITION};

use crate::store::{self, AyahEntry};

/// Tafsir edition.
pub const TAFSIR: &str = "ar.muyassar";
/// Ayahs in the Quran.
pub const TOTAL: u32 = 6236;

fn mix(mut z: u64) -> u64 {
    // splitmix64
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The ayah `(surah, ayah)` of a date.
pub fn pick(y: i32, m: u32, d: u32) -> (u16, u16) {
    let days = crate::prayer::days_from_civil(y, m, d) as u64;
    let global = (mix(days ^ 0x4B49_4E4F_5241) % TOTAL as u64) as u32 + 1;
    surah_of_global(global).unwrap_or((1, 1))
}

/// Blocking (worker thread): the entry of `date` (`YYYY-MM-DD`), from the history or fetched.
pub fn load(date: &str, y: i32, m: u32, d: u32) -> Result<AyahEntry, String> {
    if let Some(e) = store::ayah_on(date).filter(|e| !e.text.is_empty()) {
        return Ok(e);
    }
    let (surah, ayah) = pick(y, m, d);
    let tr = kinora_quran::translation();
    let mut eds: Vec<&str> = vec![ARABIC_EDITION, TAFSIR];
    if !tr.is_empty() {
        eds.push(&tr);
    }
    let texts = match library::texts_blocking(surah, &eds) {
        Ok(t) => t,
        // The translation may be unavailable: Arabic + tafsir are enough.
        Err(_) => library::texts_blocking(surah, &[ARABIC_EDITION, TAFSIR])?,
    };
    let at = |i: usize| texts.get(i).and_then(|t| t.texts.get(ayah as usize - 1)).cloned().unwrap_or_default();
    let (surah_ar, surah_en) = library::surahs_blocking()
        .ok()
        .and_then(|l| l.iter().find(|s| s.number == surah).map(|s| (s.name.clone(), s.english_name.clone())))
        .unwrap_or_default();
    let e = AyahEntry { date: date.to_owned(), surah, ayah, text: at(0), tafsir: at(1), translation: at(2), surah_ar, surah_en };
    if e.text.is_empty() {
        return Err("empty ayah text".into());
    }
    store::put_ayah(e.clone());
    Ok(e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_is_deterministic_and_valid() {
        let a = pick(2026, 11, 27);
        assert_eq!(a, pick(2026, 11, 27));
        assert_ne!(a, pick(2026, 11, 28), "next day differs (overwhelmingly likely)");
        for d in 1..=28 {
            let (s, ay) = pick(2026, 2, d);
            assert!((1..=114).contains(&s) && ay >= 1 && ay <= kinora_quran::cache::ayah_count(s));
        }
    }
}
