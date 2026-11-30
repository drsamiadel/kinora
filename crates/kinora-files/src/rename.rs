//! Bulk renamer.
//!
//! * [`Rule`]s run in order on the name without its extension (the [`Rule::Extension`] rule
//!   changes the extension; folders have none). Everything works on `char`s, never bytes, so
//!   Arabic names (and their diacritics, bidi marks, Arabic-Indic digits) are safe.
//! * [`preview`] gives one [`Row`] per item: old → new name and a [`Status`]; invalid Windows
//!   names and collisions (inside the batch, or with a file already on disk) are flagged and
//!   block [`apply`].
//! * [`apply`] renames in two phases (each file to a temporary name, then to its final name), so
//!   swaps like `a → b, b → a` work; items inside renamed folders go first. A failure rolls the
//!   whole stage back. Every applied batch goes to the journal (`data_dir()\rename-journal.json`)
//!   and [`undo_last`] reverses the last one.
//! * Rule lists can be saved as named [`Preset`]s (`data_dir()\rename-presets.json`).

use std::collections::{HashMap, HashSet};
use std::io::BufReader;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime};
use parking_lot::Mutex;
use regex::{NoExpand, Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

use crate::fsx::{self, file_name, split_name};

// ---- rules -------------------------------------------------------------------------------------

/// Where inserted text (numbers, dates, text) goes.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    /// Before the name.
    Prefix,
    /// After the name (before the extension).
    Suffix,
    /// At a character position (negative: from the end).
    At(i32),
}

/// Case change.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CaseMode {
    /// all lower case
    Lower,
    /// ALL UPPER CASE
    Upper,
    /// Every Word Capitalized
    Title,
    /// First letter only
    Sentence,
}

/// What [`Rule::Remove`] removes.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RemoveMode {
    /// The first n characters.
    First(u32),
    /// The last n characters.
    Last(u32),
    /// Every character that is in this text.
    Chars(String),
    /// Digits (Western and Arabic-Indic).
    Digits,
    /// Text in brackets: `(…)`, `[…]`, `{…}`.
    Brackets,
    /// Accents (é → e) and Arabic diacritics (tashkeel) + tatweel. Hamza / madda are letters
    /// and are kept.
    Marks,
}

/// Which date [`Rule::Date`] uses.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DateSource {
    /// Date taken from the photo's EXIF data (modified date when there is none).
    Taken,
    /// File modified date.
    Modified,
    /// File created date.
    Created,
}

/// Extension change.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExtMode {
    /// `.JPG` → `.jpg`
    Lower,
    /// `.jpg` → `.JPG`
    Upper,
    /// New extension (empty = remove).
    Set(String),
    /// No extension.
    Remove,
}

/// One step of the pipeline (fields are described on the variants).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "rule", rename_all = "snake_case")]
#[allow(missing_docs)]
pub enum Rule {
    /// Replace text (or a regular expression; `$1` in `with` refers to groups).
    Replace { find: String, with: String, regex: bool, case_sensitive: bool },
    /// Insert fixed text.
    Insert { text: String, at: Place },
    /// Counter: `start`, `start + step`, … zero-padded to `pad` digits.
    Number { start: i64, step: i64, pad: u32, at: Place, sep: String, arabic_digits: bool },
    /// Change case.
    Case { mode: CaseMode },
    /// Remove characters.
    Remove { what: RemoveMode },
    /// A date formatted with `YYYY YY MM DD hh mm ss`.
    Date { source: DateSource, format: String, at: Place, sep: String },
    /// Trim spaces at both ends and invisible direction marks; optionally collapse runs of spaces.
    Trim { collapse: bool },
    /// Change the extension.
    Extension { mode: ExtMode },
}

impl Rule {
    /// English name of the rule kind (translate with `tr`).
    pub fn label(&self) -> &'static str {
        match self {
            Rule::Replace { .. } => "Replace text",
            Rule::Insert { .. } => "Insert text",
            Rule::Number { .. } => "Numbering",
            Rule::Case { .. } => "Change case",
            Rule::Remove { .. } => "Remove characters",
            Rule::Date { .. } => "Date",
            Rule::Trim { .. } => "Trim spaces",
            Rule::Extension { .. } => "Extension",
        }
    }

    /// A fresh rule of every kind, in the "Add rule" order.
    pub fn templates() -> Vec<Rule> {
        vec![
            Rule::Replace { find: String::new(), with: String::new(), regex: false, case_sensitive: false },
            Rule::Insert { text: String::new(), at: Place::Prefix },
            Rule::Number { start: 1, step: 1, pad: 3, at: Place::Suffix, sep: " ".into(), arabic_digits: false },
            Rule::Case { mode: CaseMode::Lower },
            Rule::Remove { what: RemoveMode::First(1) },
            Rule::Date { source: DateSource::Taken, format: "YYYY-MM-DD".into(), at: Place::Prefix, sep: " ".into() },
            Rule::Trim { collapse: true },
            Rule::Extension { mode: ExtMode::Lower },
        ]
    }
}

/// A rule that cannot run (bad regular expression).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleError {
    /// Index of the rule.
    pub index: usize,
    /// Message from the regex parser (English).
    pub message: String,
}

