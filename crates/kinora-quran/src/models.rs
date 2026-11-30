//! JSON models of the alquran.cloud API (`https://api.alquran.cloud/v1`) and the compact forms
//! kept in the disk cache.

use serde::{Deserialize, Serialize};

/// Every response is wrapped: `{"code":200,"status":"OK","data":…}`.
#[derive(Debug, Deserialize)]
pub struct Envelope<T> {
    /// HTTP-like status code (200 on success).
    pub code: u16,
    /// `"OK"` or an error text.
    #[serde(default)]
    pub status: String,
    /// The payload.
    pub data: T,
}

/// Parse an API response body, checking the envelope's code.
pub fn parse_envelope<T: for<'de> Deserialize<'de>>(body: &str) -> Result<T, String> {
    let env: Envelope<T> = serde_json::from_str(body.trim_start_matches('\u{feff}')).map_err(|e| format!("bad JSON: {e}"))?;
    if env.code != 200 {
        return Err(format!("API error {}: {}", env.code, env.status));
    }
    Ok(env.data)
}

/// One surah of `GET /v1/surah`.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Surah {
    /// 1..=114.
    pub number: u16,
    /// Arabic name with tashkeel, e.g. `"سُورَةُ ٱلْفَاتِحَةِ"`.
    pub name: String,
    /// Transliterated name, e.g. `"Al-Faatiha"`.
    pub english_name: String,
    /// Meaning, e.g. `"The Opening"`.
    #[serde(default)]
    pub english_name_translation: String,
    /// Ayah count.
    pub number_of_ayahs: u16,
    /// `"Meccan"` or `"Medinan"`.
    #[serde(default)]
    pub revelation_type: String,
}

impl Surah {
    /// Revealed in Mecca?
    pub fn meccan(&self) -> bool {
        self.revelation_type.eq_ignore_ascii_case("meccan")
    }

    /// Arabic name without the leading "سورة" word (`"ٱلْفَاتِحَةِ"`).
    pub fn short_name_ar(&self) -> &str {
        let n = self.name.trim();
        match n.split_once(' ') {
            Some((first, rest)) if strip_marks(first) == "سورة" => rest.trim(),
            _ => n,
        }
    }

    /// Does the surah match a search query (number, English / Arabic name, meaning)? Arabic is
    /// compared without tashkeel and with alef forms folded.
    pub fn matches(&self, query: &str) -> bool {
        let q = query.trim();
        if q.is_empty() {
            return true;
        }
        if let Ok(n) = q.parse::<u16>() {
            return n == self.number;
        }
        let ql = q.to_lowercase();
        // "Al-Faatiha" ≈ "fatiha": drop punctuation / spaces and doubled vowels.
        let fold = |s: &str| {
            s.to_lowercase()
                .replace(['-', '\'', '`', ' '], "")
                .replace("aa", "a")
                .replace("ii", "i")
                .replace("ee", "i")
                .replace("uu", "u")
                .replace("oo", "u")
        };
        let fq = fold(&ql);
        if (!fq.is_empty() && fold(&self.english_name).contains(&fq)) || self.english_name_translation.to_lowercase().contains(&ql) {
            return true;
        }
        let qa = fold_arabic(q);
        !qa.is_empty() && fold_arabic(&self.name).contains(&qa)
    }
}

/// An edition (`GET /v1/edition?…`): a text (Quran script / translation) or an audio reciter.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Edition {
    /// `"ar.alafasy"`, `"en.sahih"`, `"quran-uthmani"`.
    pub identifier: String,
    /// ISO language code.
    #[serde(default)]
    pub language: String,
    /// Native name (Arabic for Arabic reciters).
    #[serde(default)]
    pub name: String,
    /// English name.
    #[serde(default)]
    pub english_name: String,
    /// `"text"` or `"audio"`.
    #[serde(default)]
    pub format: String,
    /// `"quran"`, `"translation"`, `"versebyverse"`, …
    #[serde(default, rename = "type")]
    pub kind: String,
    /// `"rtl"`, `"ltr"` or null.
    #[serde(default)]
    pub direction: Option<String>,
}

impl Edition {
    /// Search by identifier, English or native name.
    pub fn matches(&self, query: &str) -> bool {
        let q = query.trim();
        if q.is_empty() {
            return true;
        }
        let ql = q.to_lowercase();
        self.identifier.to_lowercase().contains(&ql)
            || self.english_name.to_lowercase().contains(&ql)
            || self.language.eq_ignore_ascii_case(q)
            || (!fold_arabic(q).is_empty() && fold_arabic(&self.name).contains(&fold_arabic(q)))
    }

    /// Right-to-left text edition?
    pub fn rtl(&self) -> bool {
        self.direction.as_deref() == Some("rtl")
    }
}

/// One ayah inside `GET /v1/surah/{n}/editions/…`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiAyah {
    /// Global ayah number 1..=6236.
    pub number: u32,
    /// Text (for audio editions: the Arabic text the recitation follows).
    #[serde(default)]
    pub text: String,
    /// Ayah number within the surah.
    pub number_in_surah: u16,
    /// Audio URL (audio editions only).
    #[serde(default)]
    pub audio: Option<String>,
    /// Lower-bitrate mirrors (audio editions only).
    #[serde(default)]
    pub audio_secondary: Vec<String>,
}

