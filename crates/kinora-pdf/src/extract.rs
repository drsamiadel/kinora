//! Pure-Rust document reading with `lopdf` (through `pdf-extract`): page boxes and rotation,
//! the outline (bookmarks), the title, and positioned text of every page (pdf-extract's
//! `OutputDev` gives each glyph's text rendering matrix; we turn it into a normalized box).
//!
//! [`TextIndex::start`] runs everything on one background-priority worker per document and
//! publishes results page by page in a shared [`DocText`]. pdf-extract has many `unwrap`s for
//! malformed files, so each page is extracted under `catch_unwind` (a bad page just has no text).

use crate::geom::{NRect, PageGeom};
use crate::text::{PageText, RawGlyph};
use parking_lot::RwLock;
use pdf_extract::{Dictionary, Document, MediaBox, Object, ObjectId, OutputDev, OutputError, Transform};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub struct OutlineItem {
    pub title: String,
    pub depth: u32,
    /// 0-based page.
    pub page: Option<u32>,
    /// Normalized vertical position on the page (from `/XYZ` / `/FitH` destinations).
    pub y: Option<f32>,
}

/// Everything known about a document's structure and text (grows while the worker runs).
#[derive(Default)]
pub struct DocText {
    pub geoms: Vec<PageGeom>,
    pub pages: Vec<Option<Arc<PageText>>>,
    pub outline: Vec<OutlineItem>,
    pub title: String,
    /// Pages extracted so far.
    pub done: usize,
    pub finished: bool,
    pub error: Option<String>,
}

impl DocText {
    pub fn page(&self, i: usize) -> Option<&Arc<PageText>> {
        self.pages.get(i).and_then(|p| p.as_ref())
    }
    /// Plain text of every extracted page: `(page, text)`.
    pub fn all_text(&self) -> Vec<(u32, String)> {
        self.pages.iter().enumerate().filter_map(|(i, p)| p.as_ref().map(|p| (i as u32, p.text.clone()))).collect()
    }
    /// Page range of the outline section containing `page` (deepest entry starting at or
    /// before it, until the next entry of the same or a higher level). `None` without outline.
    pub fn chapter_of(&self, page: u32) -> Option<(u32, u32, String)> {
        let items: Vec<&OutlineItem> = self.outline.iter().filter(|o| o.page.is_some()).collect();
        let last_page = self.geoms.len().saturating_sub(1) as u32;
        // Prefer top-level chapters (depth 0); fall back to any level.
        for depth in [0u32, u32::MAX] {
            let level: Vec<&&OutlineItem> = items.iter().filter(|o| depth == u32::MAX || o.depth == depth).collect();
            if let Some(pos) = level.iter().rposition(|o| o.page.unwrap() <= page) {
                let start = level[pos].page.unwrap();
                let end = level.get(pos + 1).map(|o| o.page.unwrap().saturating_sub(1).max(start)).unwrap_or(last_page);
                return Some((start, end, level[pos].title.clone()));
            }
        }
        None
    }
}

/// Handle to the extraction worker of one document.
pub struct TextIndex {
    pub doc: Arc<RwLock<DocText>>,
    priority: Arc<AtomicUsize>,
    quit: Arc<AtomicBool>,
}

impl Drop for TextIndex {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::SeqCst);
    }
}

impl TextIndex {
    /// Start reading `path`. `notify` is called from the worker when something new is available
    /// (throttled).
    pub fn start(path: PathBuf, notify: Arc<dyn Fn() + Send + Sync>) -> TextIndex {
        let doc = Arc::new(RwLock::new(DocText::default()));
        let priority = Arc::new(AtomicUsize::new(usize::MAX));
        let quit = Arc::new(AtomicBool::new(false));
        let (d, p, q) = (doc.clone(), priority.clone(), quit.clone());
        let _ = std::thread::Builder::new().name("kinora-pdf-text".into()).spawn(move || {
            crate::background_thread();
            worker(&path, &d, &p, &q, &*notify);
        });
        TextIndex { doc, priority, quit }
    }

