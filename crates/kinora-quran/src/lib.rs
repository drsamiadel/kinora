//! # kinora-quran
//!
//! Quran player for Kinora: text and per-ayah recitations from the free
//! [alquran.cloud](https://alquran.cloud/api) API, cached on disk so listening works offline
//! after the first play. The GPUI view lives in `app/src/tools/quran.rs`; the notch shows the
//! live ayah from the events below.
//!
//! | Module | What |
//! |---|---|
//! | [`api`] | blocking HTTP client (ureq + rustls, timeouts) — worker threads only |
//! | [`models`] | JSON models, basmala stripping, Arabic search folding |
//! | [`cache`] | `%APPDATA%\Kinora\quran\` layout, ayah numbering, LRU size cap, offline marks |
//! | [`library`] | in-memory surahs / reciters / translations / texts, async loads, offline downloads |
//! | [`playlist`] | pure "what plays next" logic (repeat ayah / range, basmala, auto-continue) |
//! | [`audio`] | symphonia MP3 decoder, WSOLA speed change, resampler, cpal output |
//! | [`player`] | the engine thread, [`player()`] handle, [`Snapshot`], events |
//! | [`render`] | DirectWrite → bitmap renderer for Arabic (RTL, tashkeel, Uthmani fonts) |
//! | [`smtc`] | Windows System Media Transport Controls: media keys + the Windows media flyout |
//!
//! ## Audio
//!
//! The recitation plays like any other app: a **shared-mode** WASAPI stream (cpal) on the
//! **default output device** (it follows default-device changes), in Kinora's own audio session,
//! so the system volume / mute keys and the Volume Mixer apply to it. `quran.volume` is only an
//! extra gain inside that session. While it recites, [`smtc`] registers the player with the
//! Windows media controls, so Play/Pause, Next and Previous media keys (keyboard, mouse,
//! headset) control it and the media flyout shows the surah and reciter.
//!
//! ## Events (`kinora_shell_core::runtime::emit`, delivered on the shell thread)
//!
//! | Event | When | Payload |
//! |---|---|---|
//! | `"quran.ayah"` | the audible ayah or the play state changed | [`Snapshot`] as JSON |
//! | `"quran.state"` | play / pause / stop / loading changed | [`Snapshot`] as JSON |
//!
//! ```json
//! {"state":"playing","playing":true,"buffering":false,"surah":1,"surah_name_ar":"سُورَةُ ٱلْفَاتِحَةِ",
//!  "surah_name_en":"Al-Faatiha","surah_meaning":"The Opening","ayah":2,"ayah_count":7,"basmala":false,
//!  "text_ar":"ٱلْحَمْدُ لِلَّهِ رَبِّ ٱلْعَٰلَمِينَ","translation":"[All] praise is [due] to Allah, Lord of the worlds -",
//!  "reciter":"ar.alafasy","reciter_name":"Alafasy","reciter_name_ar":"مشاري العفاسي","from":1,"to":7,
//!  "repeat_ayah":1,"repeat_range":false,"speed":1.0,"volume":0.8,"sleep":"off","sleep_left":0,
//!  "elapsed":0.0,"duration":6.2,"progress":0.14,"error":"",
//!  "notch":{"show":true,"translation":false,"size":16.0}}
//! ```
//!
//! ## Commands (`"quran.cmd"`)
//!
//! Anyone (the notch, the tray, the app) can drive the player without linking this crate:
//! `runtime::emit("quran.cmd", "toggle")`. Payloads: `play`, `pause`, `toggle`, `stop`, `next`,
//! `prev`, `play:<surah>`, `play:<surah>:<ayah>`, `play-one:<surah>:<ayah>` (that ayah only, then stop), `seek:<ayah>`, `speed:<factor>`,
//! `volume:<0..1>`, `sleep:<minutes>` / `sleep:end` / `sleep:off`. The [`QuranModule`] listens on
//! the shell thread and forwards to [`player()`]. `services::open_tool` ids `"quran-play"`,
//! `"quran-pause"`, `"quran-toggle"`, `"quran-next"`, `"quran-prev"` map to
//! [`handle_open_tool`] (returns false for other ids).

pub mod api;
pub mod audio;
pub mod cache;
pub mod library;
pub mod models;
mod module;
pub mod player;
pub mod playlist;
#[cfg(windows)]
pub mod render;
#[cfg(not(windows))]
#[path = "render_mac.rs"]
pub mod render;
#[cfg(windows)]
pub mod smtc;
#[cfg(not(windows))]
#[path = "smtc_other.rs"]
pub mod smtc;

