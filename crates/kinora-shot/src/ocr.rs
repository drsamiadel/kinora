//! Text recognition with `Windows.Media.Ocr` (WinRT, offline, the OCR languages installed in
//! Windows), shaped into readable text.
//!
//! Arabic + English: Windows has one recognizer per language and none reads both scripts well.
//! In automatic mode both run (when installed) and [`merge`] keeps, line by line, the result in
//! the script that line is actually written in. [`to_text`] then orders lines top to bottom
//! (right to left inside a row of Arabic columns) and inserts blank lines at paragraph gaps.
//!
//! Missing Arabic recognizer: [`OcrOutcome::arabic_missing`] is set and the view shows
//! [`ARABIC_HELP`].

use crate::annotate::Image;

/// How to add the Arabic OCR language (English; translated in `lang/*.shot.txt`).
pub const ARABIC_HELP: &str = "Arabic text recognition is not installed in Windows. Add it in Settings → Time & language → Language & region → Add a language → Arabic (keep \"Basic typing\" and \"Optical character recognition\" checked). Or, in PowerShell as administrator: Add-WindowsCapability -Online -Name \"Language.OCR~~~ar-SA~0.0.1.0\"";

/// PowerShell command that installs the Arabic OCR capability (admin).
pub const ARABIC_INSTALL_CMD: &str = "Add-WindowsCapability -Online -Name \"Language.OCR~~~ar-SA~0.0.1.0\"";

/// Which recognizers to use (`shot.ocrLang`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LangPref {
    /// Arabic and English, line by line.
    Auto,
    /// Arabic only.
    Arabic,
    /// English only.
    English,
}

impl LangPref {
    /// From the settings index.
    pub fn from_index(i: i32) -> LangPref {
        match i {
            1 => LangPref::Arabic,
            2 => LangPref::English,
            _ => LangPref::Auto,
        }
    }
}

/// One recognized word, rectangle `[x, y, w, h]` in image pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct OcrWord {
    /// Text.
    pub text: String,
    /// Bounding box.
    pub rect: [f32; 4],
}

/// One recognized line.
#[derive(Clone, Debug, PartialEq)]
pub struct OcrLine {
    /// Line text as the recognizer joined it.
    pub text: String,
    /// Words with boxes.
    pub words: Vec<OcrWord>,
    /// Union of the word boxes `[x, y, w, h]`.
    pub rect: [f32; 4],
    /// Recognizer language tag (`"ar-SA"`, `"en-US"`, …).
    pub lang: String,
}

impl OcrLine {
    /// Line from words (rect = union).
    pub fn new(text: impl Into<String>, words: Vec<OcrWord>, lang: impl Into<String>) -> OcrLine {
        let rect = union(words.iter().map(|w| w.rect));
        OcrLine { text: text.into(), words, rect, lang: lang.into() }
    }
}

/// Result of a recognition.
#[derive(Clone, Debug, Default)]
pub struct OcrOutcome {
    /// Lines kept, reading order.
    pub lines: Vec<OcrLine>,
    /// The text to copy.
    pub text: String,
    /// Recognizer languages that ran.
    pub langs: Vec<String>,
    /// Arabic was wanted but no Arabic recognizer is installed.
    pub arabic_missing: bool,
    /// English error text (no recognizer at all, WinRT failure).
    pub error: Option<String>,
}

fn union(rects: impl Iterator<Item = [f32; 4]>) -> [f32; 4] {
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for r in rects {
        x0 = x0.min(r[0]);
        y0 = y0.min(r[1]);
        x1 = x1.max(r[0] + r[2]);
        y1 = y1.max(r[1] + r[3]);
    }
    if x0 > x1 {
        return [0.0; 4];
    }
    [x0, y0, x1 - x0, y1 - y0]
}

/// Arabic-script letter?
pub fn is_arabic(c: char) -> bool {
    matches!(c as u32, 0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFC) && c.is_alphabetic()
}

/// Latin letter (incl. accented / Turkish letters)?
pub fn is_latin(c: char) -> bool {
    c.is_ascii_alphabetic() || matches!(c as u32, 0x00C0..=0x024F | 0x1E00..=0x1EFF) && c.is_alphabetic()
}

/// `(arabic, latin)` letter counts.
pub fn script_counts(s: &str) -> (usize, usize) {
    s.chars().fold((0, 0), |(a, l), c| (a + is_arabic(c) as usize, l + is_latin(c) as usize))
}

/// Mostly Arabic letters?
pub fn mostly_arabic(s: &str) -> bool {
    let (a, l) = script_counts(s);
    a > 0 && a >= l
}

