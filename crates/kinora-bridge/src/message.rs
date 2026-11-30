//! The bridge protocol (version [`VERSION`]) and its strict validation.
//!
//! Every request is one JSON object `{"v": 1, "id": "<1–64 of A-Z a-z 0-9 _ ->", "type": …, …}`
//! with exactly the fields of its type (unknown fields are refused). Every answer is
//! `{"v": 1, "id": …, "ok": true, …}` or `{"v": 1, "id": …, "ok": false, "error": "<code>",
//! "message": "<English>"}`.
//!
//! | type | fields | answer |
//! |---|---|---|
//! | `ping` | – | `running`, `version`, `ai` (a provider is set up), `ocr_arabic` |
//! | `download` | `url`, `referrer`?, `filename`?, `cookies`? (must be `false`) | – |
//! | `download_video` | `page_url` | – |
//! | `play_audio` | `page_url` | – (Kinora plays the page's audio: "Listen in Kinora") |
//! | `ocr` | `image_data_url` \| `image_url`, `copy`? | `text`, `arabic_missing` |
//! | `screenshot` | `png_data_url` (PNG or JPEG), `title`, `open`? | `name` |
//! | `ai` | `action` (summarize / translate / explain), `text`, `lang` | `text`, `model` |
//! | `save_note` | `title`, `text`, `url`? | `name` |
//! | `add_task` | `text` | – |
//! | `send_to_phone` | `url` \| `text` | – |
//! | `get_config` | – | `rev`, `config` (the extension's settings, see [`crate::config`]) |
//! | `wait_config` | `rev` | `rev`, `changed`, `config` — answered when the settings revision differs from `rev`, else after [`WAIT_MAX_SECS`] (long poll on a `connectNative` port: Kinora's push channel) |
//! | `report_state` | `client`, `browser`, `version`, `missing` (permissions / origins the enabled features still need) | – |
//! | `report_usage` | `client`, `day` (`YYYY-MM-DD`), `sites` (`{host: seconds}`, only the user's distracting / limited sites) | – |
//! | `open_settings` | – | – (Kinora opens Settings → Browser) |
//!
//! New types are additive: an older Kinora answers an unknown type with `bad_request`.
//! `get_config`, `wait_config`, `report_state` and `report_usage` are *passive*
//! ([`Kind::is_passive`]): the native host never starts Kinora for them.
//!
//! Nothing in a request is ever executed or used as a file path: URLs go to the download
//! manager as data, page text only to the AI provider the user chose (and only for `ai`).
//! Usage reports stay on this PC (Kinora's data folder).

use serde_json::{json, Map, Value};

use crate::b64;

/// Protocol version.
pub const VERSION: u64 = 1;

/// Longest URL.
pub const MAX_URL: usize = 8192;
/// Longest title / file name.
pub const MAX_TITLE: usize = 300;
/// Longest file name suggestion.
pub const MAX_FILENAME: usize = 255;
/// Longest text for the AI (characters).
pub const MAX_AI_TEXT: usize = 100_000;
/// Longest note (characters).
pub const MAX_NOTE_TEXT: usize = 200_000;
/// Longest task text accepted (characters; the task list keeps [`TASK_KEEP`]).
pub const MAX_TASK: usize = 1000;
/// Characters of a task that are kept.
pub const TASK_KEEP: usize = 200;
/// Longest text sent to the phone (characters).
pub const MAX_PHONE_TEXT: usize = 100_000;
/// Longest image `data:` URL for OCR (bytes).
pub const MAX_IMAGE_DATA_URL: usize = 30 * 1024 * 1024;
/// Longest screenshot `data:` URL (bytes; fits in [`crate::frame::MAX_IN`] with the JSON around it).
pub const MAX_SHOT_DATA_URL: usize = 46 * 1024 * 1024;
/// Longest language tag.
pub const MAX_LANG: usize = 35;
/// Longest request id.
pub const MAX_ID: usize = 64;
/// Longest wait of a `wait_config` long poll (seconds).
pub const WAIT_MAX_SECS: u64 = 25;
/// Most sites in one usage report.
pub const MAX_USAGE_SITES: usize = 300;
/// Most seconds per site and day.
pub const MAX_DAY_SECS: u32 = 86_400;
/// Most entries in `missing`.
pub const MAX_MISSING: usize = 64;
/// Longest host name.
pub const MAX_HOST: usize = 253;

/// What the extension reports about itself (`report_state`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtState {
    /// Random id of this extension install (one per browser profile).
    pub client: String,
    /// `chrome`, `edge`, … (short id).
    pub browser: String,
    /// Extension version.
    pub version: String,
    /// Permissions / origins the features turned on in Kinora still need in this browser
    /// (`webRequest`, `tabs`, `*://*.youtube.com/*`, …).
    pub missing: Vec<String>,
}

/// Time on the user's distracting / limited sites for one day (`report_usage`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Usage {
    /// Random id of this extension install.
    pub client: String,
    /// Local day `YYYY-MM-DD`.
    pub day: String,
    /// `(host, seconds)`, sorted by host, no duplicates.
    pub sites: Vec<(String, u32)>,
}

/// What the AI should do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiAction {
    /// Summarize the page / selection.
    Summarize,
    /// Translate the selection into `lang`.
    Translate,
    /// Explain the selection.
    Explain,
}

