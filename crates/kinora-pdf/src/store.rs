//! Sidecar annotations: `data_dir()\pdf\<sha256>.json` (+ `data_dir()\pdf\<sha256>\clips\*.png`).
//! The original PDF is never written. Keyed by the file's SHA-256, so notes survive renames and
//! moves (and follow identical copies).

use crate::geom::NRect;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Sidecar format version.
pub const VERSION: u32 = 1;

/// The five highlight colours (also used to tint notes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Color {
    #[default]
    Yellow,
    Green,
    Blue,
    Pink,
    Orange,
}

impl Color {
    pub const ALL: [Color; 5] = [Color::Yellow, Color::Green, Color::Blue, Color::Pink, Color::Orange];
    /// 0xRRGGBB
    pub fn rgb(self) -> u32 {
        match self {
            Color::Yellow => 0xffd84d,
            Color::Green => 0x6fdc8c,
            Color::Blue => 0x6cb8ff,
            Color::Pink => 0xff7eb6,
            Color::Orange => 0xffa94d,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Color::Yellow => "Yellow",
            Color::Green => "Green",
            Color::Blue => "Blue",
            Color::Pink => "Pink",
            Color::Orange => "Orange",
        }
    }
    pub fn index(self) -> usize {
        Color::ALL.iter().position(|c| *c == self).unwrap_or(0)
    }
    pub fn from_index(i: i32) -> Color {
        Color::ALL[(i.max(0) as usize).min(4)]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Highlight,
    Underline,
    Strike,
    /// Sticky note on a selection (`rects`) or a point (`point`).
    Note,
    /// Free note for the whole page.
    PageNote,
    /// Image clipped from a page region (`rects[0]`, image in `images[0]`).
    Clip,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Highlight => "Highlight",
            Kind::Underline => "Underline",
            Kind::Strike => "Strikethrough",
            Kind::Note => "Note",
            Kind::PageNote => "Page note",
            Kind::Clip => "Clip",
        }
    }
}