fn v_overlap(a: &[f32; 4], b: &[f32; 4]) -> f32 {
    let top = a[1].max(b[1]);
    let bot = (a[1] + a[3]).min(b[1] + b[3]);
    let o = (bot - top).max(0.0);
    let m = a[3].min(b[3]).max(1e-3);
    o / m
}

fn h_overlap(a: &[f32; 4], b: &[f32; 4]) -> f32 {
    let l = a[0].max(b[0]);
    let r = (a[0] + a[2]).min(b[0] + b[2]);
    let o = (r - l).max(0.0);
    o / a[2].min(b[2]).max(1e-3)
}

fn same_place(a: &OcrLine, b: &OcrLine) -> bool {
    v_overlap(&a.rect, &b.rect) > 0.5 && h_overlap(&a.rect, &b.rect) > 0.3
}

/// Combine an Arabic and an English recognition of the same image: Arabic lines that are
/// mostly Arabic win; English lines fill everything else (lines the Arabic recognizer did not
/// read as Arabic, and lines only the English recognizer found).
pub fn merge(ar: Option<Vec<OcrLine>>, en: Option<Vec<OcrLine>>) -> Vec<OcrLine> {
    match (ar, en) {
        (None, None) => vec![],
        (Some(a), None) => a,
        (None, Some(e)) => e,
        (Some(a), Some(e)) => {
            let arabic: Vec<OcrLine> = a.iter().filter(|l| mostly_arabic(&l.text)).cloned().collect();
            let mut out = arabic.clone();
            for l in &e {
                if l.text.trim().is_empty() {
                    continue;
                }
                if !arabic.iter().any(|x| same_place(x, l)) {
                    out.push(l.clone());
                }
            }
            // Arabic-recognizer lines in places English found nothing (digits, symbols).
            for l in &a {
                if !mostly_arabic(&l.text) && !out.iter().any(|x| same_place(x, l)) && !l.text.trim().is_empty() {
                    out.push(l.clone());
                }
            }
            out
        }
    }
}

/// Lines in reading order, joined: rows top to bottom; within a row (side-by-side lines)
/// left to right, or right to left when the row is mostly Arabic; a blank line where the
/// vertical gap is larger than most of a line height (paragraphs).
pub fn to_text(lines: &[OcrLine]) -> String {
    let mut ls: Vec<&OcrLine> = lines.iter().filter(|l| !l.text.trim().is_empty()).collect();
    if ls.is_empty() {
        return String::new();
    }
    ls.sort_by(|a, b| (a.rect[1] + a.rect[3] / 2.0).total_cmp(&(b.rect[1] + b.rect[3] / 2.0)));
    // Group into rows.
    let mut rows: Vec<Vec<&OcrLine>> = Vec::new();
    for l in ls {
        match rows.last_mut() {
            Some(row) if row.iter().any(|x| v_overlap(&x.rect, &l.rect) > 0.5) => row.push(l),
            _ => rows.push(vec![l]),
        }
    }
    let mut heights: Vec<f32> = lines.iter().map(|l| l.rect[3]).filter(|h| *h > 0.0).collect();
    heights.sort_by(f32::total_cmp);
    let median = heights.get(heights.len() / 2).copied().unwrap_or(10.0).max(1.0);

    let mut out = String::new();
    let mut prev_bottom: Option<f32> = None;
    for mut row in rows {
        let joined: String = row.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join(" ");
        if mostly_arabic(&joined) {
            row.sort_by(|a, b| (b.rect[0] + b.rect[2]).total_cmp(&(a.rect[0] + a.rect[2])));
        } else {
            row.sort_by(|a, b| a.rect[0].total_cmp(&b.rect[0]));
        }
        let top = row.iter().map(|l| l.rect[1]).fold(f32::MAX, f32::min);
        let bottom = row.iter().map(|l| l.rect[1] + l.rect[3]).fold(f32::MIN, f32::max);
        if let Some(pb) = prev_bottom {
            out.push('\n');
            if top - pb > median * 0.8 {
                out.push('\n');
            }
        }
        out.push_str(&row.iter().map(|l| l.text.trim()).collect::<Vec<_>>().join("    "));
        prev_bottom = Some(bottom);
    }
    out
}