pub use models::{Edition, Surah, SurahEdition};
pub use module::QuranModule;
pub use player::{player, PlayState, Player, Sleep, Snapshot};

use kinora_shell_core::Module;

/// Settings keys (all in `shell.json`).
pub mod keys {
    /// Reciter edition id (string), e.g. `"ar.alafasy"`. Canonical; [`RECITER_IDX`] mirrors it.
    pub const RECITER: &str = "quran.reciter";
    /// Index into [`crate::RECITERS`] (Settings page choice).
    pub const RECITER_IDX: &str = "quran.reciterIdx";
    /// Translation edition id (string, `""` = none). Canonical; [`TRANSLATION_IDX`] mirrors it.
    pub const TRANSLATION: &str = "quran.translation";
    /// Index into [`crate::TRANSLATIONS`] (Settings page choice).
    pub const TRANSLATION_IDX: &str = "quran.translationIdx";
    /// Show the translation under each ayah in the reader (bool).
    pub const SHOW_TRANSLATION: &str = "quran.showTranslation";
    /// Show the live ayah in the notch (bool, default on).
    pub const NOTCH_AYAH: &str = "quran.notchAyah";
    /// Show the translation in the notch (bool, default off).
    pub const NOTCH_TRANSLATION: &str = "quran.notchTranslation";
    /// Notch Arabic text size in px (number, default 16).
    pub const NOTCH_SIZE: &str = "quran.notchTextSize";
    /// Reader Arabic text size in px (number, default 28).
    pub const READER_SIZE: &str = "quran.readerTextSize";
    /// Repeat each ayah: index into [`crate::playlist::REPEAT_CHOICES`].
    pub const REPEAT_AYAH: &str = "quran.repeatAyah";
    /// Loop the playing range / surah (bool).
    pub const REPEAT_RANGE: &str = "quran.repeatRange";
    /// Speed: index into [`crate::playlist::SPEED_CHOICES`] (default 2 = 1.0×).
    pub const SPEED: &str = "quran.speed";
    /// Volume 0..=100 (default 80).
    pub const VOLUME: &str = "quran.volume";
    /// Continue with the next surah (bool, default on).
    pub const AUTO_NEXT: &str = "quran.autoNext";
    /// Recite the basmala before each surah (bool, default on).
    pub const BASMALA: &str = "quran.basmala";
    /// Audio cache cap: index into [`crate::CACHE_CHOICES_MB`] (default 2 = 1 GB).
    pub const CACHE_MB: &str = "quran.cacheMb";
    /// Pause when Game Mode starts (bool, default off).
    pub const PAUSE_IN_GAMES: &str = "quran.pauseInGames";
    /// Resume position `"surah:ayah"`.
    pub const LAST: &str = "quran.last";
    /// Global play/pause hotkey (default none).
    pub const HOTKEY_PLAY: &str = "quran.hotkeyPlay";
    /// Global next-ayah hotkey (default none).
    pub const HOTKEY_NEXT: &str = "quran.hotkeyNext";
    /// Global previous-ayah hotkey (default none).
    pub const HOTKEY_PREV: &str = "quran.hotkeyPrev";
    /// Register with the Windows media controls (media keys, the volume flyout's player card)
    /// while reciting (bool, default on). See [`crate::smtc`].
    pub const MEDIA_CONTROLS: &str = "quran.mediaControls";
}

/// Default reciter.
pub const DEFAULT_RECITER: &str = "ar.alafasy";

/// Built-in reciter list for the Settings page: `(id, English, Arabic)`. The tool view offers
/// every verse-by-verse reciter from the API.
pub const RECITERS: [(&str, &str, &str); 16] = [
    ("ar.alafasy", "Alafasy", "مشاري العفاسي"),
    ("ar.abdulsamad", "Abdul Samad", "عبدالباسط عبدالصمد"),
    ("ar.husary", "Husary", "محمود خليل الحصري"),
    ("ar.husarymujawwad", "Husary (Mujawwad)", "محمود خليل الحصري (المجود)"),
    ("ar.mahermuaiqly", "Maher Al Muaiqly", "ماهر المعيقلي"),
    ("ar.abdurrahmaansudais", "Abdurrahmaan As-Sudais", "عبدالرحمن السديس"),
    ("ar.saoodshuraym", "Saood bin Ibraaheem Ash-Shuraym", "سعود الشريم"),
    ("ar.shaatree", "Abu Bakr Ash-Shaatree", "أبو بكر الشاطري"),
    ("ar.ahmedajamy", "Ahmed ibn Ali al-Ajamy", "أحمد بن علي العجمي"),
    ("ar.abdullahbasfar", "Abdullah Basfar", "عبد الله بصفر"),
    ("ar.hanirifai", "Hani Rifai", "هاني الرفاعي"),
    ("ar.hudhaify", "Hudhaify", "علي بن عبدالرحمن الحذيفي"),
    ("ar.ibrahimakhbar", "Ibrahim Akhdar", "إبراهيم الأخضر"),
    ("ar.muhammadayyoub", "Muhammad Ayyoub", "محمد أيوب"),
    ("ar.muhammadjibreel", "Muhammad Jibreel", "محمد جبريل"),
    ("ar.aymanswoaid", "Ayman Sowaid", "أيمن سويد"),
];