/// One edition of a surah, as returned by `GET /v1/surah/{n}/editions/{a},{b},…` (an array of
/// these) or `GET /v1/surah/{n}/{edition}`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiSurahEdition {
    /// Surah number.
    pub number: u16,
    /// The edition this text/audio belongs to.
    pub edition: Edition,
    /// Every ayah of the surah.
    pub ayahs: Vec<ApiAyah>,
}

/// Compact cached form of one surah in one edition: what the app needs, nothing else.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct SurahEdition {
    /// Surah number.
    pub surah: u16,
    /// Edition identifier.
    pub edition: String,
    /// Global number of the first ayah (ayah `i` of the surah is `first + i - 1`).
    pub first: u32,
    /// Text per ayah (index 0 = ayah 1). For Quran-script editions the basmala that prefixes
    /// ayah 1 of surahs 2..=114 (except 9) is removed; see [`strip_basmala`].
    pub texts: Vec<String>,
    /// Audio URL per ayah (audio editions; empty otherwise).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio: Vec<String>,
}

impl SurahEdition {
    /// Build the compact form from the API.
    pub fn from_api(e: &ApiSurahEdition) -> SurahEdition {
        let quran_script = e.edition.kind == "quran";
        let mut texts: Vec<String> = e.ayahs.iter().map(|a| clean_text(&a.text)).collect();
        if quran_script {
            if let Some(t) = texts.first_mut() {
                *t = strip_basmala(e.number, t).to_owned();
            }
        }
        let audio = if e.edition.format == "audio" {
            e.ayahs.iter().map(|a| a.audio.clone().or_else(|| a.audio_secondary.first().cloned()).unwrap_or_default()).collect()
        } else {
            Vec::new()
        };
        SurahEdition {
            surah: e.number,
            edition: e.edition.identifier.clone(),
            first: e.ayahs.first().map(|a| a.number).unwrap_or(0),
            texts,
            audio,
        }
    }

    /// Text of ayah `n` (1-based).
    pub fn text(&self, n: u16) -> Option<&str> {
        self.texts.get((n as usize).checked_sub(1)?).map(String::as_str)
    }

    /// Audio URL of ayah `n` (1-based).
    pub fn audio_url(&self, n: u16) -> Option<&str> {
        self.audio.get((n as usize).checked_sub(1)?).map(String::as_str).filter(|s| !s.is_empty())
    }

    /// Global ayah number of ayah `n` (1-based).
    pub fn global(&self, n: u16) -> u32 {
        self.first + n.max(1) as u32 - 1
    }
}

/// Trim and drop the BOM some texts start with.
pub fn clean_text(s: &str) -> String {
    s.trim_matches(|c: char| c == '\u{feff}' || c.is_whitespace()).to_owned()
}

/// Arabic harakat / Quranic annotation marks (and tatweel) removed for comparisons.
pub fn strip_marks(s: &str) -> String {
    s.chars().filter(|c| !is_mark(*c)).collect()
}

fn is_mark(c: char) -> bool {
    matches!(c as u32, 0x0610..=0x061A | 0x064B..=0x065F | 0x0670 | 0x06D6..=0x06ED | 0x0640 | 0xFEFF)
}

/// Fold Arabic for search: drop marks, unify alef forms (أ إ آ ٱ → ا), ta marbuta → ha,
/// alef maqsura → ya.
pub fn fold_arabic(s: &str) -> String {
    strip_marks(s)
        .chars()
        .filter_map(|c| match c {
            'أ' | 'إ' | 'آ' | 'ٱ' => Some('ا'),
            'ة' => Some('ه'),
            'ى' => Some('ي'),
            c if ('\u{0600}'..='\u{06FF}').contains(&c) => Some(c),
            c if c.is_whitespace() => Some(' '),
            _ => None,
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// The basmala as the first four words of a Quran-script text.
const BASMALA_WORDS: [&str; 4] = ["بسم", "الله", "الرحمن", "الرحيم"];

/// Remove the basmala that alquran.cloud prefixes to ayah 1 of every surah except 1 (where it
/// *is* ayah 1) and 9 (which has none). The text is returned unchanged when it does not start
/// with the four basmala words.
pub fn strip_basmala(surah: u16, text: &str) -> &str {
    if surah == 1 || surah == 9 {
        return text;
    }
    let mut rest = text.trim_start_matches('\u{feff}').trim_start();
    for w in BASMALA_WORDS {
        let Some((word, tail)) = rest.split_once(char::is_whitespace).or(Some((rest, ""))) else { return text };
        if fold_arabic(word) != w {
            return text;
        }
        rest = tail.trim_start();
    }
    if rest.is_empty() {
        text
    } else {
        rest
    }
}

/// `"١٢٣"` for 123 (Arabic-Indic digits).
pub fn arabic_digits(n: u32) -> String {
    n.to_string().chars().map(|c| char::from_u32(c as u32 - '0' as u32 + 0x0660).unwrap_or(c)).collect()
}