enum Step<'a> {
    Replace(Regex, &'a str, bool),
    Other(&'a Rule),
}

fn compile(rules: &[Rule]) -> Result<Vec<Step<'_>>, RuleError> {
    rules
        .iter()
        .enumerate()
        .filter_map(|(index, r)| match r {
            Rule::Replace { find, with, regex, case_sensitive } => {
                if find.is_empty() {
                    return None;
                }
                let pat = if *regex { find.clone() } else { regex::escape(find) };
                Some(
                    RegexBuilder::new(&pat)
                        .case_insensitive(!case_sensitive)
                        .build()
                        .map(|re| Step::Replace(re, with.as_str(), !regex))
                        .map_err(|e| RuleError { index, message: e.to_string() }),
                )
            }
            r => Some(Ok(Step::Other(r))),
        })
        .collect()
}

// ---- items -------------------------------------------------------------------------------------

/// A file or folder in the list, with what the rules may need.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// Full path.
    pub path: PathBuf,
    /// Folder?
    pub is_dir: bool,
    /// Size in bytes (0 for folders).
    pub size: u64,
    /// Modified (local time).
    pub modified: Option<NaiveDateTime>,
    /// Created (local time).
    pub created: Option<NaiveDateTime>,
    /// EXIF date taken (local camera time).
    pub taken: Option<NaiveDateTime>,
}

impl Item {
    /// Current name.
    pub fn name(&self) -> String {
        file_name(&self.path)
    }
}

fn local(t: std::io::Result<std::time::SystemTime>) -> Option<NaiveDateTime> {
    t.ok().map(|t| DateTime::<Local>::from(t).naive_local())
}

/// Extensions that may carry EXIF dates.
const PHOTO_EXT: [&str; 16] = ["jpg", "jpeg", "jpe", "heic", "heif", "avif", "png", "webp", "tif", "tiff", "dng", "cr2", "nef", "arw", "orf", "rw2"];

/// Read metadata (and the EXIF date of photos). Slow for many photos: call off the UI thread.
pub fn load_item(path: &Path) -> Option<Item> {
    let m = std::fs::metadata(path).ok()?;
    let is_dir = m.is_dir();
    let name = file_name(path);
    let ext = split_name(&name, is_dir).1.to_lowercase();
    let taken = if !is_dir && PHOTO_EXT.contains(&ext.as_str()) { exif_taken(path) } else { None };
    Some(Item { path: path.to_path_buf(), is_dir, size: if is_dir { 0 } else { m.len() }, modified: local(m.modified()), created: local(m.created()), taken })
}

/// EXIF "date taken" (DateTimeOriginal, else DateTimeDigitized, else DateTime).
pub fn exif_taken(path: &Path) -> Option<NaiveDateTime> {
    let f = std::fs::File::open(path).ok()?;
    let ex = exif::Reader::new().read_from_container(&mut BufReader::new(f)).ok()?;
    for tag in [exif::Tag::DateTimeOriginal, exif::Tag::DateTimeDigitized, exif::Tag::DateTime] {
        let Some(field) = ex.get_field(tag, exif::In::PRIMARY) else { continue };
        if let exif::Value::Ascii(v) = &field.value {
            if let Some(dt) = v.first().and_then(|s| exif::DateTime::from_ascii(s).ok()) {
                let d = NaiveDate::from_ymd_opt(dt.year as i32, dt.month as u32, dt.day as u32)?;
                return d.and_hms_opt(dt.hour as u32, dt.minute as u32, dt.second as u32);
            }
        }
    }
    None
}

/// Files directly inside `dir` (not sub-folders), natural order.
pub fn folder_files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.metadata().map(|m| m.is_file() && !fsx::is_hidden_or_system(&m)).unwrap_or(false))
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default();
    v.sort_by(|a, b| fsx::natural_cmp(&file_name(a), &file_name(b)));
    v
}

/// List order (numbering follows it).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SortBy {
    /// The order the items were added in.
    Added,
    /// Name (natural: 2 before 10).
    Name,
    /// Modified date.
    Modified,
    /// Date taken (photos), else modified.
    Taken,
    /// Size.
    Size,
}

/// Indices of `items` in the chosen order.
pub fn order(items: &[Item], by: SortBy, desc: bool) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..items.len()).collect();
    match by {
        SortBy::Added => {}
        SortBy::Name => idx.sort_by(|&a, &b| fsx::natural_cmp(&items[a].name(), &items[b].name())),
        SortBy::Modified => idx.sort_by_key(|&i| items[i].modified),
        SortBy::Taken => idx.sort_by_key(|&i| items[i].taken.or(items[i].modified)),
        SortBy::Size => idx.sort_by_key(|&i| items[i].size),
    }
    if desc {
        idx.reverse();
    }
    idx
}

// ---- name transforms ---------------------------------------------------------------------------

fn char_index(s: &str, at: i32) -> usize {
    let n = s.chars().count() as i64;
    let i = if at < 0 { n + at as i64 } else { at as i64 };
    let i = i.clamp(0, n) as usize;
    s.char_indices().nth(i).map(|(b, _)| b).unwrap_or(s.len())
}

fn place(stem: &str, text: &str, at: Place, sep: &str) -> String {
    if text.is_empty() {
        return stem.to_owned();
    }
    match at {
        Place::Prefix if stem.is_empty() => text.to_owned(),
        Place::Prefix => format!("{text}{sep}{stem}"),
        Place::Suffix if stem.is_empty() => text.to_owned(),
        Place::Suffix => format!("{stem}{sep}{text}"),
        Place::At(i) => {
            let b = char_index(stem, i);
            format!("{}{}{}", &stem[..b], text, &stem[b..])
        }
    }
}