/// Scale factor to use before recognition: small text reads much better enlarged (×2 for
/// small captures), and the recognizer refuses images larger than `max_dim`.
pub fn prep_scale(w: u32, h: u32, max_dim: u32) -> f32 {
    if w == 0 || h == 0 {
        return 1.0;
    }
    let big = w.max(h) as f32;
    let max_dim = max_dim.max(64) as f32;
    if big > max_dim {
        return max_dim / big;
    }
    if (w as u64) * (h as u64) <= 2_500_000 && big * 2.0 <= max_dim {
        2.0
    } else {
        1.0
    }
}

/// Map lines recognized on an image scaled by `k` back to the original pixels.
pub fn unscale(lines: &mut [OcrLine], k: f32) {
    if (k - 1.0).abs() < 1e-6 || k <= 0.0 {
        return;
    }
    let f = |r: &mut [f32; 4]| {
        for v in r.iter_mut() {
            *v /= k;
        }
    };
    for l in lines {
        f(&mut l.rect);
        for w in &mut l.words {
            f(&mut w.rect);
        }
    }
}

/// Build the outcome from per-language results (testable without WinRT).
pub fn shape(pref: LangPref, ar: Option<Vec<OcrLine>>, en: Option<Vec<OcrLine>>, langs: Vec<String>, ar_installed: bool) -> OcrOutcome {
    let lines = merge(ar, en);
    let text = to_text(&lines);
    let mut lines = lines;
    // Keep `lines` in reading order too (same ordering as the text: top to bottom).
    lines.sort_by(|a, b| a.rect[1].total_cmp(&b.rect[1]));
    OcrOutcome {
        lines,
        text,
        langs,
        arabic_missing: !ar_installed && pref != LangPref::English,
        error: None,
    }
}

// ================================================================================================
// Windows.Media.Ocr
// ================================================================================================

/// Language tags of the installed recognizers (e.g. `["en-US", "ar-SA"]`).
#[cfg(windows)]
pub fn languages() -> Vec<String> {
    win::with_com(|| {
        let mut out = Vec::new();
        if let Ok(v) = windows::Media::Ocr::OcrEngine::AvailableRecognizerLanguages() {
            let n = v.Size().unwrap_or(0);
            for i in 0..n {
                if let Ok(l) = v.GetAt(i) {
                    if let Ok(t) = l.LanguageTag() {
                        out.push(t.to_string_lossy());
                    }
                }
            }
        }
        out
    })
}

/// Is an Arabic recognizer installed? (Cached for 30 s: Settings asks on every frame.)
#[cfg(windows)]
pub fn arabic_installed() -> bool {
    use parking_lot::Mutex;
    use std::time::{Duration, Instant};
    static CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    if let Some((t, v)) = *CACHE.lock() {
        if t.elapsed() < Duration::from_secs(30) {
            return v;
        }
    }
    let v = languages().iter().any(|l| l.to_ascii_lowercase().starts_with("ar"));
    *CACHE.lock() = Some((Instant::now(), v));
    v
}