impl AiAction {
    /// Wire name.
    pub fn id(self) -> &'static str {
        match self {
            AiAction::Summarize => "summarize",
            AiAction::Translate => "translate",
            AiAction::Explain => "explain",
        }
    }
    fn from_id(s: &str) -> Option<AiAction> {
        [AiAction::Summarize, AiAction::Translate, AiAction::Explain].into_iter().find(|a| a.id() == s)
    }
}

/// Where the OCR image comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageSource {
    /// `data:image/…;base64,…` (validated, not decoded yet).
    DataUrl(String),
    /// `http(s)://` URL Kinora downloads itself (public addresses only).
    Url(String),
}

/// What goes to the phone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PhonePayload {
    /// A web address.
    Url(String),
    /// Plain text.
    Text(String),
}

/// A validated request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Connection check.
    Ping,
    /// Hand a link to Kinora's download manager.
    Download {
        /// `http(s)` URL.
        url: String,
        /// Page the link was on.
        referrer: Option<String>,
        /// Suggested file name (no folders).
        filename: Option<String>,
    },
    /// Find and download the video of a page (Kinora's video downloader).
    DownloadVideo {
        /// The page.
        page_url: String,
    },
    /// Play a page's audio in Kinora.
    PlayAudio {
        /// The page.
        page_url: String,
    },
    /// Text recognition.
    Ocr {
        /// The image.
        image: ImageSource,
        /// Also put the text on the clipboard.
        copy: bool,
    },
    /// Save (and optionally open) a screenshot.
    Screenshot {
        /// PNG or JPEG `data:` URL (validated, not decoded).
        data_url: String,
        /// Page title (file name).
        title: String,
        /// Open it in Kinora's screenshot editor after saving.
        open: bool,
    },
    /// AI action on text.
    Ai {
        /// What to do.
        action: AiAction,
        /// The text.
        text: String,
        /// Answer language (BCP 47, `""` = Kinora's setting).
        lang: String,
    },
    /// New quick note.
    SaveNote {
        /// Title.
        title: String,
        /// Body.
        text: String,
        /// Source page.
        url: Option<String>,
    },
    /// New task.
    AddTask {
        /// Text (at most [`TASK_KEEP`] characters kept).
        text: String,
    },
    /// Send a link / text to the phone (Send to phone).
    SendToPhone(PhonePayload),
    /// The extension's settings.
    GetConfig,
    /// Long poll for a settings change after revision `rev`.
    WaitConfig {
        /// Revision the extension has.
        rev: u64,
    },
    /// The extension's permissions state.
    ReportState(ExtState),
    /// Time per site for one day.
    ReportUsage(Usage),
    /// Open Settings → Browser in Kinora.
    OpenSettings,
}

impl Kind {
    /// Passive requests never start Kinora (the extension polls / reports in the background).
    pub fn is_passive(&self) -> bool {
        matches!(self, Kind::GetConfig | Kind::WaitConfig { .. } | Kind::ReportState(_) | Kind::ReportUsage(_))
    }
}

/// A site host name: lowercase `a-z 0-9 . -`, at least one dot, labels of 1–63 characters that
/// do not start or end with `-`, at most [`MAX_HOST`] characters.
pub fn valid_host(s: &str) -> bool {
    s.len() <= MAX_HOST
        && s.contains('.')
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        && s.split('.').all(|l| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-'))
}

/// `YYYY-MM-DD` with a plausible date (years 2000–2100).
pub fn valid_day(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let num = |r: std::ops::Range<usize>| s.get(r).filter(|p| p.bytes().all(|c| c.is_ascii_digit())).and_then(|p| p.parse::<u32>().ok());
    matches!((num(0..4), num(5..7), num(8..10)), (Some(y), Some(m), Some(d)) if (2000..=2100).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d))
}

/// A permission or match-pattern origin as Chrome names it (`webRequest`, `*://*.youtube.com/*`).
fn valid_permission(s: &str) -> bool {
    !s.is_empty() && s.len() <= 100 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"*:/._-".contains(&b))
}

/// Random install id: 8–40 of `A-Z a-z 0-9 _ -`.
fn valid_client(s: &str) -> bool {
    (8..=40).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// A validated request with its id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// Echoed in the answer.
    pub id: String,
    /// What to do.
    pub kind: Kind,
}

/// A refused request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invalid {
    /// The id when it could be read (else the answer has `"id": null`).
    pub id: Option<String>,
    /// Error code (`bad_request`, `unsupported_version`, `too_large`).
    pub code: &'static str,
    /// English detail.
    pub message: String,
}

impl Invalid {
    /// The error answer.
    pub fn response(&self) -> Value {
        error(self.id.as_deref(), self.code, &self.message)
    }
}

type Obj = Map<String, Value>;

fn bad(id: &Option<String>, msg: impl Into<String>) -> Invalid {
    Invalid { id: id.clone(), code: "bad_request", message: msg.into() }
}

fn valid_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_ID && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `http(s)://host…`, no whitespace / control characters, at most [`MAX_URL`] bytes.
pub fn valid_web_url(s: &str) -> bool {
    if s.len() > MAX_URL || s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let lower = s.get(..8).unwrap_or(s).to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &s[8..]
    } else if lower.starts_with("http://") {
        &s[7..]
    } else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or("");
    !host.is_empty() && !host.starts_with(':') && !s.contains('\\')
}