/// `n` zero-padded to `pad` digits, optionally with Arabic-Indic digits (٠١٢…).
pub fn format_number(n: i64, pad: u32, arabic: bool) -> String {
    let s = if n < 0 { format!("-{:0w$}", n.unsigned_abs(), w = pad as usize) } else { format!("{:0w$}", n, w = pad as usize) };
    if arabic {
        s.chars().map(|c| c.to_digit(10).map(|d| char::from_u32(0x0660 + d).unwrap_or(c)).unwrap_or(c)).collect()
    } else {
        s
    }
}

/// Format a date with the tokens `YYYY YY MM DD hh HH mm ss` (everything else is literal).
pub fn format_date(fmt: &str, dt: &NaiveDateTime) -> String {
    use chrono::{Datelike, Timelike};
    let mut out = String::new();
    let mut rest = fmt;
    while !rest.is_empty() {
        let tokens: [(&str, String); 8] = [
            ("YYYY", format!("{:04}", dt.year())),
            ("YY", format!("{:02}", dt.year().rem_euclid(100))),
            ("MM", format!("{:02}", dt.month())),
            ("DD", format!("{:02}", dt.day())),
            ("hh", format!("{:02}", dt.hour())),
            ("HH", format!("{:02}", dt.hour())),
            ("mm", format!("{:02}", dt.minute())),
            ("ss", format!("{:02}", dt.second())),
        ];
        if let Some((t, v)) = tokens.iter().find(|(t, _)| rest.starts_with(t)) {
            out.push_str(v);
            rest = &rest[t.len()..];
        } else {
            let c = rest.chars().next().unwrap_or(' ');
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

fn change_case(s: &str, mode: CaseMode) -> String {
    match mode {
        CaseMode::Lower => s.to_lowercase(),
        CaseMode::Upper => s.to_uppercase(),
        CaseMode::Title => {
            let mut out = String::with_capacity(s.len());
            let mut start = true;
            for c in s.chars() {
                if start {
                    out.extend(c.to_uppercase());
                } else {
                    out.extend(c.to_lowercase());
                }
                start = !c.is_alphanumeric() && c != '\'';
            }
            out
        }
        CaseMode::Sentence => {
            let mut out = String::with_capacity(s.len());
            let mut done = false;
            for c in s.chars() {
                if !done && c.is_alphabetic() {
                    out.extend(c.to_uppercase());
                    done = true;
                } else {
                    out.extend(c.to_lowercase());
                }
            }
            out
        }
    }
}

/// Arabic letters block ranges (letters, marks, digits).
fn is_arabic(c: char) -> bool {
    matches!(c as u32, 0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF)
}

/// Tashkeel and tatweel (not hamza / madda, which are part of the spelling).
fn is_arabic_mark(c: char) -> bool {
    matches!(c as u32, 0x064B..=0x0652 | 0x0656..=0x065F | 0x0670 | 0x0640 | 0x06D6..=0x06ED | 0x08D3..=0x08FF)
}

fn remove(s: &str, what: &RemoveMode) -> String {
    match what {
        RemoveMode::First(n) => s.chars().skip(*n as usize).collect(),
        RemoveMode::Last(n) => {
            let len = s.chars().count();
            s.chars().take(len.saturating_sub(*n as usize)).collect()
        }
        RemoveMode::Chars(set) => s.chars().filter(|c| !set.contains(*c)).collect(),
        RemoveMode::Digits => s.chars().filter(|c| !(c.is_ascii_digit() || fsx::arabic_digit(*c).is_some())).collect(),
        RemoveMode::Brackets => {
            let mut out = String::new();
            let mut depth = 0i32;
            for c in s.chars() {
                match c {
                    '(' | '[' | '{' => depth += 1,
                    ')' | ']' | '}' if depth > 0 => depth -= 1,
                    _ if depth == 0 => out.push(c),
                    _ => {}
                }
            }
            collapse_spaces(out.trim())
        }
        RemoveMode::Marks => {
            let mut out = String::with_capacity(s.len());
            for c in s.chars() {
                if is_arabic(c) {
                    if !is_arabic_mark(c) {
                        out.push(c);
                    }
                } else {
                    unicode_normalization::char::decompose_canonical(c, |d| {
                        if !unicode_normalization::char::is_combining_mark(d) {
                            out.push(d);
                        }
                    });
                }
            }
            out
        }
    }
}

fn collapse_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !prev_space {
                out.push(' ');
            }
            prev_space = true;
        } else {
            out.push(c);
            prev_space = false;
        }
    }
    out
}

/// Invisible direction / joiner marks that sneak into names copied from chats and web pages.
fn is_invisible(c: char) -> bool {
    matches!(c as u32, 0x200B..=0x200F | 0x202A..=0x202E | 0x2066..=0x2069 | 0xFEFF | 0x061C)
}

fn trim(s: &str, collapse: bool) -> String {
    let s: String = s.chars().filter(|c| !is_invisible(*c)).collect();
    let t = s.trim();
    if collapse {
        collapse_spaces(t)
    } else {
        t.to_owned()
    }
}