/// Where an AI answer saved as a note came from.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AiSource {
    pub action: String,
    pub model: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Annot {
    pub id: u64,
    pub kind: Kind,
    /// 0-based page index.
    pub page: u32,
    /// Normalized rectangles (one per line of the selection, or the clip region).
    #[serde(default)]
    pub rects: Vec<NRect>,
    /// Normalized point of a point note.
    #[serde(default)]
    pub point: Option<[f32; 2]>,
    #[serde(default)]
    pub color: Color,
    /// The selected text (for highlights / notes on a selection).
    #[serde(default)]
    pub text: String,
    /// The user's note.
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// PNG file names in the document's `clips` folder (clip image, pasted images).
    #[serde(default)]
    pub images: Vec<String>,
    #[serde(default)]
    pub ai: Option<AiSource>,
    /// Unix time, milliseconds.
    pub created: i64,
    pub modified: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnnotFile {
    pub version: u32,
    pub sha256: String,
    /// Last known file name and path (informative; the hash is the key).
    #[serde(default)]
    pub file_name: String,
    #[serde(default)]
    pub last_path: String,
    /// The user agreed to send text of this document to the Claude API.
    #[serde(default)]
    pub ai_consent: bool,
    #[serde(default)]
    pub next_id: u64,
    #[serde(default)]
    pub items: Vec<Annot>,
}

impl AnnotFile {
    pub fn new(sha256: &str) -> AnnotFile {
        AnnotFile { version: VERSION, sha256: sha256.to_owned(), file_name: String::new(), last_path: String::new(), ai_consent: false, next_id: 1, items: vec![] }
    }
}

/// Filter for the notes panel.
#[derive(Clone, Debug, Default)]
pub struct Filter {
    /// Folded search text (see [`crate::text::fold`]); empty = all.
    pub query: String,
    pub color: Option<Color>,
    pub tag: Option<String>,
    pub kind: Option<Kind>,
}

impl Filter {
    pub fn matches(&self, a: &Annot) -> bool {
        if let Some(c) = self.color {
            if a.color != c || matches!(a.kind, Kind::PageNote | Kind::Clip) {
                return false;
            }
        }
        if let Some(t) = &self.tag {
            if !a.tags.iter().any(|x| x.eq_ignore_ascii_case(t)) {
                return false;
            }
        }
        if let Some(k) = self.kind {
            if a.kind != k {
                return false;
            }
        }
        if !self.query.is_empty() {
            let hay = crate::text::fold(&format!("{} {} {}", a.text, a.note, a.tags.join(" ")));
            if !hay.contains(&self.query) {
                return false;
            }
        }
        true
    }
}

/// Annotations of one document, loaded from / saved to its sidecar.
pub struct AnnotStore {
    dir: PathBuf,
    pub data: AnnotFile,
}

/// Unix time in milliseconds.
pub fn now_ms() -> i64 {
    (now() * 1000.0) as i64
}

pub fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// `data_dir()\pdf`.
pub fn base_dir() -> PathBuf {
    kinora_shell_core::util::data_dir().join("pdf")
}

impl AnnotStore {
    /// Open (or create in memory) the sidecar of `sha256` in `base_dir()`.
    pub fn open(sha256: &str) -> AnnotStore {
        Self::open_in(&base_dir(), sha256)
    }

    /// Open in an explicit folder (tests).
    pub fn open_in(dir: &Path, sha256: &str) -> AnnotStore {
        let path = dir.join(format!("{sha256}.json"));
        let data = kinora_shell_core::util::read_text(&path)
            .and_then(|t| match serde_json::from_str::<AnnotFile>(&t) {
                Ok(d) => Some(d),
                Err(e) => {
                    log::warn!("pdf: bad sidecar {}: {e}", path.display());
                    // Keep the broken file aside instead of overwriting the user's notes.
                    let _ = std::fs::copy(&path, path.with_extension("json.broken"));
                    None
                }
            })
            .unwrap_or_else(|| AnnotFile::new(sha256));
        let mut s = AnnotStore { dir: dir.to_path_buf(), data };
        if s.data.next_id == 0 {
            s.data.next_id = s.data.items.iter().map(|a| a.id).max().unwrap_or(0) + 1;
        }
        s
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(format!("{}.json", self.data.sha256))
    }

    /// Folder for clip / pasted images.
    pub fn clips_dir(&self) -> PathBuf {
        self.dir.join(&self.data.sha256).join("clips")
    }

    pub fn image_path(&self, name: &str) -> PathBuf {
        self.clips_dir().join(name)
    }

    /// Write the sidecar atomically.
    pub fn save(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let json = serde_json::to_string_pretty(&self.data).map_err(std::io::Error::other)?;
        kinora_shell_core::util::write_atomic(&self.path(), json.as_bytes())
    }

    /// Add an annotation (id and times filled in); returns its id.
    pub fn add(&mut self, mut a: Annot) -> u64 {
        a.id = self.data.next_id.max(1);
        self.data.next_id = a.id + 1;
        let t = now_ms();
        a.created = t;
        a.modified = t;
        self.data.items.push(a);
        self.data.items.last().map(|a| a.id).unwrap_or(0)
    }

    pub fn get(&self, id: u64) -> Option<&Annot> {
        self.data.items.iter().find(|a| a.id == id)
    }

    /// Edit an annotation in place (modified time updated). False if missing.
    pub fn update(&mut self, id: u64, f: impl FnOnce(&mut Annot)) -> bool {
        match self.data.items.iter_mut().find(|a| a.id == id) {
            Some(a) => {
                f(a);
                a.modified = now_ms();
                true
            }
            None => false,
        }
    }

    /// Remove an annotation and its image files.
    pub fn remove(&mut self, id: u64) -> Option<Annot> {
        let i = self.data.items.iter().position(|a| a.id == id)?;
        let a = self.data.items.remove(i);
        for img in &a.images {
            if is_safe_name(img) {
                let _ = std::fs::remove_file(self.image_path(img));
            }
        }
        Some(a)
    }

    /// Annotations on `page`.
    pub fn on_page(&self, page: u32) -> impl Iterator<Item = &Annot> {
        self.data.items.iter().filter(move |a| a.page == page)
    }

    /// Filtered, sorted by page then vertical position then creation.
    pub fn list(&self, f: &Filter) -> Vec<&Annot> {
        let mut v: Vec<&Annot> = self.data.items.iter().filter(|a| f.matches(a)).collect();
        v.sort_by(|a, b| {
            let ya = a.rects.first().map(|r| r.y0).or(a.point.map(|p| p[1])).unwrap_or(-1.0);
            let yb = b.rects.first().map(|r| r.y0).or(b.point.map(|p| p[1])).unwrap_or(-1.0);
            a.page.cmp(&b.page).then(ya.total_cmp(&yb)).then(a.created.cmp(&b.created))
        });
        v
    }

    /// Every tag in use (sorted, case-insensitive unique).
    pub fn tags(&self) -> Vec<String> {
        let mut seen = BTreeSet::new();
        let mut out = vec![];
        for a in &self.data.items {
            for t in &a.tags {
                if seen.insert(t.to_lowercase()) {
                    out.push(t.clone());
                }
            }
        }
        out.sort_by_key(|t| t.to_lowercase());
        out
    }

    /// Save PNG bytes into the clips folder; returns the file name.
    pub fn save_image(&self, png: &[u8]) -> std::io::Result<String> {
        let dir = self.clips_dir();
        std::fs::create_dir_all(&dir)?;
        let name = format!("{}.png", &crate::hash::sha256_bytes(png)[..16]);
        let p = dir.join(&name);
        if !p.exists() {
            kinora_shell_core::util::write_atomic(&p, png)?;
        }
        Ok(name)
    }
}

/// Image names we create are `<hex>.png`; anything else is not touched on disk.
pub fn is_safe_name(n: &str) -> bool {
    !n.is_empty() && n.len() < 80 && n.ends_with(".png") && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
}

/// Parse a comma / space separated tag list (keeps `#` off, unique, trimmed).
pub fn parse_tags(s: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for t in s.split([',', '،', ';']).flat_map(|p| p.split_whitespace()) {
        let t = t.trim().trim_start_matches('#').to_owned();
        if !t.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(&t)) {
            out.push(t);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kinora-pdf-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn annot(kind: Kind, page: u32, y: f32) -> Annot {
        Annot {
            id: 0,
            kind,
            page,
            rects: vec![NRect::new(0.1, y, 0.5, y + 0.02)],
            point: None,
            color: Color::Yellow,
            text: "Selected text".into(),
            note: String::new(),
            tags: vec![],
            images: vec![],
            ai: None,
            created: 0,
            modified: 0,
        }
    }

    #[test]
    fn round_trip() {
        let dir = tmp("rt");
        let sha = "ab".repeat(32);
        let mut s = AnnotStore::open_in(&dir, &sha);
        assert!(s.data.items.is_empty());
        let a = s.add(annot(Kind::Highlight, 2, 0.5));
        let mut n = annot(Kind::Note, 0, 0.1);
        n.note = "مرحبا note".into();
        n.tags = vec!["exam".into()];
        n.color = Color::Blue;
        let b = s.add(n);
        assert_ne!(a, b);
        s.data.ai_consent = true;
        s.save().unwrap();

        let r = AnnotStore::open_in(&dir, &sha);
        assert_eq!(r.data, s.data);
        assert!(r.data.ai_consent);
        // Next id continues after reload.
        let mut r = r;
        let c = r.add(annot(Kind::Underline, 1, 0.3));
        assert!(c > b);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_filter_update_remove() {
        let dir = tmp("lf");
        let mut s = AnnotStore::open_in(&dir, &"cd".repeat(32));
        let a = s.add(annot(Kind::Highlight, 1, 0.8));
        let b = s.add(annot(Kind::Highlight, 1, 0.2));
        let c = s.add(annot(Kind::Note, 0, 0.5));
        // Sorted by page then position.
        let ids: Vec<u64> = s.list(&Filter::default()).iter().map(|a| a.id).collect();
        assert_eq!(ids, vec![c, b, a]);
        assert!(s.update(b, |x| {
            x.color = Color::Green;
            x.tags = parse_tags("#Exam, chapter-2 exam");
        }));
        assert_eq!(s.tags(), vec!["chapter-2".to_string(), "Exam".to_string()]);
        let f = Filter { color: Some(Color::Green), ..Default::default() };
        assert_eq!(s.list(&f).len(), 1);
        let f = Filter { tag: Some("exam".into()), ..Default::default() };
        assert_eq!(s.list(&f)[0].id, b);
        let f = Filter { query: crate::text::fold("SELECTED"), ..Default::default() };
        assert_eq!(s.list(&f).len(), 3);
        assert!(s.remove(a).is_some());
        assert!(s.get(a).is_none());
        assert_eq!(s.on_page(1).count(), 1);
    }

    #[test]
    fn images_and_names() {
        let dir = tmp("img");
        let s = AnnotStore::open_in(&dir, &"ef".repeat(32));
        let n = s.save_image(b"\x89PNG fake").unwrap();
        assert!(is_safe_name(&n));
        assert!(s.image_path(&n).exists());
        assert!(!is_safe_name("..\\x.png"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn broken_sidecar_is_kept_aside() {
        let dir = tmp("broken");
        std::fs::create_dir_all(&dir).unwrap();
        let sha = "01".repeat(32);
        std::fs::write(dir.join(format!("{sha}.json")), "{ not json").unwrap();
        let s = AnnotStore::open_in(&dir, &sha);
        assert!(s.data.items.is_empty());
        assert!(dir.join(format!("{sha}.json.broken")).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