    /// Extract this page next (the page the user is looking at).
    pub fn prioritize(&self, page: usize) {
        self.priority.store(page, Ordering::SeqCst);
    }
}

fn worker(path: &Path, out: &RwLock<DocText>, priority: &AtomicUsize, quit: &AtomicBool, notify: &(dyn Fn() + Send + Sync)) {
    let mut doc = match load(path) {
        Ok(d) => d,
        Err(e) => {
            let mut o = out.write();
            o.error = Some(e);
            o.finished = true;
            drop(o);
            notify();
            return;
        }
    };
    crate::repair::prepare(&mut doc);
    let pages = doc.get_pages();
    let ids: Vec<(u32, ObjectId)> = pages.iter().map(|(n, id)| (*n, *id)).collect();
    let geoms: Vec<PageGeom> = ids.iter().map(|(_, id)| page_geom(&doc, *id)).collect();
    let outline = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| outline(&doc))).unwrap_or_default();
    let title = doc_title(&doc);
    {
        let mut o = out.write();
        o.pages = vec![None; ids.len()];
        o.geoms = geoms.clone();
        o.outline = outline;
        o.title = title;
    }
    notify();
    let mut done = vec![false; ids.len()];
    let mut last = Instant::now();
    let mut next = 0usize;
    loop {
        if quit.load(Ordering::SeqCst) {
            return;
        }
        // The page in view first, then in order.
        let pr = priority.swap(usize::MAX, Ordering::SeqCst);
        let i = if pr < ids.len() && !done[pr] {
            pr
        } else {
            while next < ids.len() && done[next] {
                next += 1;
            }
            if next >= ids.len() {
                break;
            }
            next
        };
        done[i] = true;
        let (num, id) = ids[i];
        let pt = extract_page(&mut doc, num, id, geoms[i]).0;
        {
            let mut o = out.write();
            o.pages[i] = Some(Arc::new(pt));
            o.done += 1;
        }
        if last.elapsed() > Duration::from_millis(300) || i == pr {
            last = Instant::now();
            notify();
        }
    }
    out.write().finished = true;
    notify();
}

/// Load a document (auto-decrypts files with an empty user password).
pub fn load(path: &Path) -> Result<Document, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let mut doc = Document::load_mem(&bytes).map_err(|e| e.to_string())?;
    if doc.is_encrypted() {
        let _ = doc.decrypt("");
    }
    Ok(doc)
}

fn num(o: &Object) -> Option<f64> {
    match o {
        Object::Integer(i) => Some(*i as f64),
        Object::Real(r) => Some(*r as f64),
        _ => None,
    }
}

fn deref<'a>(doc: &'a Document, o: &'a Object) -> &'a Object {
    doc.dereference(o).map(|(_, o)| o).unwrap_or(o)
}

fn inherited<'a>(doc: &'a Document, mut dict: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    for _ in 0..32 {
        if let Ok(o) = dict.get(key) {
            return Some(deref(doc, o));
        }
        let parent = dict.get(b"Parent").ok()?.as_reference().ok()?;
        dict = doc.get_dictionary(parent).ok()?;
    }
    None
}

fn rect_of(doc: &Document, o: &Object) -> Option<[f64; 4]> {
    let a = deref(doc, o).as_array().ok()?;
    if a.len() != 4 {
        return None;
    }
    let v: Vec<f64> = a.iter().filter_map(|x| num(deref(doc, x))).collect();
    (v.len() == 4).then(|| [v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])])
}

/// Crop box (clamped to the media box) and rotation of a page.
pub fn page_geom(doc: &Document, id: ObjectId) -> PageGeom {
    let Ok(dict) = doc.get_dictionary(id) else { return PageGeom::default() };
    let media = inherited(doc, dict, b"MediaBox").and_then(|o| rect_of(doc, o)).unwrap_or([0.0, 0.0, 612.0, 792.0]);
    let crop = inherited(doc, dict, b"CropBox").and_then(|o| rect_of(doc, o)).unwrap_or(media);
    let c = [crop[0].max(media[0]), crop[1].max(media[1]), crop[2].min(media[2]), crop[3].min(media[3])];
    let c = if c[2] - c[0] < 1.0 || c[3] - c[1] < 1.0 { media } else { c };
    let rot = inherited(doc, dict, b"Rotate").and_then(num).unwrap_or(0.0) as i64;
    PageGeom::new(c, rot)
}