/// Host (no port, no brackets) of a URL accepted by [`valid_web_url`].
pub fn url_host(s: &str) -> Option<String> {
    let rest = s.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let hostport = authority.rsplit('@').next()?;
    let host = if let Some(v6) = hostport.strip_prefix('[') {
        v6.split(']').next()?
    } else {
        hostport.rsplit_once(':').map(|(h, p)| if p.bytes().all(|b| b.is_ascii_digit()) { h } else { hostport }).unwrap_or(hostport)
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// Plain text: no NUL and no control characters except tab / CR / LF.
fn valid_text(s: &str) -> bool {
    !s.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
}

/// Single line: no control characters at all.
fn valid_line(s: &str) -> bool {
    !s.chars().any(char::is_control)
}

struct Fields<'a> {
    o: &'a Obj,
    id: &'a Option<String>,
}

impl<'a> Fields<'a> {
    fn only(&self, allowed: &[&str]) -> Result<(), Invalid> {
        for k in self.o.keys() {
            if !matches!(k.as_str(), "v" | "id" | "type") && !allowed.contains(&k.as_str()) {
                return Err(bad(self.id, format!("unknown field \"{}\"", k.chars().take(40).collect::<String>())));
            }
        }
        Ok(())
    }
    fn opt_str(&self, k: &str) -> Result<Option<&'a str>, Invalid> {
        match self.o.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s)),
            Some(_) => Err(bad(self.id, format!("\"{k}\" must be a string"))),
        }
    }
    fn str(&self, k: &str) -> Result<&'a str, Invalid> {
        self.opt_str(k)?.ok_or_else(|| bad(self.id, format!("\"{k}\" is missing")))
    }
    fn opt_bool(&self, k: &str) -> Result<Option<bool>, Invalid> {
        match self.o.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(_) => Err(bad(self.id, format!("\"{k}\" must be true or false"))),
        }
    }
    fn url(&self, k: &str) -> Result<String, Invalid> {
        let s = self.str(k)?;
        if !valid_web_url(s) {
            return Err(bad(self.id, format!("\"{k}\" must be an http(s) address")));
        }
        Ok(s.to_owned())
    }
    fn opt_url(&self, k: &str) -> Result<Option<String>, Invalid> {
        match self.opt_str(k)? {
            None | Some("") => Ok(None),
            Some(_) => self.url(k).map(Some),
        }
    }
    /// Text of at most `max` characters (`line`: single line), optionally required non-empty.
    fn text(&self, k: &str, max: usize, line: bool, required: bool) -> Result<String, Invalid> {
        let s = self.opt_str(k)?.unwrap_or("");
        if s.chars().count() > max {
            return Err(Invalid { id: self.id.clone(), code: "too_large", message: format!("\"{k}\" is longer than {max} characters") });
        }
        if !(if line { valid_line(s) } else { valid_text(s) }) {
            return Err(bad(self.id, format!("\"{k}\" contains control characters")));
        }
        if required && s.trim().is_empty() {
            return Err(bad(self.id, format!("\"{k}\" is empty")));
        }
        Ok(s.to_owned())
    }
    fn data_url(&self, k: &str, max: usize, mimes: &[&str]) -> Result<String, Invalid> {
        let s = self.str(k)?;
        if s.len() > max {
            return Err(Invalid { id: self.id.clone(), code: "too_large", message: format!("\"{k}\" is larger than {} MB", max / (1024 * 1024)) });
        }
        if b64::split_data_url(s, mimes).is_none() {
            return Err(bad(self.id, format!("\"{k}\" must be a base64 data URL of type {}", mimes.join(", "))));
        }
        Ok(s.to_owned())
    }
}