/// New name of one item at position `index` of the list.
fn transform(item: &Item, index: usize, steps: &[Step]) -> String {
    let name = item.name();
    let (stem, ext) = split_name(&name, item.is_dir);
    let mut stem = stem.to_owned();
    let mut ext = ext.to_owned();
    for s in steps {
        match s {
            Step::Replace(re, with, literal) => {
                stem = if *literal { re.replace_all(&stem, NoExpand(with)).into_owned() } else { re.replace_all(&stem, *with).into_owned() };
            }
            Step::Other(r) => match r {
                Rule::Replace { .. } => {}
                Rule::Insert { text, at } => stem = place(&stem, text, *at, ""),
                Rule::Number { start, step, pad, at, sep, arabic_digits } => {
                    let n = start.saturating_add(step.saturating_mul(index as i64));
                    stem = place(&stem, &format_number(n, *pad, *arabic_digits), *at, sep);
                }
                Rule::Case { mode } => stem = change_case(&stem, *mode),
                Rule::Remove { what } => stem = remove(&stem, what),
                Rule::Date { source, format, at, sep } => {
                    let dt = match source {
                        DateSource::Taken => item.taken.or(item.modified),
                        DateSource::Modified => item.modified,
                        DateSource::Created => item.created,
                    };
                    if let Some(dt) = dt {
                        stem = place(&stem, &format_date(format, &dt), *at, sep);
                    }
                }
                Rule::Trim { collapse } => stem = trim(&stem, *collapse),
                Rule::Extension { mode } if !item.is_dir => {
                    ext = match mode {
                        ExtMode::Lower => ext.to_lowercase(),
                        ExtMode::Upper => ext.to_uppercase(),
                        ExtMode::Set(e) => e.trim().trim_start_matches('.').to_owned(),
                        ExtMode::Remove => String::new(),
                    }
                }
                Rule::Extension { .. } => {}
            },
        }
    }
    if ext.is_empty() {
        stem
    } else {
        format!("{stem}.{ext}")
    }
}

// ---- validation --------------------------------------------------------------------------------

/// Why a row cannot be renamed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The new name is empty.
    Empty,
    /// Contains `< > : " / \ | ? *` or control characters.
    BadChars,
    /// A reserved device name (CON, PRN, AUX, NUL, COM1…, LPT1…).
    Reserved,
    /// Ends with a space or a dot.
    BadEnd,
    /// Longer than 255 characters.
    TooLong,
    /// Two items would get the same name.
    Duplicate,
    /// Another file or folder already has this name.
    Exists,
    /// The item is gone (moved or deleted since it was added).
    Missing,
}

impl Problem {
    /// English explanation (translate with `tr`).
    pub fn message(self) -> &'static str {
        match self {
            Problem::Empty => "The name is empty",
            Problem::BadChars => "Names cannot contain < > : \" / \\ | ? *",
            Problem::Reserved => "Windows reserves this name",
            Problem::BadEnd => "Names cannot end with a space or a dot",
            Problem::TooLong => "The name is too long",
            Problem::Duplicate => "Two items would get this name",
            Problem::Exists => "A file with this name already exists",
            Problem::Missing => "This item is no longer there",
        }
    }
}

/// Is `name` a valid Windows file name? `None` when it is.
pub fn validate_name(name: &str) -> Option<Problem> {
    if name.is_empty() || name.chars().all(|c| c == '.') {
        return Some(Problem::Empty);
    }
    if name.chars().any(|c| (c as u32) < 0x20 || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')) {
        return Some(Problem::BadChars);
    }
    if name.ends_with(' ') || name.ends_with('.') {
        return Some(Problem::BadEnd);
    }
    let base = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let reserved = matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || (base.len() == 4 && (base.starts_with("COM") || base.starts_with("LPT")) && base.as_bytes()[3].is_ascii_digit())
        || base.starts_with("COM") && matches!(&base[3..], "¹" | "²" | "³")
        || base.starts_with("LPT") && matches!(&base[3..], "¹" | "²" | "³");
    if reserved {
        return Some(Problem::Reserved);
    }
    if name.encode_utf16().count() > 255 {
        return Some(Problem::TooLong);
    }
    None
}

// ---- preview -----------------------------------------------------------------------------------

/// State of one preview row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// The rules leave the name as it is.
    Unchanged,
    /// Will be renamed.
    Ready,
    /// The new name is not allowed.
    Invalid(Problem),
    /// The new name collides with another one.
    Conflict(Problem),
}

impl Status {
    /// Blocks applying.
    pub fn is_problem(self) -> bool {
        matches!(self, Status::Invalid(_) | Status::Conflict(_))
    }
}

/// One line of the preview table.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// Index into the items.
    pub item: usize,
    /// Current path.
    pub from: PathBuf,
    /// Current name.
    pub old: String,
    /// New name.
    pub new: String,
    /// What will happen.
    pub status: Status,
}

impl Row {
    /// Full path after renaming.
    pub fn to(&self) -> PathBuf {
        self.from.with_file_name(&self.new)
    }
}

fn dir_key(p: &Path) -> String {
    p.parent().map(fsx::path_key).unwrap_or_default()
}