/// Built-in translation list for the Settings page: `(id, English label)`; `""` = none.
pub const TRANSLATIONS: [(&str, &str); 12] = [
    ("", "None"),
    ("en.sahih", "English (Saheeh International)"),
    ("tr.diyanet", "Turkish (Diyanet İşleri)"),
    ("tr.vakfi", "Turkish (Diyanet Vakfı)"),
    ("en.pickthall", "English (Pickthall)"),
    ("en.yusufali", "English (Yusuf Ali)"),
    ("fr.hamidullah", "French (Hamidullah)"),
    ("de.bubenheim", "German (Bubenheim & Elyas)"),
    ("es.cortes", "Spanish (Cortes)"),
    ("id.indonesian", "Indonesian"),
    ("ur.jalandhry", "Urdu (Jalandhry)"),
    ("ru.kuliev", "Russian (Kuliev)"),
];

/// Default translation.
pub const DEFAULT_TRANSLATION: &str = "en.sahih";

/// Audio cache caps of the `quran.cacheMb` setting, in MB (0 = unlimited).
pub const CACHE_CHOICES_MB: [u64; 6] = [250, 500, 1024, 2048, 5120, 0];

/// Current reciter id.
pub fn reciter() -> String {
    let r = kinora_shell_core::settings::get_str(keys::RECITER, DEFAULT_RECITER);
    if r.trim().is_empty() {
        DEFAULT_RECITER.to_owned()
    } else {
        r
    }
}

/// Current translation id (`""` = none).
pub fn translation() -> String {
    kinora_shell_core::settings::get_str(keys::TRANSLATION, DEFAULT_TRANSLATION)
}

/// Choose the reciter (saved; the player switches at once). Keeps the Settings choice in sync.
pub fn set_reciter(id: &str) {
    use kinora_shell_core::settings;
    settings::set_str(keys::RECITER, id);
    if let Some(i) = RECITERS.iter().position(|r| r.0 == id) {
        settings::set_int(keys::RECITER_IDX, i as i32);
    }
    player().apply_settings();
}

/// Choose the translation (`""` = none). Keeps the Settings choice in sync.
pub fn set_translation(id: &str) {
    use kinora_shell_core::settings;
    settings::set_str(keys::TRANSLATION, id);
    if let Some(i) = TRANSLATIONS.iter().position(|r| r.0 == id) {
        settings::set_int(keys::TRANSLATION_IDX, i as i32);
    }
    player().apply_settings();
}

/// Audio cache cap in bytes (0 = unlimited).
pub fn cache_cap_bytes() -> u64 {
    let i = kinora_shell_core::settings::get_int(keys::CACHE_MB, 2).clamp(0, CACHE_CHOICES_MB.len() as i32 - 1) as usize;
    CACHE_CHOICES_MB[i] * 1024 * 1024
}

/// Map a `services::open_tool` id to a player command: `"quran-play"`, `"quran-pause"`,
/// `"quran-toggle"`, `"quran-next"`, `"quran-prev"`, `"quran-stop"`. Returns false for other ids
/// (so the app can try its own tools). Any thread.
pub fn handle_open_tool(id: &str) -> bool {
    match id.strip_prefix("quran-") {
        Some(cmd @ ("play" | "pause" | "toggle" | "next" | "prev" | "stop")) => player().command(cmd),
        _ => false,
    }
}

/// Shell-thread modules of this crate (`runtime::spawn_with`).
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(QuranModule::default())]
}

/// Lower the calling worker thread to background priority (I/O and CPU).
#[cfg(not(windows))]
pub(crate) fn background_thread() {}

/// Lower the calling worker thread to background priority (I/O and CPU).
#[cfg(windows)]
pub(crate) fn background_thread() {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}