impl Request {
    /// Validate a decoded message.
    pub fn parse(v: &Value) -> Result<Request, Invalid> {
        let none = None;
        let Some(o) = v.as_object() else { return Err(bad(&none, "a message must be a JSON object")) };
        let id = match o.get("id") {
            Some(Value::String(s)) if valid_id(s) => Some(s.clone()),
            _ => return Err(bad(&none, "\"id\" must be 1–64 characters of A-Z, a-z, 0-9, _ or -")),
        };
        match o.get("v").and_then(Value::as_u64) {
            Some(VERSION) => {}
            Some(n) if n > VERSION => {
                return Err(Invalid { id, code: "unsupported_version", message: format!("protocol version {n} is newer than Kinora's ({VERSION}); update Kinora") })
            }
            _ => return Err(bad(&id, "\"v\" must be 1")),
        }
        let f = Fields { o, id: &id };
        let ty = f.str("type")?;
        let kind = match ty {
            "ping" => {
                f.only(&[])?;
                Kind::Ping
            }
            "download" => {
                f.only(&["url", "referrer", "filename", "cookies"])?;
                if f.opt_bool("cookies")? == Some(true) {
                    return Err(bad(&id, "cookies are never passed to Kinora"));
                }
                let filename = f.text("filename", MAX_FILENAME, true, false)?;
                if filename.contains(['/', '\\', ':']) || filename == "." || filename == ".." {
                    return Err(bad(&id, "\"filename\" must be a plain file name"));
                }
                Kind::Download { url: f.url("url")?, referrer: f.opt_url("referrer")?, filename: (!filename.trim().is_empty()).then_some(filename) }
            }
            "download_video" => {
                f.only(&["page_url"])?;
                Kind::DownloadVideo { page_url: f.url("page_url")? }
            }
            "play_audio" => {
                f.only(&["page_url"])?;
                Kind::PlayAudio { page_url: f.url("page_url")? }
            }
            "ocr" => {
                f.only(&["image_data_url", "image_url", "copy"])?;
                let image = match (f.opt_str("image_data_url")?, f.opt_str("image_url")?) {
                    (Some(_), None) => ImageSource::DataUrl(f.data_url("image_data_url", MAX_IMAGE_DATA_URL, b64::IMAGE_MIMES)?),
                    (None, Some(_)) => ImageSource::Url(f.url("image_url")?),
                    _ => return Err(bad(&id, "give exactly one of \"image_data_url\" and \"image_url\"")),
                };
                Kind::Ocr { image, copy: f.opt_bool("copy")?.unwrap_or(false) }
            }
            "screenshot" => {
                f.only(&["png_data_url", "title", "open"])?;
                Kind::Screenshot {
                    data_url: f.data_url("png_data_url", MAX_SHOT_DATA_URL, &["image/png", "image/jpeg"])?,
                    title: f.text("title", MAX_TITLE, true, false)?,
                    open: f.opt_bool("open")?.unwrap_or(false),
                }
            }
            "ai" => {
                f.only(&["action", "text", "lang"])?;
                let action = AiAction::from_id(f.str("action")?).ok_or_else(|| bad(&id, "\"action\" must be summarize, translate or explain"))?;
                let lang = f.text("lang", MAX_LANG, true, false)?;
                if !lang.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                    return Err(bad(&id, "\"lang\" must be a language tag like \"ar\" or \"en-US\""));
                }
                Kind::Ai { action, text: f.text("text", MAX_AI_TEXT, false, true)?, lang }
            }
            "save_note" => {
                f.only(&["title", "text", "url"])?;
                let title = f.text("title", MAX_TITLE, true, false)?;
                let text = f.text("text", MAX_NOTE_TEXT, false, false)?;
                if title.trim().is_empty() && text.trim().is_empty() {
                    return Err(bad(&id, "the note is empty"));
                }
                Kind::SaveNote { title, text, url: f.opt_url("url")? }
            }
            "add_task" => {
                f.only(&["text"])?;
                Kind::AddTask { text: f.text("text", MAX_TASK, false, true)? }
            }
            "send_to_phone" => {
                f.only(&["url", "text"])?;
                match (f.opt_str("url")?, f.opt_str("text")?) {
                    (Some(_), None) => Kind::SendToPhone(PhonePayload::Url(f.url("url")?)),
                    (None, Some(_)) => Kind::SendToPhone(PhonePayload::Text(f.text("text", MAX_PHONE_TEXT, false, true)?)),
                    _ => return Err(bad(&id, "give exactly one of \"url\" and \"text\"")),
                }
            }
            "get_config" => {
                f.only(&[])?;
                Kind::GetConfig
            }
            "open_settings" => {
                f.only(&[])?;
                Kind::OpenSettings
            }
            "wait_config" => {
                f.only(&["rev"])?;
                match o.get("rev").and_then(Value::as_u64) {
                    Some(rev) if rev <= (1u64 << 53) => Kind::WaitConfig { rev },
                    _ => return Err(bad(&id, "\"rev\" must be a whole number")),
                }
            }
            "report_state" => {
                f.only(&["client", "browser", "version", "missing"])?;
                let client = f.str("client")?;
                if !valid_client(client) {
                    return Err(bad(&id, "\"client\" must be 8–40 characters of A-Z, a-z, 0-9, _ or -"));
                }
                let browser = f.text("browser", 20, true, false)?;
                if !browser.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                    return Err(bad(&id, "\"browser\" must be a short name like \"chrome\""));
                }
                let version = f.text("version", 32, true, false)?;
                if !version.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') {
                    return Err(bad(&id, "\"version\" must be a version number"));
                }
                let missing = match o.get("missing") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(Value::Array(a)) if a.len() <= MAX_MISSING => {
                        let mut v = Vec::with_capacity(a.len());
                        for p in a {
                            match p.as_str() {
                                Some(s) if valid_permission(s) => {
                                    if !v.iter().any(|x| x == s) {
                                        v.push(s.to_owned())
                                    }
                                }
                                _ => return Err(bad(&id, "\"missing\" holds permission names only")),
                            }
                        }
                        v
                    }
                    Some(_) => return Err(bad(&id, format!("\"missing\" must be a list of at most {MAX_MISSING} permission names"))),
                };
                Kind::ReportState(ExtState { client: client.to_owned(), browser: browser.to_ascii_lowercase(), version, missing })
            }
            "report_usage" => {
                f.only(&["client", "day", "sites"])?;
                let client = f.str("client")?;
                if !valid_client(client) {
                    return Err(bad(&id, "\"client\" must be 8–40 characters of A-Z, a-z, 0-9, _ or -"));
                }
                let day = f.str("day")?;
                if !valid_day(day) {
                    return Err(bad(&id, "\"day\" must be a date like 2026-11-28"));
                }
                let Some(Value::Object(m)) = o.get("sites") else { return Err(bad(&id, "\"sites\" must be an object of host: seconds")) };
                if m.len() > MAX_USAGE_SITES {
                    return Err(Invalid { id: id.clone(), code: "too_large", message: format!("at most {MAX_USAGE_SITES} sites per report") });
                }
                let mut sites = Vec::with_capacity(m.len());
                for (host, secs) in m {
                    if !valid_host(host) {
                        return Err(bad(&id, format!("\"{}\" is not a site name", host.chars().take(40).collect::<String>())));
                    }
                    match secs.as_u64() {
                        Some(s) if s <= MAX_DAY_SECS as u64 => sites.push((host.clone(), s as u32)),
                        _ => return Err(bad(&id, format!("seconds must be a whole number from 0 to {MAX_DAY_SECS}"))),
                    }
                }
                sites.sort();
                Kind::ReportUsage(Usage { client: client.to_owned(), day: day.to_owned(), sites })
            }
            other => return Err(bad(&id, format!("unknown type \"{}\"", other.chars().take(40).collect::<String>()))),
        };
        Ok(Request { id: id.unwrap_or_default(), kind })
    }

    /// Wire name of the type.
    pub fn type_name(&self) -> &'static str {
        match &self.kind {
            Kind::Ping => "ping",
            Kind::Download { .. } => "download",
            Kind::DownloadVideo { .. } => "download_video",
            Kind::PlayAudio { .. } => "play_audio",
            Kind::Ocr { .. } => "ocr",
            Kind::Screenshot { .. } => "screenshot",
            Kind::Ai { .. } => "ai",
            Kind::SaveNote { .. } => "save_note",
            Kind::AddTask { .. } => "add_task",
            Kind::SendToPhone(_) => "send_to_phone",
            Kind::GetConfig => "get_config",
            Kind::WaitConfig { .. } => "wait_config",
            Kind::ReportState(_) => "report_state",
            Kind::ReportUsage(_) => "report_usage",
            Kind::OpenSettings => "open_settings",
        }
    }

    /// Canonical JSON (only the validated fields): what the native host forwards to Kinora.
    pub fn to_json(&self) -> Value {
        let mut o = json!({"v": VERSION, "id": self.id, "type": self.type_name()});
        let m = o.as_object_mut().expect("object");
        let mut put = |k: &str, v: Value| {
            m.insert(k.to_owned(), v);
        };
        match &self.kind {
            Kind::Ping => {}
            Kind::Download { url, referrer, filename } => {
                put("url", url.as_str().into());
                if let Some(r) = referrer {
                    put("referrer", r.as_str().into());
                }
                if let Some(f) = filename {
                    put("filename", f.as_str().into());
                }
            }
            Kind::DownloadVideo { page_url } | Kind::PlayAudio { page_url } => put("page_url", page_url.as_str().into()),
            Kind::Ocr { image, copy } => {
                match image {
                    ImageSource::DataUrl(d) => put("image_data_url", d.as_str().into()),
                    ImageSource::Url(u) => put("image_url", u.as_str().into()),
                }
                put("copy", (*copy).into());
            }
            Kind::Screenshot { data_url, title, open } => {
                put("png_data_url", data_url.as_str().into());
                put("title", title.as_str().into());
                put("open", (*open).into());
            }
            Kind::Ai { action, text, lang } => {
                put("action", action.id().into());
                put("text", text.as_str().into());
                put("lang", lang.as_str().into());
            }
            Kind::SaveNote { title, text, url } => {
                put("title", title.as_str().into());
                put("text", text.as_str().into());
                if let Some(u) = url {
                    put("url", u.as_str().into());
                }
            }
            Kind::AddTask { text } => put("text", text.as_str().into()),
            Kind::SendToPhone(PhonePayload::Url(u)) => put("url", u.as_str().into()),
            Kind::SendToPhone(PhonePayload::Text(t)) => put("text", t.as_str().into()),
            Kind::GetConfig | Kind::OpenSettings => {}
            Kind::WaitConfig { rev } => put("rev", (*rev).into()),
            Kind::ReportState(s) => {
                put("client", s.client.as_str().into());
                put("browser", s.browser.as_str().into());
                put("version", s.version.as_str().into());
                put("missing", s.missing.clone().into());
            }
            Kind::ReportUsage(u) => {
                put("client", u.client.as_str().into());
                put("day", u.day.as_str().into());
                put("sites", Value::Object(u.sites.iter().map(|(h, s)| (h.clone(), Value::from(*s))).collect()));
            }
        }
        o
    }
}