/// Compute the new names (in `order`) and flag every problem. Touches the disk only to check
/// that sources still exist and targets are free.
pub fn preview(items: &[Item], order: &[usize], rules: &[Rule]) -> Result<Vec<Row>, RuleError> {
    let steps = compile(rules)?;
    let mut rows: Vec<Row> = order
        .iter()
        .enumerate()
        .map(|(pos, &i)| {
            let it = &items[i];
            let old = it.name();
            let new = transform(it, pos, &steps);
            let status = if new == old {
                Status::Unchanged
            } else if let Some(p) = validate_name(&new) {
                Status::Invalid(p)
            } else {
                Status::Ready
            };
            Row { item: i, from: it.path.clone(), old, new, status }
        })
        .collect();

    // Same final name twice in one folder.
    let mut groups: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        if !matches!(r.status, Status::Invalid(_)) {
            groups.entry((dir_key(&r.from), r.new.to_lowercase())).or_default().push(i);
        }
    }
    for g in groups.values().filter(|g| g.len() > 1) {
        for &i in g {
            if rows[i].status == Status::Ready {
                rows[i].status = Status::Conflict(Problem::Duplicate);
            }
        }
    }

    // Name taken on disk by something that is not moving away in this batch.
    let moving: HashSet<String> = rows.iter().filter(|r| r.status == Status::Ready).map(|r| fsx::path_key(&r.from)).collect();
    for r in rows.iter_mut().filter(|r| r.status == Status::Ready) {
        if !r.from.exists() {
            r.status = Status::Invalid(Problem::Missing);
            continue;
        }
        let to = r.to();
        if fsx::same_path(&to, &r.from) {
            continue; // case-only change of its own name
        }
        if to.exists() && !moving.contains(&fsx::path_key(&to)) {
            r.status = Status::Conflict(Problem::Exists);
        }
    }
    Ok(rows)
}

/// Counts for the summary line: (to rename, unchanged, problems).
pub fn counts(rows: &[Row]) -> (usize, usize, usize) {
    rows.iter().fold((0, 0, 0), |(a, b, c), r| match r.status {
        Status::Ready => (a + 1, b, c),
        Status::Unchanged => (a, b + 1, c),
        _ => (a, b, c + 1),
    })
}

/// Something to rename and nothing blocking.
pub fn can_apply(rows: &[Row]) -> bool {
    let (ready, _, problems) = counts(rows);
    ready > 0 && problems == 0
}

// ---- apply / journal ---------------------------------------------------------------------------

/// One rename.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Pair {
    /// Old path.
    pub from: PathBuf,
    /// New path.
    pub to: PathBuf,
}

/// One applied batch. Stages ran in order (deepest paths first); within a stage every item went
/// through a temporary name.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Batch {
    /// When (seconds since 1970).
    pub time: i64,
    /// Stages in the order they ran.
    pub stages: Vec<Vec<Pair>>,
}