/// Decode a PDF text string (UTF-16BE / UTF-8 with BOM, else PDFDocEncoding ≈ Latin-1).
pub fn decode_pdf_string(b: &[u8]) -> String {
    if let Some(r) = b.strip_prefix(&[0xFE, 0xFF]) {
        let u: Vec<u16> = r.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect();
        return String::from_utf16_lossy(&u);
    }
    if let Some(r) = b.strip_prefix(&[0xFF, 0xFE]) {
        let u: Vec<u16> = r.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        return String::from_utf16_lossy(&u);
    }
    if let Some(r) = b.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(r).into_owned();
    }
    b.iter().map(|&c| c as char).collect()
}

fn doc_title(doc: &Document) -> String {
    let info = doc.trailer.get(b"Info").ok().map(|o| deref(doc, o)).and_then(|o| o.as_dict().ok());
    info.and_then(|d| d.get(b"Title").ok())
        .map(|o| deref(doc, o))
        .and_then(|o| o.as_str().ok())
        .map(decode_pdf_string)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

/// Outline (bookmarks), depth-first.
pub fn outline(doc: &Document) -> Vec<OutlineItem> {
    let page_index: HashMap<ObjectId, u32> = doc.get_pages().iter().enumerate().map(|(i, (_, id))| (*id, i as u32)).collect();
    let Ok(cat) = doc.catalog() else { return vec![] };
    let Some(root) = cat.get(b"Outlines").ok().map(|o| deref(doc, o)).and_then(|o| o.as_dict().ok()) else { return vec![] };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    if let Ok(first) = root.get(b"First").and_then(Object::as_reference) {
        walk(doc, first, 0, &page_index, &mut seen, &mut out);
    }
    out
}

fn walk(doc: &Document, mut id: ObjectId, depth: u32, pages: &HashMap<ObjectId, u32>, seen: &mut HashSet<ObjectId>, out: &mut Vec<OutlineItem>) {
    while seen.insert(id) && out.len() < 20_000 && depth < 32 {
        let Ok(d) = doc.get_dictionary(id) else { return };
        let title = d.get(b"Title").ok().map(|o| deref(doc, o)).and_then(|o| o.as_str().ok()).map(decode_pdf_string).unwrap_or_default();
        let dest = d
            .get(b"Dest")
            .ok()
            .or_else(|| {
                let a = d.get(b"A").ok().map(|o| deref(doc, o))?.as_dict().ok()?;
                a.get(b"D").ok()
            })
            .and_then(|o| resolve_dest(doc, deref(doc, o), 0));
        let (page, y) = dest.as_ref().map(|a| dest_target(doc, a, pages)).unwrap_or((None, None));
        out.push(OutlineItem { title: title.trim().replace(['\r', '\n'], " "), depth, page, y });
        if let Ok(child) = d.get(b"First").and_then(Object::as_reference) {
            walk(doc, child, depth + 1, pages, seen, out);
        }
        match d.get(b"Next").and_then(Object::as_reference) {
            Ok(n) => id = n,
            Err(_) => return,
        }
    }
}

/// A destination as an explicit array (named destinations looked up).
fn resolve_dest(doc: &Document, o: &Object, level: u32) -> Option<Vec<Object>> {
    if level > 4 {
        return None;
    }
    match o {
        Object::Array(a) => Some(a.clone()),
        Object::Dictionary(d) => resolve_dest(doc, deref(doc, d.get(b"D").ok()?), level + 1),
        Object::Name(n) | Object::String(n, _) => {
            let found = named_dest(doc, n)?;
            resolve_dest(doc, deref(doc, &found), level + 1)
        }
        _ => None,
    }
}

fn named_dest(doc: &Document, name: &[u8]) -> Option<Object> {
    let cat = doc.catalog().ok()?;
    // PDF 1.1: /Dests dictionary.
    if let Some(d) = cat.get(b"Dests").ok().map(|o| deref(doc, o)).and_then(|o| o.as_dict().ok()) {
        if let Ok(v) = d.get(name) {
            return Some(v.clone());
        }
    }
    // PDF 1.2+: /Names /Dests name tree.
    let names = cat.get(b"Names").ok().map(|o| deref(doc, o))?.as_dict().ok()?;
    let tree = names.get(b"Dests").ok().map(|o| deref(doc, o))?.as_dict().ok()?;
    name_tree_lookup(doc, tree, name, 0)
}

fn name_tree_lookup(doc: &Document, node: &Dictionary, key: &[u8], level: u32) -> Option<Object> {
    if level > 16 {
        return None;
    }
    if let Some(arr) = node.get(b"Names").ok().map(|o| deref(doc, o)).and_then(|o| o.as_array().ok()) {
        for pair in arr.chunks(2) {
            if let [k, v] = pair {
                if deref(doc, k).as_str().ok() == Some(key) {
                    return Some(v.clone());
                }
            }
        }
    }
    let kids = node.get(b"Kids").ok().map(|o| deref(doc, o))?.as_array().ok()?;
    for k in kids {
        if let Ok(d) = deref(doc, k).as_dict() {
            if let Some(v) = name_tree_lookup(doc, d, key, level + 1) {
                return Some(v);
            }
        }
    }
    None
}

fn dest_target(doc: &Document, a: &[Object], pages: &HashMap<ObjectId, u32>) -> (Option<u32>, Option<f32>) {
    let page = match a.first() {
        Some(Object::Reference(id)) => pages.get(id).copied(),
        // Remote-style integer page numbers (some generators).
        Some(Object::Integer(i)) if *i >= 0 => Some(*i as u32),
        _ => None,
    };
    let kind = a.get(1).and_then(|o| o.as_name().ok()).unwrap_or(b"");
    let top = match kind {
        b"XYZ" => a.get(3).and_then(|o| num(deref(doc, o))),
        b"FitH" | b"FitBH" => a.get(2).and_then(|o| num(deref(doc, o))),
        _ => None,
    };
    let y = match (page, top) {
        (Some(p), Some(t)) => {
            let id = pages.iter().find(|(_, v)| **v == p).map(|(k, _)| *k);
            id.map(|id| page_geom(doc, id)).map(|g| {
                let x = g.crop[0];
                g.user_to_norm(x, t).1.clamp(0.0, 1.0) as f32
            })
        }
        _ => None,
    };
    (page, y)
}

/// [`crate::repair::prepare_page`] then [`page_text`] (the document must have gone through
/// [`crate::repair::prepare`] once).
pub fn extract_page(doc: &mut Document, num: u32, id: ObjectId, geom: PageGeom) -> (PageText, Option<String>) {
    crate::repair::prepare_page(doc, id);
    page_text(doc, num, geom)
}

/// Positioned text of page `num` (1-based, as in `Document::get_pages`). The second value is
/// the extractor's error / panic message, if any (glyphs found before it are kept).
pub fn page_text(doc: &Document, num: u32, geom: PageGeom) -> (PageText, Option<String>) {
    let mut c = Collector { geom, glyphs: Vec::new() };
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pdf_extract::output_doc_page(doc, &mut c, num)));
    let err = match r {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(format!("{e:?}")),
        Err(p) => Some(p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_else(|| "panic".into())),
    };
    (PageText::build(c.glyphs), err)
}

