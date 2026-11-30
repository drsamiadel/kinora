//! Parsing of recorded alquran.cloud responses (tests/fixtures), cache layout and eviction,
//! Arabic rendering. One real network test is `#[ignore]`d:
//! `cargo test -p kinora-quran -- --ignored`.
#![cfg(windows)]

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use kinora_quran::api::parse_surah_editions;
use kinora_quran::cache::{self, global_number, plan_eviction, safe_id, surah_of_global, Cache, AYAH_COUNTS, TOTAL_AYAHS};
use kinora_quran::models::{arabic_digits, fold_arabic, parse_envelope, strip_basmala, Edition, Surah};

fn fixture(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("kinora-quran-test-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn surah_list() {
    let list: Vec<Surah> = parse_envelope(&fixture("surah_list.json")).unwrap();
    assert_eq!(list.len(), 114);
    let counts: Vec<u16> = list.iter().map(|s| s.number_of_ayahs).collect();
    assert_eq!(counts, AYAH_COUNTS.to_vec(), "built-in ayah counts match the API");
    let f = &list[0];
    assert_eq!((f.number, f.english_name.as_str(), f.english_name_translation.as_str()), (1, "Al-Faatiha", "The Opening"));
    assert!(f.meccan());
    assert!(!list[1].meccan());
    assert_eq!(fold_arabic(f.short_name_ar()), "الفاتحه");
}

#[test]
fn surah_search() {
    let list: Vec<Surah> = parse_envelope(&fixture("surah_list.json")).unwrap();
    let find = |q: &str| list.iter().filter(|s| s.matches(q)).map(|s| s.number).collect::<Vec<_>>();
    assert_eq!(find("36"), vec![36]);
    assert!(find("fatiha").contains(&1));
    assert!(find("Baqara").contains(&2));
    assert!(find("the cow").contains(&2));
    assert!(find("الفاتحة").contains(&1));
    assert!(find("فاتحه").contains(&1));
    assert!(find("الكهف").contains(&18));
    assert_eq!(find("").len(), 114);
    assert!(find("zzzz").is_empty());
}

#[test]
fn edition_lists() {
    let rec: Vec<Edition> = parse_envelope(&fixture("editions_audio.json")).unwrap();
    let alafasy = rec.iter().find(|e| e.identifier == "ar.alafasy").expect("alafasy");
    assert_eq!(alafasy.format, "audio");
    assert_eq!(alafasy.kind, "versebyverse");
    assert!(alafasy.matches("afasy") && alafasy.matches("العفاسي"));
    for (id, _, _) in kinora_quran::RECITERS {
        assert!(rec.iter().any(|e| e.identifier == id), "built-in reciter {id} exists in the API");
    }
    let tr: Vec<Edition> = parse_envelope(&fixture("editions_translation.json")).unwrap();
    assert!(tr.iter().any(|e| e.identifier == "en.sahih"));
    for (id, _) in kinora_quran::TRANSLATIONS.iter().skip(1) {
        assert!(tr.iter().any(|e| e.identifier == *id), "built-in translation {id} exists in the API");
    }
    assert!(tr.iter().find(|e| e.identifier == "ur.jalandhry").unwrap().rtl());
}

#[test]
fn surah_editions_fatiha() {
    let eds = parse_surah_editions(&fixture("surah_1_editions.json")).unwrap();
    assert_eq!(eds.len(), 3);
    let (ar, au, en) = (&eds[0], &eds[1], &eds[2]);
    assert_eq!(ar.edition, "quran-uthmani");
    assert_eq!(ar.texts.len(), 7);
    assert!(!ar.texts[0].starts_with('\u{feff}'), "BOM stripped");
    assert_eq!(fold_arabic(ar.text(1).unwrap()), "بسم الله الرحمن الرحيم", "Al-Fatiha keeps the basmala as ayah 1");
    assert!(ar.audio.is_empty());
    assert_eq!(au.audio_url(1), Some("https://cdn.islamic.network/quran/audio/128/ar.alafasy/1.mp3"));
    assert_eq!(au.global(7), 7);
    assert!(en.text(2).unwrap().contains("Lord of the worlds"));
    assert_eq!(en.text(8), None);
    assert_eq!(en.text(0), None);
}

#[test]
fn surah_editions_ikhlas_strips_basmala() {
    let eds = parse_surah_editions(&fixture("surah_112_editions.json")).unwrap();
    let ar = &eds[0];
    assert_eq!(fold_arabic(ar.text(1).unwrap()), "قل هو الله احد");
    assert_eq!(ar.first, 6222);
    assert_eq!(ar.global(1), global_number(112, 1));
    assert_eq!(eds[1].audio_url(1), Some("https://cdn.islamic.network/quran/audio/128/ar.alafasy/6222.mp3"));
    assert_eq!(eds[2].edition, "tr.diyanet");
    assert!(eds[2].text(1).unwrap().starts_with("De ki"));
}

#[test]
fn basmala_rules() {
    let b = "بِسْمِ ٱللَّهِ ٱلرَّحْمَٰنِ ٱلرَّحِيمِ قُلْ هُوَ";
    assert_eq!(strip_basmala(112, b), "قُلْ هُوَ");
    assert_eq!(strip_basmala(1, b), b);
    assert_eq!(strip_basmala(9, b), b);
    assert_eq!(strip_basmala(2, "الٓمٓ"), "الٓمٓ");
    assert_eq!(strip_basmala(27, "بِسْمِ ٱللَّهِ ٱلرَّحْمَٰنِ ٱلرَّحِيمِ"), "بِسْمِ ٱللَّهِ ٱلرَّحْمَٰنِ ٱلرَّحِيمِ", "nothing left: keep");
    assert_eq!(arabic_digits(255), "٢٥٥");
}

#[test]
fn api_errors_are_reported() {
    assert!(parse_envelope::<Vec<Surah>>(r#"{"code":404,"status":"Not Found","data":[]}"#).is_err());
    assert!(parse_envelope::<Vec<Surah>>("<html>").is_err());
    assert!(parse_surah_editions(r#"{"code":200,"status":"OK","data":"nope"}"#).is_err());
}

#[test]
fn ayah_numbering() {
    assert_eq!(AYAH_COUNTS.iter().map(|&c| c as u32).sum::<u32>(), TOTAL_AYAHS);
    assert_eq!(global_number(1, 1), 1);
    assert_eq!(global_number(2, 1), 8);
    assert_eq!(global_number(114, 6), 6236);
    for g in [1, 7, 8, 293, 1000, 6222, 6236] {
        let (s, a) = surah_of_global(g).unwrap();
        assert_eq!(global_number(s, a), g);
    }
    assert_eq!(surah_of_global(0), None);
    assert_eq!(surah_of_global(6237), None);
    assert_eq!(cache::ayah_count(115), 0);
}

#[test]
fn cache_paths() {
    let c = Cache::new(PathBuf::from(r"C:\data\quran"));
    assert_eq!(c.text_path("en.sahih", 2), PathBuf::from(r"C:\data\quran\text\en.sahih\002.json"));
    assert_eq!(c.audio_path("ar.alafasy", 6222), PathBuf::from(r"C:\data\quran\audio\ar.alafasy\6222.mp3"));
    assert_eq!(c.audio_path("ar.alafasy", 7), PathBuf::from(r"C:\data\quran\audio\ar.alafasy\0007.mp3"));
    assert_eq!(c.surahs_path(), PathBuf::from(r"C:\data\quran\surahs.json"));
    assert_eq!(safe_id("../../evil"), "_.._evil");
    assert!(!safe_id(r"..\x").contains('\\'));
    assert_eq!(safe_id(""), "_");
    assert_eq!(cache::offline_key("ar.alafasy", 18), "ar.alafasy:18");
}

#[test]
fn cached_texts_and_lists_need_no_network() {
    let dir = temp_dir("texts");
    let c = Cache::new(dir.clone());
    std::fs::write(c.surahs_path(), fixture("surah_list.json")).unwrap();
    assert_eq!(c.surahs().unwrap().len(), 114);
    std::fs::write(c.reciters_path(), fixture("editions_audio.json")).unwrap();
    assert!(c.reciters().unwrap().iter().any(|e| e.identifier == "ar.husary"));
    for e in parse_surah_editions(&fixture("surah_112_editions.json")).unwrap() {
        let p = c.text_path(&e.edition, 112);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, serde_json::to_vec(&e).unwrap()).unwrap();
    }
    let got = c.surah_editions(112, &["tr.diyanet", "quran-uthmani"]).unwrap();
    assert_eq!(got[0].edition, "tr.diyanet");
    assert_eq!(got[1].edition, "quran-uthmani");
    assert!(c.size() > 0);
    c.clear().unwrap();
    assert!(!dir.exists());
    c.clear().unwrap(); // missing folder is fine
}

#[test]
fn eviction_plan_takes_oldest_first() {
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let mut files = vec![
        (t0 + Duration::from_secs(30), 100, PathBuf::from("c")),
        (t0, 100, PathBuf::from("a")),
        (t0 + Duration::from_secs(10), 100, PathBuf::from("b")),
    ];
    let del = plan_eviction(&mut files, 300, 150);
    assert_eq!(del.iter().map(|d| d.1.clone()).collect::<Vec<_>>(), vec![PathBuf::from("a"), PathBuf::from("b")]);
    assert!(plan_eviction(&mut files, 300, 300).is_empty());
}

#[test]
fn enforce_cap_keeps_offline_surahs() {
    let dir = temp_dir("cap");
    let c = Cache::new(dir.clone());
    let write = |rec: &str, g: u32, age: u64| {
        let p = c.audio_path(rec, g);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, vec![0u8; 1000]).unwrap();
        let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
        p
    };
    let old_offline = write("ar.alafasy", global_number(112, 1), 5000);
    let old = write("ar.alafasy", 1, 4000);
    let mid = write("ar.husary", 2, 3000);
    let new = write("ar.alafasy", 3, 10);
    c.set_offline("ar.alafasy", 112, true);
    assert!(c.offline().contains("ar.alafasy:112"));
    let freed = c.enforce_cap(2500, &[]);
    assert_eq!(freed, 2000);
    assert!(old_offline.exists(), "offline surah kept");
    assert!(!old.exists() && !mid.exists());
    assert!(new.exists());
    assert_eq!(c.enforce_cap(0, &[]), 0, "0 = unlimited");
    c.set_offline("ar.alafasy", 112, false);
    assert!(c.offline().is_empty());
    let _ = c.clear();
}

#[test]
fn renders_arabic_with_directwrite() {
    use kinora_quran::render::{self, Opts};
    let img = render::render("ٱلْحَمْدُ لِلَّهِ رَبِّ ٱلْعَٰلَمِينَ", &Opts { width_px: 600, size: 28.0, scale: 1.0, ..Default::default() })
        .expect("DirectWrite available");
    assert_eq!(img.bgra.len(), (img.width * img.height * 4) as usize);
    assert!(img.width > 50 && img.width <= 660, "cropped to the ink: {}", img.width);
    assert!(img.height >= 28, "{}", img.height);
    assert!(img.bgra.as_chunks::<4>().0.iter().any(|p| p[3] > 200), "ink drawn");
    assert!(img.bgra.as_chunks::<4>().0.iter().all(|p| p[0] == 0xf1 && p[1] == 0xeb && p[2] == 0xec), "text colour, straight alpha");
    let long = "إِنَّ ٱللَّهَ ".repeat(40);
    let wrapped = render::render(&long, &Opts { width_px: 300, size: 24.0, scale: 1.5, ..Default::default() }).unwrap();
    assert!(wrapped.lines > 3);
    assert!(wrapped.width <= (300.0 + 24.0 * 1.5 * 2.0) as u32);
    assert!(render::render("   ", &Opts::default()).is_none());
    assert!(!render::quran_font().is_empty());
}

/// Real network: lists, one surah, one MP3 decoded. `cargo test -p kinora-quran -- --ignored`
#[test]
#[ignore]
fn live_api_and_decode() {
    use kinora_quran::{api, audio};
    let (surahs, _) = api::fetch_surahs().unwrap();
    assert_eq!(surahs.len(), 114);
    let eds = api::fetch_surah(108, &["quran-uthmani", "ar.alafasy", "en.sahih"]).unwrap();
    assert_eq!(eds.len(), 3);
    assert_eq!(eds[0].texts.len(), 3);
    let url = eds[1].audio_url(1).unwrap().to_owned();
    let dir = temp_dir("live");
    let p = dir.join("a.mp3");
    let n = api::download(&url, &p).unwrap();
    assert!(n > 1000);
    let mut d = audio::Decoder::open(&p).unwrap();
    let mut frames = 0usize;
    while let Some(c) = d.next_chunk() {
        frames += c.len() / d.channels;
    }
    assert!(frames as f64 / d.rate as f64 > 1.0, "decoded {frames} frames");
    let _ = std::fs::remove_dir_all(&dir);
}