impl Batch {
    /// Number of renamed items.
    pub fn len(&self) -> usize {
        self.stages.iter().map(Vec::len).sum()
    }
    /// Nothing renamed.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Serialize, Deserialize, Default)]
struct Journal {
    batches: Vec<Batch>,
}

const JOURNAL_KEEP: usize = 20;

/// `data_dir()\rename-journal.json`.
pub fn journal_path() -> PathBuf {
    kinora_shell_core::util::data_dir().join("rename-journal.json")
}

/// The batch "Undo last rename" would reverse.
pub fn last_batch(journal: &Path) -> Option<Batch> {
    fsx::read_json::<Journal>(journal).and_then(|mut j| j.batches.pop())
}

fn err_text(p: &Path, e: &std::io::Error) -> String {
    format!("{}: {e}", file_name(p))
}

/// Two-phase rename of one stage; everything is put back on failure.
fn run_stage(pairs: &[Pair]) -> Result<(), String> {
    let tag = format!("{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    let temps: Vec<PathBuf> = pairs.iter().enumerate().map(|(i, p)| p.from.with_file_name(format!(".kinora-rename-{tag}-{i}"))).collect();
    for (i, p) in pairs.iter().enumerate() {
        if let Err(e) = fsx::rename_no_replace(&p.from, &temps[i], false) {
            for j in (0..i).rev() {
                let _ = fsx::rename_no_replace(&temps[j], &pairs[j].from, false);
            }
            return Err(err_text(&p.from, &e));
        }
    }
    for (i, p) in pairs.iter().enumerate() {
        if let Err(e) = fsx::rename_no_replace(&temps[i], &p.to, false) {
            for j in (0..i).rev() {
                let _ = fsx::rename_no_replace(&pairs[j].to, &temps[j], false);
            }
            for j in 0..pairs.len() {
                let _ = fsx::rename_no_replace(&temps[j], &pairs[j].from, false);
            }
            return Err(err_text(&p.to, &e));
        }
    }
    Ok(())
}

/// Run stages in order; a failing stage rolls back itself and the stages before it.
fn run_stages(stages: &[Vec<Pair>]) -> Result<(), String> {
    for (k, st) in stages.iter().enumerate() {
        if let Err(e) = run_stage(st) {
            for done in stages[..k].iter().rev() {
                let back: Vec<Pair> = done.iter().map(|p| Pair { from: p.to.clone(), to: p.from.clone() }).collect();
                let _ = run_stage(&back);
            }
            return Err(e);
        }
    }
    Ok(())
}

fn depth(p: &Path) -> usize {
    p.components().count()
}

/// Rename every `Ready` row and record the batch in `journal`. Refuses while any row has a
/// problem. Returns how many items were renamed.
pub fn apply(rows: &[Row], journal: &Path) -> Result<usize, String> {
    if rows.iter().any(|r| r.status.is_problem()) {
        return Err("Fix the highlighted names first".into());
    }
    let mut pairs: Vec<Pair> = rows.iter().filter(|r| r.status == Status::Ready).map(|r| Pair { from: r.from.clone(), to: r.to() }).collect();
    if pairs.is_empty() {
        return Ok(0);
    }
    // Deepest first: an item inside a renamed folder is renamed before the folder.
    pairs.sort_by_key(|p| std::cmp::Reverse(depth(&p.from)));
    let mut stages: Vec<Vec<Pair>> = Vec::new();
    for p in pairs {
        match stages.last_mut() {
            Some(st) if depth(&st[0].from) == depth(&p.from) => st.push(p),
            _ => stages.push(vec![p]),
        }
    }
    run_stages(&stages)?;
    let batch = Batch { time: fsx::unix_now(), stages };
    let n = batch.len();
    let mut j = fsx::read_json::<Journal>(journal).unwrap_or_default();
    j.batches.push(batch);
    let skip = j.batches.len().saturating_sub(JOURNAL_KEEP);
    j.batches.drain(..skip);
    if let Err(e) = fsx::write_json(journal, &j) {
        log::warn!("rename: journal not written: {e}");
    }
    Ok(n)
}

/// Reverse the last batch of `journal`. Checks first that every renamed item is still there and
/// its old name is free; nothing is touched otherwise. Returns how many items were renamed back.
pub fn undo_last(journal: &Path) -> Result<usize, String> {
    let mut j = fsx::read_json::<Journal>(journal).unwrap_or_default();
    let Some(batch) = j.batches.last().cloned() else { return Err("Nothing to undo".into()) };
    let stages: Vec<Vec<Pair>> = batch.stages.iter().rev().map(|st| st.iter().map(|p| Pair { from: p.to.clone(), to: p.from.clone() }).collect()).collect();
    // Check in apply order: a stage's paths are valid once the stages before it ran, so check
    // the first stage fully and the later ones' parents via their recorded paths.
    for st in &stages {
        let sources: HashSet<String> = st.iter().map(|p| fsx::path_key(&p.from)).collect();
        for p in st {
            if std::ptr::eq(st, &stages[0]) && !p.from.exists() {
                return Err(kinora_shell_core::trf!("%ls is no longer there", file_name(&p.from)));
            }
            if p.to.exists() && !sources.contains(&fsx::path_key(&p.to)) && !fsx::same_path(&p.to, &p.from) {
                return Err(kinora_shell_core::trf!("%ls exists again", file_name(&p.to)));
            }
        }
    }
    run_stages(&stages)?;
    j.batches.pop();
    if let Err(e) = fsx::write_json(journal, &j) {
        log::warn!("rename: journal not written: {e}");
    }
    Ok(batch.len())
}

// ---- presets -----------------------------------------------------------------------------------

/// A saved rule list.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Preset {
    /// Name chosen by the user.
    pub name: String,
    /// The rules.
    pub rules: Vec<Rule>,
}

/// `data_dir()\rename-presets.json`.
pub fn presets_path() -> PathBuf {
    kinora_shell_core::util::data_dir().join("rename-presets.json")
}

/// Saved presets (sorted by name).
pub fn load_presets(path: &Path) -> Vec<Preset> {
    let mut v: Vec<Preset> = fsx::read_json(path).unwrap_or_default();
    v.sort_by(|a, b| fsx::natural_cmp(&a.name, &b.name));
    v
}

/// Save (or replace, same name ignoring case) a preset.
pub fn save_preset(path: &Path, name: &str, rules: &[Rule]) -> std::io::Result<()> {
    let name = name.trim();
    let mut v = load_presets(path);
    v.retain(|p| p.name.to_lowercase() != name.to_lowercase());
    v.push(Preset { name: name.to_owned(), rules: rules.to_vec() });
    fsx::write_json(path, &v)
}

/// Delete a preset.
pub fn delete_preset(path: &Path, name: &str) -> std::io::Result<()> {
    let mut v = load_presets(path);
    v.retain(|p| p.name != name);
    fsx::write_json(path, &v)
}

// ---- requests from the Explorer menu -----------------------------------------------------------

static REQUESTS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Queue paths for the renamer view (`rename:<paths>` route) and wake it.
pub fn request(paths: Vec<PathBuf>) {
    REQUESTS.lock().extend(paths);
    crate::SIGNAL.bump();
}

/// Paths queued by [`request`] (emptied).
pub fn take_requests() -> Vec<PathBuf> {
    std::mem::take(&mut *REQUESTS.lock())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(path: &Path) -> Item {
        let dt = NaiveDate::from_ymd_opt(2026, 3, 9).unwrap().and_hms_opt(14, 5, 7).unwrap();
        Item { path: path.to_path_buf(), is_dir: false, size: 1, modified: Some(dt), created: Some(dt), taken: None }
    }

    fn names(dir: &Path, list: &[&str], rules: &[Rule]) -> Vec<String> {
        let items: Vec<Item> = list.iter().map(|n| item(&dir.join(n))).collect();
        let ord: Vec<usize> = (0..items.len()).collect();
        preview(&items, &ord, rules).unwrap().into_iter().map(|r| r.new).collect()
    }

    #[test]
    fn pipeline_rules() {
        let d = Path::new("C:\\nowhere-kinora-test");
        let rules = vec![
            Rule::Trim { collapse: true },
            Rule::Replace { find: "img".into(), with: "Photo".into(), regex: false, case_sensitive: false },
            Rule::Number { start: 1, step: 2, pad: 3, at: Place::Suffix, sep: "_".into(), arabic_digits: false },
            Rule::Extension { mode: ExtMode::Lower },
        ];
        assert_eq!(names(d, &["  IMG  a.JPG", "img b.Png"], &rules), vec!["Photo a_001.jpg", "Photo b_003.png"]);
        // regex with groups; literal "$" without regex
        let rx = vec![Rule::Replace { find: r"(\d+)-(\d+)".into(), with: "$2-$1".into(), regex: true, case_sensitive: true }];
        assert_eq!(names(d, &["a 12-34.txt"], &rx), vec!["a 34-12.txt"]);
        let lit = vec![Rule::Replace { find: "a".into(), with: "$1".into(), regex: false, case_sensitive: true }];
        assert_eq!(names(d, &["a.txt"], &lit), vec!["$1.txt"]);
        // bad regex is reported with its index
        let bad = vec![Rule::Trim { collapse: false }, Rule::Replace { find: "(".into(), with: String::new(), regex: true, case_sensitive: false }];
        let items = vec![item(&d.join("x.txt"))];
        assert_eq!(preview(&items, &[0], &bad).unwrap_err().index, 1);
        // case, insert at position, remove, date
        assert_eq!(names(d, &["hello wORLD.txt"], &[Rule::Case { mode: CaseMode::Title }]), vec!["Hello World.txt"]);
        assert_eq!(names(d, &["hello wORLD.txt"], &[Rule::Case { mode: CaseMode::Sentence }]), vec!["Hello world.txt"]);
        assert_eq!(names(d, &["abcdef.txt"], &[Rule::Insert { text: "-".into(), at: Place::At(-2) }]), vec!["abcd-ef.txt"]);
        assert_eq!(names(d, &["abcdef.txt"], &[Rule::Remove { what: RemoveMode::First(2) }, Rule::Remove { what: RemoveMode::Last(1) }]), vec!["cde.txt"]);
        assert_eq!(names(d, &["song (live) [hd].mp3"], &[Rule::Remove { what: RemoveMode::Brackets }]), vec!["song.mp3"]);
        let date = Rule::Date { source: DateSource::Taken, format: "YYYY-MM-DD hh.mm.ss".into(), at: Place::Prefix, sep: " ".into() };
        assert_eq!(names(d, &["a.jpg"], &[date]), vec!["2026-03-09 14.05.07 a.jpg"]);
        assert_eq!(names(d, &["a.jpeg"], &[Rule::Extension { mode: ExtMode::Set(".JPG".into()) }]), vec!["a.JPG"]);
    }

    #[test]
    fn arabic_names_are_safe() {
        let d = Path::new("C:\\nowhere-kinora-test");
        // diacritics + tatweel removed, hamza kept; char-based removal never splits a letter
        assert_eq!(names(d, &["مُحَمَّـد أَحْمَد.pdf"], &[Rule::Remove { what: RemoveMode::Marks }]), vec!["محمد أحمد.pdf"]);
        assert_eq!(names(d, &["تقرير.pdf"], &[Rule::Remove { what: RemoveMode::First(1) }]), vec!["قرير.pdf"]);
        assert_eq!(names(d, &["Café.txt"], &[Rule::Remove { what: RemoveMode::Marks }]), vec!["Cafe.txt"]);
        // bidi marks trimmed, Arabic-Indic numbering
        let n = Rule::Number { start: 7, step: 1, pad: 2, at: Place::Prefix, sep: " - ".into(), arabic_digits: true };
        assert_eq!(names(d, &["\u{200F}صورة \u{202B}.jpg"], &[Rule::Trim { collapse: true }, n]), vec!["٠٧ - صورة.jpg"]);
        assert_eq!(names(d, &["ملف ١٢.txt"], &[Rule::Remove { what: RemoveMode::Digits }, Rule::Trim { collapse: true }]), vec!["ملف.txt"]);
    }

    #[test]
    fn validation() {
        assert_eq!(validate_name(""), Some(Problem::Empty));
        assert_eq!(validate_name("a:b"), Some(Problem::BadChars));
        assert_eq!(validate_name("con.txt"), Some(Problem::Reserved));
        assert_eq!(validate_name("COM3"), Some(Problem::Reserved));
        assert_eq!(validate_name("console.txt"), None);
        assert_eq!(validate_name("a."), Some(Problem::BadEnd));
        assert_eq!(validate_name(&"ب".repeat(256)), Some(Problem::TooLong));
        assert_eq!(validate_name("تقرير ٢٠٢٦.pdf"), None);
    }

    #[test]
    fn conflicts_are_detected() {
        let d = tempfile::tempdir().unwrap();
        for n in ["a.txt", "b.txt", "keep.txt", "x.txt"] {
            std::fs::write(d.path().join(n), n).unwrap();
        }
        let items: Vec<Item> = ["a.txt", "b.txt", "x.txt"].iter().map(|n| item(&d.path().join(n))).collect();
        // Everything becomes "same.txt": duplicates.
        let r = preview(&items, &[0, 1], &[Rule::Replace { find: "^.*$".into(), with: "same".into(), regex: true, case_sensitive: false }]).unwrap();
        assert!(r.iter().all(|r| r.status == Status::Conflict(Problem::Duplicate)));
        assert!(!can_apply(&r));
        // x → keep: exists on disk and keep.txt is not part of the batch.
        let r = preview(&items, &[2], &[Rule::Replace { find: "x".into(), with: "keep".into(), regex: false, case_sensitive: false }]).unwrap();
        assert_eq!(r[0].status, Status::Conflict(Problem::Exists));
        // a → b while b → a (swap): allowed.
        let swap = Rule::Replace { find: "^(a|b)$".into(), with: "${1}_".into(), regex: true, case_sensitive: false };
        let r = preview(&items, &[0, 1], &[swap]).unwrap();
        assert!(r.iter().all(|r| r.status == Status::Ready));
        // Case-only change of its own name: allowed.
        let r = preview(&items, &[0], &[Rule::Case { mode: CaseMode::Upper }]).unwrap();
        assert_eq!(r[0].status, Status::Ready);
        // Invalid characters are blocked.
        let r = preview(&items, &[0], &[Rule::Insert { text: "?".into(), at: Place::Prefix }]).unwrap();
        assert_eq!(r[0].status, Status::Invalid(Problem::BadChars));
        // Missing source.
        let gone = vec![item(&d.path().join("gone.txt"))];
        let r = preview(&gone, &[0], &[Rule::Insert { text: "z".into(), at: Place::Prefix }]).unwrap();
        assert_eq!(r[0].status, Status::Invalid(Problem::Missing));
    }

    #[test]
    fn apply_swap_and_undo() {
        let d = tempfile::tempdir().unwrap();
        let journal = d.path().join("journal.json");
        let dir = d.path().join("files");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "A").unwrap();
        std::fs::write(dir.join("b.txt"), "B").unwrap();
        std::fs::write(dir.join("صورة.jpg"), "C").unwrap();
        let items: Vec<Item> = ["a.txt", "b.txt", "صورة.jpg"].iter().map(|n| item(&dir.join(n))).collect();
        // swap a <-> b, number the Arabic one
        let rules = vec![
            Rule::Replace { find: "^a$".into(), with: "TMPX".into(), regex: true, case_sensitive: true },
            Rule::Replace { find: "^b$".into(), with: "a".into(), regex: true, case_sensitive: true },
            Rule::Replace { find: "^TMPX$".into(), with: "b".into(), regex: true, case_sensitive: true },
            Rule::Replace { find: "صورة".into(), with: "صورة ١".into(), regex: false, case_sensitive: true },
        ];
        let rows = preview(&items, &[0, 1, 2], &rules).unwrap();
        assert!(can_apply(&rows), "{rows:?}");
        assert_eq!(apply(&rows, &journal).unwrap(), 3);
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "B");
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "A");
        assert_eq!(std::fs::read_to_string(dir.join("صورة ١.jpg")).unwrap(), "C");
        assert_eq!(last_batch(&journal).unwrap().len(), 3);
        // no leftovers
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);

        assert_eq!(undo_last(&journal).unwrap(), 3);
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "A");
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "B");
        assert!(dir.join("صورة.jpg").exists());
        assert!(last_batch(&journal).is_none());
        assert!(undo_last(&journal).is_err());
    }

    #[test]
    fn folder_and_child_in_one_batch() {
        let d = tempfile::tempdir().unwrap();
        let journal = d.path().join("j.json");
        let folder = d.path().join("old");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("old.txt"), "x").unwrap();
        let mut f = item(&folder);
        f.is_dir = true;
        let items = vec![f, item(&folder.join("old.txt"))];
        let rows = preview(&items, &[0, 1], &[Rule::Replace { find: "old".into(), with: "new".into(), regex: false, case_sensitive: false }]).unwrap();
        assert_eq!(apply(&rows, &journal).unwrap(), 2);
        assert!(d.path().join("new").join("new.txt").exists());
        undo_last(&journal).unwrap();
        assert!(folder.join("old.txt").exists());
    }

    #[test]
    fn undo_refuses_when_files_changed() {
        let d = tempfile::tempdir().unwrap();
        let journal = d.path().join("j.json");
        std::fs::write(d.path().join("a.txt"), "x").unwrap();
        let items = vec![item(&d.path().join("a.txt"))];
        let rows = preview(&items, &[0], &[Rule::Insert { text: "new ".into(), at: Place::Prefix }]).unwrap();
        apply(&rows, &journal).unwrap();
        std::fs::write(d.path().join("a.txt"), "someone made a new a.txt").unwrap();
        assert!(undo_last(&journal).is_err());
        assert!(d.path().join("new a.txt").exists());
        assert_eq!(last_batch(&journal).unwrap().len(), 1);
    }

    #[test]
    fn presets_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("presets.json");
        save_preset(&p, "Photos", &Rule::templates()).unwrap();
        save_preset(&p, "photos", &[Rule::Trim { collapse: false }]).unwrap();
        let v = load_presets(&p);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].rules, vec![Rule::Trim { collapse: false }]);
        delete_preset(&p, "photos").unwrap();
        assert!(load_presets(&p).is_empty());
        // every template survives JSON
        let json = serde_json::to_string(&Rule::templates()).unwrap();
        assert_eq!(serde_json::from_str::<Vec<Rule>>(&json).unwrap(), Rule::templates());
    }

    #[test]
    fn numbering_follows_order() {
        let d = Path::new("C:\\nowhere-kinora-test");
        let items: Vec<Item> = ["b10.txt", "b2.txt", "b1.txt"].iter().map(|n| item(&d.join(n))).collect();
        let ord = order(&items, SortBy::Name, false);
        let rows = preview(&items, &ord, &[Rule::Number { start: 1, step: 1, pad: 1, at: Place::Prefix, sep: "-".into(), arabic_digits: false }]).unwrap();
        let v: Vec<&str> = rows.iter().map(|r| r.new.as_str()).collect();
        assert_eq!(v, vec!["1-b1.txt", "2-b2.txt", "3-b10.txt"]);
        assert_eq!(format_number(-5, 3, false), "-005");
    }
}