/// pdf-extract output device collecting glyph boxes.
struct Collector {
    geom: PageGeom,
    glyphs: Vec<RawGlyph>,
}

fn apply(t: &Transform, x: f64, y: f64) -> (f64, f64) {
    (x * t.m11 + y * t.m21 + t.m31, x * t.m12 + y * t.m22 + t.m32)
}

impl OutputDev for Collector {
    fn begin_page(&mut self, _n: u32, _m: &MediaBox, _a: Option<(f64, f64, f64, f64)>) -> Result<(), OutputError> {
        Ok(())
    }
    fn end_page(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
    fn output_character(&mut self, trm: &Transform, width: f64, _spacing: f64, font_size: f64, ch: &str) -> Result<(), OutputError> {
        if ch.is_empty() || self.glyphs.len() > 400_000 {
            return Ok(());
        }
        let w = if width > 0.0 { width } else { 0.5 } * font_size;
        let (d, a) = (-0.22 * font_size, 0.88 * font_size);
        let pts = [apply(trm, 0.0, d), apply(trm, w, d), apply(trm, 0.0, a), apply(trm, w, a)];
        let mut r: Option<NRect> = None;
        for (x, y) in pts {
            let (nx, ny) = self.geom.user_to_norm(x, y);
            let p = NRect::new(nx as f32, ny as f32, nx as f32, ny as f32);
            r = Some(r.map_or(p, |q| q.union(&p)));
        }
        let Some(r) = r else { return Ok(()) };
        if !(r.x0.is_finite() && r.y0.is_finite() && r.x1.is_finite() && r.y1.is_finite()) || r.x1 < -0.05 || r.x0 > 1.05 || r.y1 < -0.05 || r.y0 > 1.05 {
            return Ok(()); // off-page (clipped) text
        }
        self.glyphs.push(RawGlyph { text: ch.to_owned(), rect: r });
        Ok(())
    }
    fn begin_word(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
    fn end_word(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
    fn end_line(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
}

/// Page index → page object id (for exports).
pub fn page_ids(doc: &Document) -> BTreeMap<u32, ObjectId> {
    doc.get_pages()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use pdf_extract::{dictionary, Stream, StringFormat};

    /// A tiny one-page PDF with Helvetica text "Hello PDF" at (72, 700), a second page rotated 90°,
    /// and an outline with two entries.
    pub(crate) fn sample_pdf() -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        });
        let resources_id = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let content = b"BT /F1 24 Tf 72 700 Td (Hello PDF) Tj ET".to_vec();
        let c1 = doc.add_object(Stream::new(Dictionary::new(), content.clone()));
        let c2 = doc.add_object(Stream::new(Dictionary::new(), content));
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => c1,
        });
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => c2, "Rotate" => 90,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![p1.into(), p2.into()], "Count" => 2,
                "Resources" => resources_id, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            }),
        );
        let outlines_id = doc.new_object_id();
        let o1 = doc.new_object_id();
        let o2 = doc.new_object_id();
        doc.objects.insert(
            o1,
            Object::Dictionary(dictionary! {
                "Title" => Object::String(b"Chapter 1".to_vec(), StringFormat::Literal),
                "Parent" => outlines_id, "Next" => o2,
                "Dest" => vec![p1.into(), "XYZ".into(), 0.into(), 396.into(), Object::Null],
            }),
        );
        let mut t2 = vec![0xFE, 0xFF];
        for u in "الفصل ٢".encode_utf16() {
            t2.extend_from_slice(&u.to_be_bytes());
        }
        doc.objects.insert(
            o2,
            Object::Dictionary(dictionary! {
                "Title" => Object::String(t2, StringFormat::Hexadecimal),
                "Parent" => outlines_id, "Prev" => o1,
                "Dest" => vec![p2.into(), "Fit".into()],
            }),
        );
        doc.objects.insert(outlines_id, Object::Dictionary(dictionary! { "Type" => "Outlines", "First" => o1, "Last" => o2, "Count" => 2 }));
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id, "Outlines" => outlines_id });
        doc.trailer.set("Root", catalog_id);
        let mut buf = Vec::new();
        doc.save_to(&mut buf).unwrap();
        buf
    }

    #[test]
    fn geometry_outline_and_text() {
        let bytes = sample_pdf();
        let doc = Document::load_mem(&bytes).unwrap();
        let ids: Vec<ObjectId> = doc.get_pages().values().copied().collect();
        assert_eq!(ids.len(), 2);
        let g1 = page_geom(&doc, ids[0]);
        assert_eq!(g1.crop, [0.0, 0.0, 612.0, 792.0]);
        assert_eq!(page_geom(&doc, ids[1]).rotate, 90);

        let o = outline(&doc);
        assert_eq!(o.len(), 2);
        assert_eq!(o[0].title, "Chapter 1");
        assert_eq!(o[0].page, Some(0));
        assert!((o[0].y.unwrap() - 0.5).abs() < 1e-3);
        assert_eq!(o[1].title, "الفصل ٢");
        assert_eq!(o[1].page, Some(1));

        let mut c = Collector { geom: g1, glyphs: vec![] };
        pdf_extract::output_doc_page(&doc, &mut c, 1).unwrap();
        let pt = PageText::build(c.glyphs);
        assert_eq!(pt.text, "Hello PDF\n");
        // Glyph boxes sit around the baseline y = 700 → normalized ≈ 0.116.
        let r = pt.glyphs[0].rect;
        assert!(r.y0 < 0.116 && r.y1 > 0.116, "{r:?}");
        assert!((r.x0 - 72.0 / 612.0).abs() < 0.01, "{r:?}");
        // Search maps back to glyphs.
        assert_eq!(pt.find(&crate::text::fold("pdf")), vec![(6, 8)]);
    }

    /// One-page documents built in memory: `extra` is added to the page dictionary, `content`
    /// is the page content stream; font /F1 = Helvetica; `xobjects` builds the /XObject resources.
    fn one_page(extra: Dictionary, content: &[u8], xobjects: impl FnOnce(&mut Document) -> Dictionary) -> Document {
        let mut doc = Document::with_version("1.5");
        let xobjects = xobjects(&mut doc);
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" });
        let c = doc.add_object(Stream::new(Dictionary::new(), content.to_vec()));
        let mut page = dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => c,
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id }, "XObject" => xobjects },
        };
        for (k, v) in extra.iter() {
            page.set(k.clone(), v.clone());
        }
        let p = doc.add_object(page);
        doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![p.into()], "Count" => 1 }));
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", cat);
        // Round trip through bytes like a real file.
        let mut buf = Vec::new();
        doc.save_to(&mut buf).unwrap();
        Document::load_mem(&buf).unwrap()
    }

    fn extract_first(mut doc: Document) -> (PageGeom, PageText) {
        crate::repair::prepare(&mut doc);
        let (num, id) = doc.get_pages().into_iter().next().unwrap();
        let g = page_geom(&doc, id);
        let (pt, err) = extract_page(&mut doc, num, id, g);
        assert!(err.is_none(), "{err:?}");
        (g, pt)
    }

    fn rect_of_text(pt: &PageText, needle: &str) -> NRect {
        let start = pt.text.find(needle).unwrap_or_else(|| panic!("{needle:?} not in {:?}", pt.text)) as u32;
        pt.glyphs.iter().find(|g| g.start == start).unwrap().rect
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.01
    }

    #[test]
    fn positions_with_crop_box_offset() {
        // Media 600x800, crop [100 100 500 700] (400 x 600 pt visible), text baseline at (150, 650).
        let crop = dictionary! { "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()], "CropBox" => vec![100.into(), 100.into(), 500.into(), 700.into()] };
        let (g, pt) = extract_first(one_page(crop, b"BT /F1 20 Tf 150 650 Td (Hi) Tj ET", |_| Dictionary::new()));
        assert_eq!(g.view_size(), (400.0, 600.0));
        let r = rect_of_text(&pt, "Hi");
        // x: (150 - 100) / 400; baseline: (700 - 650) / 600 → the box spans it.
        assert!(near(r.x0, 0.125), "{r:?}");
        assert!(r.y0 < 50.0 / 600.0 && r.y1 > 50.0 / 600.0, "{r:?}");
        // The glyph height is about the font size (20 pt of 600).
        assert!(r.h() > 15.0 / 600.0 && r.h() < 25.0 / 600.0, "{r:?}");
    }

    #[test]
    fn positions_on_rotated_page_and_rendered_pixels() {
        let rot = dictionary! { "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()], "Rotate" => 90 };
        // Landscape page stored portrait: the text is drawn going up the unrotated page so that it
        // reads left to right once displayed. Origin (300, 100) → displayed (1 - 700/800, 300/600).
        let (g, pt) = extract_first(one_page(rot, b"BT /F1 20 Tf 0 1 -1 0 300 100 Tm (Hi) Tj ET", |_| Dictionary::new()));
        assert_eq!(g.view_size(), (800.0, 600.0));
        assert_eq!(pt.lines.len(), 1, "{:?}", pt.text);
        let r = rect_of_text(&pt, "Hi");
        assert!(near(r.x0, 0.125), "{r:?}");
        assert!(r.y0 < 0.5 && r.y1 > 0.5, "baseline inside the box: {r:?}");
        assert!(r.h() > 15.0 / 600.0 && r.h() < 25.0 / 600.0, "{r:?}");

        // Rendered pixels: the layout uses the displayed size in points; a click at the glyph's
        // pixel position (any zoom) finds the glyph again.
        let sizes = [(g.view_size().0 as f32, g.view_size().1 as f32)];
        for zoom in [0.5f32, 1.0, 2.37] {
            let l = crate::geom::Layout::new(&sizes, zoom, 900.0);
            let (_, _, w, h) = l.pages[0];
            assert!((w - 800.0 * zoom * crate::geom::PX_PER_PT).abs() < 0.01 && (h - 600.0 * zoom * crate::geom::PX_PER_PT).abs() < 0.01);
            let (dx, dy) = l.to_doc(0, r.cx(), r.cy()).unwrap();
            let (page, nx, ny) = l.hit(dx, dy).unwrap();
            let gi = pt.nearest(nx, ny).unwrap();
            assert_eq!(page, 0);
            assert_eq!(&pt.text[pt.glyphs[gi].start as usize..pt.glyphs[gi].end as usize], "H");
        }
    }

    #[test]
    fn form_xobjects_are_placed_and_images_skipped() {
        // Page: an image, then a form drawn at (200, 300) whose own matrix moves it by (10, 20);
        // the form draws "Form" at (5, 5) with its own font resource.
        let xobjects = |doc: &mut Document| {
            let img = Stream::new(dictionary! { "Type" => "XObject", "Subtype" => "Image", "Width" => 2, "Height" => 2, "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8 }, vec![0, 255, 255, 0]);
            let form_font = dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" };
            let form = Stream::new(
                dictionary! {
                    "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 300.into(), 100.into()],
                    "Matrix" => vec![1.into(), 0.into(), 0.into(), 1.into(), 10.into(), 20.into()],
                    "Resources" => dictionary! { "Font" => dictionary! { "FX" => form_font } },
                },
                b"BT /FX 12 Tf 5 5 Td (Form) Tj ET".to_vec(),
            );
            let mut xo = Dictionary::new();
            xo.set("Im1", doc.add_object(img));
            xo.set("Fm1", doc.add_object(form));
            xo
        };
        let content = b"q 100 0 0 100 0 0 cm /Im1 Do Q BT /F1 12 Tf 72 700 Td (Page) Tj ET q 1 0 0 1 200 300 cm /Fm1 Do Q";
        let media = dictionary! { "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()] };
        let (_, pt) = extract_first(one_page(media, content, xobjects));
        assert!(pt.text.contains("Page") && pt.text.contains("Form"), "{:?}", pt.text);
        let r = rect_of_text(&pt, "Form");
        // Origin (200 + 10 + 5, 300 + 20 + 5) = (215, 325).
        assert!(near(r.x0, 215.0 / 612.0), "{r:?}");
        assert!(r.y0 < (792.0 - 325.0) / 792.0 && r.y1 > (792.0 - 325.0) / 792.0, "{r:?}");
    }

    #[test]
    fn empty_to_unicode_rebuilt_from_embedded_font() {
        // Needs a TrueType font with a cmap: Arial from Windows (skipped where it is missing).
        let Ok(ttf) = std::fs::read(r"C:\Windows\Fonts\arial.ttf") else { return };
        let face = ttf_parser::Face::parse(&ttf, 0).unwrap();
        let gid = |c: char| face.glyph_index(c).unwrap().0;
        // "OK سلام" as a PDF generator draws it: Latin, then the shaped Arabic glyphs in visual
        // order (meem final, alef final, lam initial... here: isolated/positional forms).
        let codes = [gid('O'), gid('K'), gid(' '), gid('\u{FEE1}'), gid('\u{FE8E}'), gid('\u{FEDF}'), gid('\u{FEB3}')];
        let hex: String = codes.iter().map(|g| format!("{g:04X}")).collect();
        let mut doc = Document::with_version("1.5");
        let ff = doc.add_object(Stream::new(dictionary! { "Length1" => ttf.len() as i64 }, ttf.clone()));
        let fd = doc.add_object(dictionary! { "Type" => "FontDescriptor", "FontName" => "ABCDEE+Arial", "Flags" => 32, "FontBBox" => vec![0.into(), 0.into(), 1000.into(), 1000.into()], "ItalicAngle" => 0, "Ascent" => 728, "Descent" => -210, "CapHeight" => 716, "StemV" => 80, "FontFile2" => ff });
        let cid = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => "ABCDEE+Arial", "CIDSystemInfo" => dictionary! { "Registry" => Object::string_literal("Adobe"), "Ordering" => Object::string_literal("Identity"), "Supplement" => 0 }, "FontDescriptor" => fd, "DW" => 600, "CIDToGIDMap" => "Identity" });
        let empty_cmap = b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /Adobe-Identity-UCS def /CMapType 2 def 1 begincodespacerange <0000> <FFFF> endcodespacerange endcmap CMapName currentdict /CMap defineresource pop end end".to_vec();
        let tu = doc.add_object(Stream::new(Dictionary::new(), empty_cmap));
        let f0 = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "ABCDEE+Arial", "Encoding" => "Identity-H", "DescendantFonts" => vec![cid.into()], "ToUnicode" => tu });
        let pages_id = doc.new_object_id();
        let content = format!("BT /F0 20 Tf 72 700 Td <{hex}> Tj ET");
        let c = doc.add_object(Stream::new(Dictionary::new(), content.into_bytes()));
        let p = doc.add_object(dictionary! { "Type" => "Page", "Parent" => pages_id, "Contents" => c, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()], "Resources" => dictionary! { "Font" => dictionary! { "F0" => f0 } } });
        doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![p.into()], "Count" => 1 }));
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", cat);
        // Without the repair pdf-extract decodes every glyph to "" (nothing to select).
        let (num, id) = doc.get_pages().into_iter().next().unwrap();
        let g = page_geom(&doc, id);
        assert!(page_text(&doc, num, g).0.text.trim().is_empty());
        let (_, pt) = extract_first(doc);
        assert!(pt.text.contains("OK"), "{:?}", pt.text);
        assert!(pt.text.contains("سلام"), "{:?}", pt.text);
    }

    #[test]
    fn chapters_from_outline() {
        let d = DocText {
            geoms: vec![PageGeom::default(); 10],
            outline: vec![
                OutlineItem { title: "A".into(), depth: 0, page: Some(0), y: None },
                OutlineItem { title: "A.1".into(), depth: 1, page: Some(2), y: None },
                OutlineItem { title: "B".into(), depth: 0, page: Some(5), y: None },
            ],
            ..Default::default()
        };
        assert_eq!(d.chapter_of(3), Some((0, 4, "A".into())));
        assert_eq!(d.chapter_of(7), Some((5, 9, "B".into())));
    }

    #[test]
    fn pdf_strings() {
        assert_eq!(decode_pdf_string(b"Caf\xe9"), "Café");
        assert_eq!(decode_pdf_string(&[0xFE, 0xFF, 0x06, 0x27]), "ا");
    }
}