/// `{"v":1,"id":…,"ok":true}` plus the fields of `extra` (an object).
pub fn ok(id: &str, extra: Value) -> Value {
    let mut o = json!({"v": VERSION, "id": id, "ok": true});
    if let (Some(m), Value::Object(e)) = (o.as_object_mut(), extra) {
        for (k, v) in e {
            if !matches!(k.as_str(), "v" | "id" | "ok") {
                m.insert(k, v);
            }
        }
    }
    o
}

/// Error answer.
pub fn error(id: Option<&str>, code: &str, message: &str) -> Value {
    json!({"v": VERSION, "id": id, "ok": false, "error": code, "message": message})
}

/// Make an answer fit in `max` bytes of JSON: a long `"text"` field is cut (on a character
/// boundary, `"truncated": true` added); anything else that is too large becomes a
/// `too_large` error.
pub fn fit(mut v: Value, max: usize) -> Value {
    let len = |v: &Value| serde_json::to_vec(v).map(|b| b.len()).unwrap_or(usize::MAX);
    let n = len(&v);
    if n <= max {
        return v;
    }
    let id = v.get("id").and_then(Value::as_str).map(str::to_owned);
    if let Some(text) = v.get("text").and_then(Value::as_str).map(str::to_owned) {
        // JSON escaping can grow text up to 6x (\uXXXX); cut by the measured overshoot, then
        // shrink until it fits.
        let mut keep = text.len().saturating_sub(n - max + 64);
        loop {
            while !text.is_char_boundary(keep) {
                keep -= 1;
            }
            v["text"] = Value::String(text[..keep].to_owned());
            v["truncated"] = Value::Bool(true);
            if len(&v) <= max || keep == 0 {
                break;
            }
            keep = keep.saturating_sub((len(&v) - max).max(1024));
        }
        if len(&v) <= max {
            return v;
        }
    }
    error(id.as_deref(), "too_large", "the answer is too large for the browser")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(v: Value) -> Result<Request, Invalid> {
        Request::parse(&v)
    }

    #[test]
    fn ping_and_envelope() {
        let r = req(json!({"v": 1, "id": "a-1_B", "type": "ping"})).unwrap();
        assert_eq!(r, Request { id: "a-1_B".into(), kind: Kind::Ping });
        assert_eq!(req(json!({"v": 1, "id": "x", "type": "ping", "extra": 1})).unwrap_err().code, "bad_request");
        assert_eq!(req(json!({"v": 2, "id": "x", "type": "ping"})).unwrap_err().code, "unsupported_version");
        assert_eq!(req(json!({"v": "1", "id": "x", "type": "ping"})).unwrap_err().code, "bad_request");
        assert_eq!(req(json!({"id": "x", "type": "ping"})).unwrap_err().code, "bad_request");
        assert_eq!(req(json!({"v": 1, "id": "", "type": "ping"})).unwrap_err().id, None);
        assert!(req(json!({"v": 1, "id": "a b", "type": "ping"})).is_err());
        assert!(req(json!({"v": 1, "id": "x".repeat(65), "type": "ping"})).is_err());
        assert!(req(json!({"v": 1, "id": 5, "type": "ping"})).is_err());
        assert!(req(json!([1, 2])).is_err());
        assert!(req(json!({"v": 1, "id": "x", "type": "rm -rf"})).is_err());
        assert!(req(json!({"v": 1, "id": "x"})).is_err());
    }

    #[test]
    fn urls() {
        for ok in ["https://example.com", "http://a.b/c?d=e#f", "HTTPS://EXAMPLE.COM/x", "https://user@host:8080/p", "https://[::1]/"] {
            assert!(valid_web_url(ok), "{ok}");
        }
        for bad in ["", "ftp://x", "file:///C:/Windows/win.ini", "javascript:alert(1)", "https://", "https:///x", "https://a b", "https://a\u{0}b", "https://x\\y", "data:image/png;base64,AA==", "chrome://settings"] {
            assert!(!valid_web_url(bad), "{bad}");
        }
        assert!(!valid_web_url(&format!("https://a/{}", "x".repeat(MAX_URL))));
        assert_eq!(url_host("https://User@Example.COM:8080/x").as_deref(), Some("example.com"));
        assert_eq!(url_host("http://[::1]:80/").as_deref(), Some("::1"));
        assert_eq!(url_host("http://10.0.0.1").as_deref(), Some("10.0.0.1"));
    }

    #[test]
    fn download() {
        let r = req(json!({"v": 1, "id": "d", "type": "download", "url": "https://x.org/a.zip", "referrer": "https://x.org/", "filename": "a.zip", "cookies": false})).unwrap();
        assert_eq!(r.kind, Kind::Download { url: "https://x.org/a.zip".into(), referrer: Some("https://x.org/".into()), filename: Some("a.zip".into()) });
        // canonical JSON re-validates to the same request
        assert_eq!(Request::parse(&r.to_json()).unwrap(), r);
        assert!(req(json!({"v": 1, "id": "d", "type": "download", "url": "https://x/a", "cookies": true})).is_err());
        assert!(req(json!({"v": 1, "id": "d", "type": "download", "url": "file:///C:/x"})).is_err());
        assert!(req(json!({"v": 1, "id": "d", "type": "download", "url": "https://x/a", "filename": "..\\evil.exe"})).is_err());
        assert!(req(json!({"v": 1, "id": "d", "type": "download", "url": "https://x/a", "filename": "C:evil"})).is_err());
        assert!(req(json!({"v": 1, "id": "d", "type": "download", "url": 7})).is_err());
        assert!(req(json!({"v": 1, "id": "d", "type": "download"})).is_err());
        let r = req(json!({"v": 1, "id": "d", "type": "download", "url": "https://x/a", "referrer": ""})).unwrap();
        assert_eq!(r.kind, Kind::Download { url: "https://x/a".into(), referrer: None, filename: None });
    }

    #[test]
    fn ocr_and_screenshot() {
        let r = req(json!({"v": 1, "id": "o", "type": "ocr", "image_data_url": "data:image/png;base64,iVBORw==", "copy": true})).unwrap();
        assert_eq!(r.kind, Kind::Ocr { image: ImageSource::DataUrl("data:image/png;base64,iVBORw==".into()), copy: true });
        assert_eq!(Request::parse(&r.to_json()).unwrap(), r);
        assert!(req(json!({"v": 1, "id": "o", "type": "ocr"})).is_err());
        assert!(req(json!({"v": 1, "id": "o", "type": "ocr", "image_url": "https://x/a.png", "image_data_url": "data:image/png;base64,AA=="})).is_err());
        assert!(req(json!({"v": 1, "id": "o", "type": "ocr", "image_data_url": "data:image/svg+xml;base64,AA=="})).is_err());
        assert!(req(json!({"v": 1, "id": "o", "type": "ocr", "image_url": "C:\\Users\\x.png"})).is_err());
        let big = format!("data:image/png;base64,{}", "A".repeat(MAX_IMAGE_DATA_URL));
        assert_eq!(req(json!({"v": 1, "id": "o", "type": "ocr", "image_data_url": big})).unwrap_err().code, "too_large");

        let r = req(json!({"v": 1, "id": "s", "type": "screenshot", "png_data_url": "data:image/jpeg;base64,/9j/", "title": "Page"})).unwrap();
        assert!(matches!(r.kind, Kind::Screenshot { open: false, .. }));
        assert!(req(json!({"v": 1, "id": "s", "type": "screenshot", "png_data_url": "data:image/gif;base64,AA==", "title": ""})).is_err());
        assert!(req(json!({"v": 1, "id": "s", "type": "screenshot", "png_data_url": "data:image/png;base64,AA==", "title": "a\nb"})).is_err());
    }

    #[test]
    fn ai_note_task_phone() {
        let r = req(json!({"v": 1, "id": "a", "type": "ai", "action": "translate", "text": "مرحبا بالعالم\n", "lang": "en-US"})).unwrap();
        assert_eq!(r.kind, Kind::Ai { action: AiAction::Translate, text: "مرحبا بالعالم\n".into(), lang: "en-US".into() });
        assert_eq!(Request::parse(&r.to_json()).unwrap(), r);
        assert!(req(json!({"v": 1, "id": "a", "type": "ai", "action": "run", "text": "x", "lang": ""})).is_err());
        assert!(req(json!({"v": 1, "id": "a", "type": "ai", "action": "explain", "text": "  ", "lang": ""})).is_err());
        assert!(req(json!({"v": 1, "id": "a", "type": "ai", "action": "explain", "text": "x", "lang": "en;rm"})).is_err());
        assert!(req(json!({"v": 1, "id": "a", "type": "ai", "action": "explain", "text": "a\u{0}b", "lang": ""})).is_err());
        assert_eq!(req(json!({"v": 1, "id": "a", "type": "ai", "action": "explain", "text": "x".repeat(MAX_AI_TEXT + 1), "lang": ""})).unwrap_err().code, "too_large");

        assert!(req(json!({"v": 1, "id": "n", "type": "save_note", "title": "T", "text": "", "url": "https://x"})).is_ok());
        assert!(req(json!({"v": 1, "id": "n", "type": "save_note", "title": " ", "text": ""})).is_err());
        assert!(req(json!({"v": 1, "id": "n", "type": "save_note", "title": "T", "text": "x", "url": "javascript:1"})).is_err());

        assert!(req(json!({"v": 1, "id": "t", "type": "add_task", "text": "Call Sam 17:30"})).is_ok());
        assert!(req(json!({"v": 1, "id": "t", "type": "add_task", "text": ""})).is_err());

        let r = req(json!({"v": 1, "id": "p", "type": "send_to_phone", "url": "https://x/y"})).unwrap();
        assert_eq!(r.kind, Kind::SendToPhone(PhonePayload::Url("https://x/y".into())));
        assert!(req(json!({"v": 1, "id": "p", "type": "send_to_phone", "url": "https://x", "text": "y"})).is_err());
        assert!(req(json!({"v": 1, "id": "p", "type": "send_to_phone"})).is_err());
        assert!(req(json!({"v": 1, "id": "p", "type": "send_to_phone", "text": "hello"})).is_ok());

        assert!(req(json!({"v": 1, "id": "y", "type": "play_audio", "page_url": "https://www.youtube.com/watch?v=x"})).is_ok());
        assert!(req(json!({"v": 1, "id": "y", "type": "download_video", "page_url": "about:blank"})).is_err());
    }

    #[test]
    fn config_messages() {
        let r = req(json!({"v": 1, "id": "c", "type": "get_config"})).unwrap();
        assert_eq!(r.kind, Kind::GetConfig);
        assert!(r.kind.is_passive());
        assert_eq!(Request::parse(&r.to_json()).unwrap(), r);
        assert!(req(json!({"v": 1, "id": "c", "type": "get_config", "rev": 1})).is_err());

        let r = req(json!({"v": 1, "id": "w", "type": "wait_config", "rev": 1764300000123u64})).unwrap();
        assert_eq!(r.kind, Kind::WaitConfig { rev: 1764300000123 });
        assert!(r.kind.is_passive());
        assert_eq!(Request::parse(&r.to_json()).unwrap(), r);
        for bad in [json!(-1), json!(1.5), json!("3"), json!(null), json!(1u64 << 60)] {
            assert!(req(json!({"v": 1, "id": "w", "type": "wait_config", "rev": bad})).is_err());
        }
        assert!(req(json!({"v": 1, "id": "w", "type": "wait_config"})).is_err());

        let r = req(json!({"v": 1, "id": "o", "type": "open_settings"})).unwrap();
        assert_eq!(r.kind, Kind::OpenSettings);
        assert!(!r.kind.is_passive(), "a click in the popup may start Kinora");
        assert!(!Kind::Ping.is_passive());
    }

    #[test]
    fn state_report() {
        let r = req(json!({"v": 1, "id": "s", "type": "report_state", "client": "abcDEF12_-", "browser": "Edge", "version": "0.2.0",
            "missing": ["webRequest", "*://*.youtube.com/*", "tabs", "tabs"]}))
        .unwrap();
        let Kind::ReportState(s) = &r.kind else { panic!() };
        assert_eq!(s.browser, "edge");
        assert_eq!(s.missing, vec!["webRequest", "*://*.youtube.com/*", "tabs"], "duplicates dropped");
        assert!(r.kind.is_passive());
        assert_eq!(Request::parse(&r.to_json()).unwrap(), r);
        let base = |k: &str, v: Value| {
            let mut m = json!({"v": 1, "id": "s", "type": "report_state", "client": "abcdefgh", "browser": "chrome", "version": "1.0"});
            m[k] = v;
            req(m)
        };
        assert!(base("missing", json!([])).is_ok());
        assert!(base("client", json!("short")).is_err());
        assert!(base("client", json!("has space x")).is_err());
        assert!(base("browser", json!("chrome<script>")).is_err());
        assert!(base("version", json!("1.0; rm")).is_err());
        assert!(base("missing", json!(["<all_urls> x"])).is_err());
        assert!(base("missing", json!([1])).is_err());
        assert!(base("missing", json!("tabs")).is_err());
        assert!(base("missing", Value::Array(vec![json!("tabs"); MAX_MISSING + 1])).is_err());
        assert!(base("extra", json!(1)).is_err());
    }

    #[test]
    fn usage_report() {
        let r = req(json!({"v": 1, "id": "u", "type": "report_usage", "client": "abcdefgh", "day": "2026-11-28",
            "sites": {"youtube.com": 3600, "m.tiktok.com": 0, "x.com": 86400}}))
        .unwrap();
        let Kind::ReportUsage(u) = &r.kind else { panic!() };
        assert_eq!(u.sites, vec![("m.tiktok.com".into(), 0), ("x.com".into(), 86400), ("youtube.com".into(), 3600)]);
        assert_eq!(Request::parse(&r.to_json()).unwrap(), r);
        let base = |day: Value, sites: Value| req(json!({"v": 1, "id": "u", "type": "report_usage", "client": "abcdefgh", "day": day, "sites": sites}));
        assert!(base(json!("2026-11-28"), json!({})).is_ok());
        for d in ["2026-13-01", "2026-1-01", "26-11-28", "2026/11/28", "1999-01-01", "2026-11-28x", "２０２６-11-28"] {
            assert!(base(json!(d), json!({})).is_err(), "{d}");
        }
        for s in [json!({"YouTube.com": 1}), json!({"localhost": 1}), json!({"a..b": 1}), json!({"-a.com": 1}), json!({"a.com/x": 1}), json!({"a.com": -1}), json!({"a.com": 86401}), json!({"a.com": 1.5}), json!({"a.com": "60"}), json!([1])] {
            assert!(base(json!("2026-11-28"), s.clone()).is_err(), "{s}");
        }
        let many: serde_json::Map<String, Value> = (0..=MAX_USAGE_SITES).map(|i| (format!("s{i}.com"), json!(1))).collect();
        assert_eq!(base(json!("2026-11-28"), Value::Object(many)).unwrap_err().code, "too_large");
        assert!(valid_host("xn--mgbh0fb.example"));
        assert!(!valid_host(&format!("{}.com", "a".repeat(64))));
    }

    #[test]
    fn answers_fit() {
        let a = ok("i", json!({"text": "hi", "ok": false, "id": "evil"}));
        assert_eq!(a, json!({"v": 1, "id": "i", "ok": true, "text": "hi"}));
        let long = "ع".repeat(800_000); // 1.6 MB of UTF-8
        let v = fit(ok("i", json!({"text": long})), crate::frame::MAX_OUT);
        assert!(serde_json::to_vec(&v).unwrap().len() <= crate::frame::MAX_OUT);
        assert_eq!(v["truncated"], true);
        assert!(v["text"].as_str().unwrap().len() > 900_000);
        let ctrl = "\u{1}".repeat(400_000); // escapes to \u0001 (6x)
        let v = fit(ok("i", json!({"text": ctrl})), crate::frame::MAX_OUT);
        assert!(serde_json::to_vec(&v).unwrap().len() <= crate::frame::MAX_OUT);
        let v = fit(ok("i", json!({"blob": "x".repeat(2_000_000)})), crate::frame::MAX_OUT);
        assert_eq!(v["error"], "too_large");
        assert_eq!(v["id"], "i");
    }
}