/// Recognize text in `img` (blocking: call on a worker thread).
#[cfg(windows)]
pub fn recognize(img: &Image, pref: LangPref) -> OcrOutcome {
    win::recognize(img, pref)
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows::core::HSTRING;
    use windows::Globalization::Language;
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::DataWriter;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    /// Run `f` with COM (MTA) initialised on this thread. COM is deliberately left initialised:
    /// `windows` caches WinRT activation factories process-wide, and uninitialising the last
    /// MTA thread tears those factories down, so the next OCR call crashed (access violation).
    pub fn with_com<R>(f: impl FnOnce() -> R) -> R {
        // SAFETY: plain per-thread COM initialisation (S_FALSE when already done).
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        f()
    }

    fn engine_for(prefix: &str) -> Option<(OcrEngine, String)> {
        let v = OcrEngine::AvailableRecognizerLanguages().ok()?;
        let n = v.Size().ok()?;
        let mut langs: Vec<Language> = (0..n).filter_map(|i| v.GetAt(i).ok()).collect();
        // Prefer the plain / most common region for the language.
        langs.sort_by_key(|l| {
            let t = l.LanguageTag().map(|t| t.to_string_lossy()).unwrap_or_default().to_ascii_lowercase();
            !(t == prefix || t == format!("{prefix}-us") || t == format!("{prefix}-sa"))
        });
        for l in langs {
            let tag = l.LanguageTag().ok()?.to_string_lossy();
            if tag.to_ascii_lowercase().starts_with(prefix) {
                if let Ok(e) = OcrEngine::TryCreateFromLanguage(&l) {
                    return Some((e, tag));
                }
            }
        }
        None
    }

    fn bitmap(img: &Image) -> windows::core::Result<SoftwareBitmap> {
        let bmp = SoftwareBitmap::CreateWithAlpha(BitmapPixelFormat::Bgra8, img.w as i32, img.h as i32, BitmapAlphaMode::Premultiplied)?;
        let mut px = img.px.clone();
        for p in px.as_chunks_mut::<4>().0 {
            p[3] = 255;
        }
        let dw = DataWriter::new()?;
        dw.WriteBytes(&px)?;
        let buf = dw.DetachBuffer()?;
        bmp.CopyFromBuffer(&buf)?;
        Ok(bmp)
    }

    fn run(engine: &OcrEngine, bmp: &SoftwareBitmap, tag: &str) -> windows::core::Result<Vec<OcrLine>> {
        let res = engine.RecognizeAsync(bmp)?.join()?;
        let lines = res.Lines()?;
        let mut out = Vec::new();
        for i in 0..lines.Size()? {
            let line = lines.GetAt(i)?;
            let text = line.Text()?.to_string_lossy();
            let words = line.Words()?;
            let mut ws = Vec::new();
            for j in 0..words.Size()? {
                let w = words.GetAt(j)?;
                let r = w.BoundingRect()?;
                ws.push(OcrWord { text: w.Text()?.to_string_lossy(), rect: [r.X, r.Y, r.Width, r.Height] });
            }
            out.push(OcrLine::new(text, ws, tag));
        }
        Ok(out)
    }

    pub fn recognize(img: &Image, pref: LangPref) -> OcrOutcome {
        if img.is_empty() {
            return OcrOutcome { error: Some("The image is empty.".into()), ..Default::default() };
        }
        with_com(|| {
            let max = OcrEngine::MaxImageDimension().unwrap_or(2600);
            let k = prep_scale(img.w, img.h, max);
            let scaled;
            let src = if (k - 1.0).abs() > 1e-6 {
                scaled = img.resize(((img.w as f32 * k).round() as u32).max(1), ((img.h as f32 * k).round() as u32).max(1));
                &scaled
            } else {
                img
            };
            let bmp = match bitmap(src) {
                Ok(b) => b,
                Err(e) => return OcrOutcome { error: Some(format!("Could not prepare the image: {}", e.message())), ..Default::default() },
            };
            let want_ar = pref != LangPref::English;
            let want_en = pref != LangPref::Arabic;
            let ar_engine = engine_for("ar");
            let ar_installed = ar_engine.is_some();
            let en_engine = if want_en { engine_for("en") } else { None };
            let mut langs = Vec::new();
            let mut err = None;
            let mut go = |e: Option<(OcrEngine, String)>| -> Option<Vec<OcrLine>> {
                let (e, tag) = e?;
                match run(&e, &bmp, &tag) {
                    Ok(mut l) => {
                        unscale(&mut l, k);
                        langs.push(tag);
                        Some(l)
                    }
                    Err(x) => {
                        err = Some(format!("Text recognition failed: {}", x.message()));
                        None
                    }
                }
            };
            let ar = if want_ar { go(ar_engine) } else { None };
            let en = go(en_engine);
            // Nothing matched the preference: fall back to the user-profile recognizer.
            let (ar, en) = if ar.is_none() && en.is_none() {
                let fallback = OcrEngine::TryCreateFromUserProfileLanguages().ok().map(|e| {
                    let tag = e.RecognizerLanguage().and_then(|l| l.LanguageTag()).map(|t| t.to_string_lossy()).unwrap_or_default();
                    (e, tag)
                });
                (None, go(fallback))
            } else {
                (ar, en)
            };
            if ar.is_none() && en.is_none() {
                let error = err.unwrap_or_else(|| "No text recognition language is installed in Windows.".into());
                return OcrOutcome { error: Some(error), arabic_missing: !ar_installed && want_ar, ..Default::default() };
            }
            shape(pref, ar, en, langs, ar_installed)
        })
    }

    #[allow(dead_code)]
    fn language(tag: &str) -> Option<Language> {
        Language::CreateLanguage(&HSTRING::from(tag)).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, x: f32, y: f32, w: f32, h: f32, lang: &str) -> OcrLine {
        OcrLine::new(text, vec![OcrWord { text: text.into(), rect: [x, y, w, h] }], lang)
    }

    #[test]
    fn scripts() {
        assert_eq!(script_counts("Hello مرحبا"), (5, 5));
        assert!(mostly_arabic("مرحبا بكم في Kinora"));
        assert!(!mostly_arabic("مرحبا in Kinora app"));
        assert!(!mostly_arabic("Kinora 2026"));
        assert!(!mostly_arabic("12345"));
        assert!(is_latin('ş') && is_latin('İ') && !is_latin('م'));
    }

    #[test]
    fn merge_line_by_line() {
        // Row 1 is Arabic, row 2 English, row 3 digits only the English engine saw.
        let ar = vec![
            line("مرحبا بالعالم", 10.0, 10.0, 200.0, 20.0, "ar-SA"),
            line("ﺍﻟﺦ Hello", 10.0, 50.0, 200.0, 20.0, "ar-SA"), // garbage read of an English line
        ];
        let en = vec![
            line("Hrhb", 10.0, 10.0, 200.0, 20.0, "en-US"), // garbage read of the Arabic line
            line("Hello world", 10.0, 50.0, 200.0, 20.0, "en-US"),
            line("2026", 10.0, 90.0, 60.0, 20.0, "en-US"),
        ];
        let m = merge(Some(ar), Some(en));
        let texts: Vec<&str> = m.iter().map(|l| l.text.as_str()).collect();
        assert!(texts.contains(&"مرحبا بالعالم"));
        assert!(texts.contains(&"Hello world"));
        assert!(texts.contains(&"2026"));
        assert!(!texts.contains(&"Hrhb"));
        assert_eq!(m.len(), 3);
        assert_eq!(to_text(&m), "مرحبا بالعالم\n\nHello world\n\n2026");
    }

    #[test]
    fn merge_single_language() {
        let en = vec![line("a", 0.0, 0.0, 10.0, 10.0, "en")];
        assert_eq!(merge(None, Some(en.clone())), en);
        assert!(merge(None, None).is_empty());
    }

    #[test]
    fn text_rows_and_paragraphs() {
        let lines = vec![
            line("second", 0.0, 22.0, 100.0, 20.0, "en"),
            line("first", 0.0, 0.0, 100.0, 20.0, "en"),
            line("right col", 300.0, 1.0, 100.0, 20.0, "en"),
            line("after gap", 0.0, 80.0, 100.0, 20.0, "en"),
        ];
        assert_eq!(to_text(&lines), "first    right col\nsecond\n\nafter gap");
        // Arabic row: right column first.
        let ar = vec![line("يسار", 0.0, 0.0, 100.0, 20.0, "ar"), line("يمين", 300.0, 0.0, 100.0, 20.0, "ar")];
        assert_eq!(to_text(&ar), "يمين    يسار");
        assert_eq!(to_text(&[]), "");
    }

    #[test]
    fn scaling() {
        assert_eq!(prep_scale(800, 600, 10000), 2.0);
        assert_eq!(prep_scale(3000, 2000, 10000), 1.0);
        assert!((prep_scale(20000, 1000, 10000) - 0.5).abs() < 1e-6);
        let mut l = vec![line("x", 20.0, 40.0, 10.0, 8.0, "en")];
        unscale(&mut l, 2.0);
        assert_eq!(l[0].rect, [10.0, 20.0, 5.0, 4.0]);
        assert_eq!(l[0].words[0].rect, [10.0, 20.0, 5.0, 4.0]);
    }

    #[test]
    fn outcome_flags() {
        let o = shape(LangPref::Auto, None, Some(vec![line("Hi", 0.0, 0.0, 9.0, 9.0, "en-US")]), vec!["en-US".into()], false);
        assert!(o.arabic_missing);
        assert_eq!(o.text, "Hi");
        let o = shape(LangPref::English, None, Some(vec![]), vec![], false);
        assert!(!o.arabic_missing);
    }

    /// End to end through Windows.Media.Ocr on a DirectWrite-rendered image (skipped when no
    /// English recognizer is installed).
    #[cfg(windows)]
    #[test]
    fn recognizes_rendered_text() {
        if !languages().iter().any(|l| l.to_ascii_lowercase().starts_with("en")) {
            return;
        }
        let stamp = crate::text::render("Kinora screenshot 2026", 40.0, 0x000000).unwrap();
        let mut img = Image::filled(stamp.w + 40, stamp.h + 40, [255, 255, 255, 255]);
        crate::annotate::draw_stamp(&mut img, &stamp, 20, 20);
        let o = recognize(&img, LangPref::English);
        assert!(o.error.is_none(), "{:?}", o.error);
        let t = o.text.to_ascii_lowercase();
        assert!(t.contains("kinora") && t.contains("2026"), "{t}");
        assert!(!o.lines.is_empty() && o.lines[0].rect[2] > 10.0);
    }
}
