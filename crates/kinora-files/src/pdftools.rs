//! PDF tools on top of `lopdf` (same version as `kinora-pdf`): merge, split (ranges / every N
//! pages), extract pages, rotate pages, images → PDF. Inputs are never changed; results get a
//! free name. Page attributes inherited from the page tree (resources, media box, rotation) are
//! copied onto each page first, so pages keep their look when moved into a new tree.
//! Password-protected PDFs (a password is needed to open them) are refused with a clear error.

use std::io::Write;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use lopdf::{dictionary, Document, Object, ObjectId, Stream};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::fsx::{self, file_name, split_name};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Is this a `.pdf` file name?
pub fn is_pdf(p: &Path) -> bool {
    split_name(&file_name(p), false).1.eq_ignore_ascii_case("pdf")
}

/// Open a PDF for editing (refuses ones that need a password).
pub fn load(path: &Path) -> Result<Document, String> {
    let doc = Document::load(path).map_err(|e| format!("{}: {e}", file_name(path)))?;
    if doc.trailer.get(b"Encrypt").is_ok() {
        return Err(kinora_shell_core::trf!("%ls: protected with a password", file_name(path)));
    }
    Ok(doc)
}

/// Number of pages (reads only what is needed).
pub fn page_count(path: &Path) -> Result<u32, String> {
    match Document::load_metadata(path) {
        Ok(m) => Ok(m.page_count),
        Err(_) => load(path).map(|d| d.get_pages().len() as u32),
    }
}

/// Copy inherited page attributes onto every page.
fn flatten_inherited(doc: &mut Document) {
    let pages: Vec<ObjectId> = doc.page_iter().collect();
    for pid in pages {
        let mut add: Vec<(&[u8], Object)> = Vec::new();
        let Ok(page) = doc.get_dictionary(pid) else { continue };
        for key in [&b"Resources"[..], b"MediaBox", b"CropBox", b"Rotate"] {
            if page.has(key) {
                continue;
            }
            let mut parent = page.get(b"Parent").and_then(Object::as_reference).ok();
            let mut guard = 0;
            while let Some(p) = parent {
                guard += 1;
                let Ok(pd) = doc.get_dictionary(p) else { break };
                if let Ok(v) = pd.get(key) {
                    add.push((key, v.clone()));
                    break;
                }
                if guard > 64 {
                    break;
                }
                parent = pd.get(b"Parent").and_then(Object::as_reference).ok();
            }
        }
        let has_media = page.has(b"MediaBox") || add.iter().any(|(k, _)| *k == b"MediaBox");
        if let Ok(page) = doc.get_dictionary_mut(pid) {
            for (k, v) in add {
                page.set(k.to_vec(), v);
            }
            if !has_media {
                page.set("MediaBox", vec![0.into(), 0.into(), 612.into(), 792.into()]);
            }
        }
    }
}

/// Make `pages` (in this order) the document's whole page tree; drop outline / structure that
/// would point at removed pages; remove unreachable objects.
fn set_pages(doc: &mut Document, pages: &[ObjectId]) -> Result<(), String> {
    let pages_id = doc.new_object_id();
    for &p in pages {
        doc.get_dictionary_mut(p).map_err(err)?.set("Parent", pages_id);
    }
    let kids: Vec<Object> = pages.iter().map(|&p| Object::Reference(p)).collect();
    doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => pages.len() as i64 }));
    let root = doc.trailer.get(b"Root").and_then(Object::as_reference).ok().filter(|r| doc.get_dictionary(*r).is_ok());
    let root = match root {
        Some(r) => r,
        None => {
            let r = doc.add_object(dictionary! { "Type" => "Catalog" });
            doc.trailer.set("Root", r);
            r
        }
    };
    let cat = doc.get_dictionary_mut(root).map_err(err)?;
    cat.set("Pages", pages_id);
    for k in [&b"Outlines"[..], b"Names", b"Dests", b"StructTreeRoot", b"OpenAction", b"PageLabels", b"AcroForm"] {
        cat.remove(k);
    }
    doc.prune_objects();
    doc.renumber_objects();
    Ok(())
}

fn save(doc: &mut Document, out: &Path) -> Result<(), String> {
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d).map_err(err)?;
    }
    let mut buf = Vec::new();
    doc.save_to(&mut buf).map_err(err)?;
    let mut f = std::fs::File::options().write(true).create_new(true).open(out).map_err(|e| format!("{}: {e}", file_name(out)))?;
    f.write_all(&buf).map_err(err)
}

/// A free file name `<dir>\<name>.pdf`.
pub fn output_path(dir: &Path, name: &str) -> PathBuf {
    fsx::unique_path(&dir.join(format!("{name}.pdf")))
}

fn stem(p: &Path) -> String {
    let n = file_name(p);
    split_name(&n, false).0.to_owned()
}

/// Merge `inputs` in order into `out`. Returns the page count.
pub fn merge(inputs: &[PathBuf], out: &Path) -> Result<u32, String> {
    if inputs.len() < 2 {
        return Err("Choose at least two PDF files".into());
    }
    let mut target = Document::with_version("1.5");
    let mut next_id = 1;
    let mut all_pages = Vec::new();
    for p in inputs {
        let mut doc = load(p)?;
        flatten_inherited(&mut doc);
        doc.renumber_objects_with(next_id);
        let max = doc.objects.keys().map(|k| k.0).max().unwrap_or(next_id);
        next_id = max + 1;
        all_pages.extend(doc.page_iter());
        if doc.version > target.version {
            target.version = doc.version.clone();
        }
        target.objects.extend(doc.objects);
    }
    target.max_id = next_id - 1;
    let cat = target.add_object(dictionary! { "Type" => "Catalog" });
    target.trailer.set("Root", cat);
    set_pages(&mut target, &all_pages)?;
    save(&mut target, out)?;
    Ok(all_pages.len() as u32)
}

/// Parse `"1-3, 5, 8-"` (pages counted from 1; `8-` = to the end, `-3` = from the start).
pub fn parse_pages(spec: &str, total: u32) -> Result<Vec<RangeInclusive<u32>>, String> {
    let mut out = Vec::new();
    for part in spec.split([',', '،', ';']).map(str::trim).filter(|s| !s.is_empty()) {
        // Arabic-Indic digits are fine too
        let part: String = part.chars().map(|c| fsx::arabic_digit(c).and_then(|d| char::from_digit(d, 10)).unwrap_or(c)).collect();
        let num = |s: &str, def: u32| -> Result<u32, String> {
            let s = s.trim();
            if s.is_empty() {
                Ok(def)
            } else {
                s.parse::<u32>().map_err(|_| kinora_shell_core::trf!("\"%ls\" is not a page range", part))
            }
        };
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => (num(a, 1)?, num(b, total)?),
            None => {
                let n = num(&part, 0)?;
                (n, n)
            }
        };
        if a == 0 || b == 0 || a > b || b > total {
            return Err(kinora_shell_core::trf!("\"%ls\" is outside 1–%d", part, total));
        }
        out.push(a..=b);
    }
    if out.is_empty() {
        return Err("Type the pages, for example 1-3, 5".into());
    }
    Ok(out)
}

/// How to split.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SplitMode {
    /// One file per range (`"1-3, 4-10"`).
    Ranges(String),
    /// One file per N pages.
    Every(u32),
    /// One file with these pages, in this order.
    Extract(String),
}

/// Page numbers of each output file.
pub fn split_plan(total: u32, mode: &SplitMode) -> Result<Vec<Vec<u32>>, String> {
    match mode {
        SplitMode::Ranges(s) => Ok(parse_pages(s, total)?.into_iter().map(|r| r.collect()).collect()),
        SplitMode::Every(n) => {
            let n = (*n).max(1);
            Ok((1..=total).collect::<Vec<u32>>().chunks(n as usize).map(<[u32]>::to_vec).collect())
        }
        SplitMode::Extract(s) => {
            let mut seen = std::collections::HashSet::new();
            let pages: Vec<u32> = parse_pages(s, total)?.into_iter().flatten().filter(|p| seen.insert(*p)).collect();
            Ok(vec![pages])
        }
    }
}

/// `"1-3"`, `"5"`, `"1, 4-6"` for file names.
pub fn pages_label(pages: &[u32]) -> String {
    let mut parts = Vec::new();
    let mut i = 0;
    while i < pages.len() {
        let mut j = i;
        while j + 1 < pages.len() && pages[j + 1] == pages[j] + 1 {
            j += 1;
        }
        parts.push(if i == j { pages[i].to_string() } else { format!("{}-{}", pages[i], pages[j]) });
        i = j + 1;
    }
    parts.join(", ")
}

/// Split / extract into `out_dir`. Returns each written file with its page count.
pub fn split(input: &Path, mode: &SplitMode, out_dir: &Path) -> Result<Vec<(PathBuf, u32)>, String> {
    let mut doc = load(input)?;
    flatten_inherited(&mut doc);
    let ids = doc.get_pages();
    let plan = split_plan(ids.len() as u32, mode)?;
    let base = stem(input);
    let mut out = Vec::new();
    for pages in plan {
        let mut d = doc.clone();
        let sel: Vec<ObjectId> = pages.iter().filter_map(|n| ids.get(n).copied()).collect();
        set_pages(&mut d, &sel)?;
        let path = output_path(out_dir, &format!("{base} ({})", pages_label(&pages)));
        save(&mut d, &path)?;
        out.push((path, sel.len() as u32));
    }
    Ok(out)
}

/// Rotate pages (`pages` empty = all) by a multiple of 90° clockwise into `out`. Returns how
/// many pages turned.
pub fn rotate(input: &Path, pages: &str, degrees: i32, out: &Path) -> Result<u32, String> {
    if degrees.rem_euclid(90) != 0 {
        return Err("Pages turn by 90, 180 or 270 degrees".into());
    }
    let mut doc = load(input)?;
    flatten_inherited(&mut doc);
    let ids = doc.get_pages();
    let chosen: Vec<u32> = if pages.trim().is_empty() { ids.keys().copied().collect() } else { parse_pages(pages, ids.len() as u32)?.into_iter().flatten().collect() };
    let mut n = 0;
    for p in chosen {
        if let Some(&id) = ids.get(&p) {
            let page = doc.get_dictionary_mut(id).map_err(err)?;
            let cur = page.get(b"Rotate").and_then(Object::as_i64).unwrap_or(0);
            page.set("Rotate", (cur + degrees as i64).rem_euclid(360));
            n += 1;
        }
    }
    save(&mut doc, out)?;
    Ok(n)
}

/// Page size for images → PDF.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PageSize {
    /// Page as big as the image (at 96 dpi).
    Fit,
    /// A4, turned to match the image.
    A4,
    /// US Letter, turned to match the image.
    Letter,
}

/// Number of colour components in a baseline / progressive JPEG (`None`: not a JPEG).
fn jpeg_components(b: &[u8]) -> Option<u8> {
    if b.len() < 4 || b[0] != 0xFF || b[1] != 0xD8 {
        return None;
    }
    let mut i = 2;
    while i + 9 < b.len() {
        if b[i] != 0xFF {
            i += 1;
            continue;
        }
        let m = b[i + 1];
        if m == 0xD8 || m == 0x01 || (0xD0..=0xD7).contains(&m) || m == 0xFF {
            i += if m == 0xFF { 1 } else { 2 };
            continue;
        }
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        if (0xC0..=0xC2).contains(&m) {
            return b.get(i + 9).copied();
        }
        i += 2 + len;
    }
    None
}

/// One image as a PDF image XObject: (stream, width, height).
fn image_xobject(path: &Path) -> Result<(Stream, u32, u32), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", file_name(path)))?;
    // Upright, plain RGB / grey JPEG: embed as is (no quality loss).
    if let Some(comp @ (1 | 3)) = jpeg_components(&bytes) {
        let (upright, w, h) = {
            use image::ImageDecoder;
            let reader = image::ImageReader::new(std::io::Cursor::new(&bytes)).with_guessed_format().map_err(err)?;
            let mut dec = reader.into_decoder().map_err(err)?;
            let upright = dec.orientation().map(|o| o == image::metadata::Orientation::NoTransforms).unwrap_or(true);
            let (w, h) = dec.dimensions();
            (upright, w, h)
        };
        if upright {
            let dict = dictionary! {
                "Type" => "XObject", "Subtype" => "Image", "Width" => w as i64, "Height" => h as i64,
                "ColorSpace" => if comp == 1 { "DeviceGray" } else { "DeviceRGB" }, "BitsPerComponent" => 8, "Filter" => "DCTDecode",
            };
            let mut s = Stream::new(dict, bytes);
            s.allows_compression = false;
            return Ok((s, w, h));
        }
    }
    let (img, _) = crate::images::load_upright(path, false).map_err(|e| format!("{}: {e}", file_name(path)))?;
    let (w, h) = (img.width(), img.height());
    let rgba = img.to_rgba8();
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for p in rgba.pixels() {
        let a = p[3] as u32;
        for c in 0..3 {
            rgb.push(((p[c] as u32 * a + 255 * (255 - a) + 127) / 255) as u8);
        }
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(&rgb).map_err(err)?;
    let data = z.finish().map_err(err)?;
    let dict = dictionary! {
        "Type" => "XObject", "Subtype" => "Image", "Width" => w as i64, "Height" => h as i64,
        "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8, "Filter" => "FlateDecode",
    };
    let mut s = Stream::new(dict, data);
    s.allows_compression = false;
    Ok((s, w, h))
}

/// Page (width, height) and image placement (x, y, w, h) in points.
pub fn layout(img_w: u32, img_h: u32, size: PageSize, margin: f32) -> ((f32, f32), (f32, f32, f32, f32)) {
    let natural = (img_w as f32 * 0.75, img_h as f32 * 0.75); // 96 dpi
    let (pw, ph) = match size {
        PageSize::Fit => (natural.0 + 2.0 * margin, natural.1 + 2.0 * margin),
        PageSize::A4 | PageSize::Letter => {
            let (a, b) = if size == PageSize::A4 { (595.28, 841.89) } else { (612.0, 792.0) };
            if img_w > img_h {
                (b, a)
            } else {
                (a, b)
            }
        }
    };
    let (aw, ah) = ((pw - 2.0 * margin).max(1.0), (ph - 2.0 * margin).max(1.0));
    let s = (aw / natural.0).min(ah / natural.1).min(1.0);
    let (w, h) = (natural.0 * s, natural.1 * s);
    ((pw, ph), ((pw - w) / 2.0, (ph - h) / 2.0, w, h))
}

/// One page per image into `out`. Returns the page count.
pub fn images_to_pdf(images: &[PathBuf], size: PageSize, margin: f32, out: &Path) -> Result<u32, String> {
    if images.is_empty() {
        return Err("Choose at least one image".into());
    }
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let mut kids = Vec::new();
    for path in images {
        let (stream, w, h) = image_xobject(path)?;
        let img_id = doc.add_object(stream);
        let ((pw, ph), (x, y, iw, ih)) = layout(w, h, size, margin);
        let content = format!("q {iw:.3} 0 0 {ih:.3} {x:.3} {y:.3} cm /Im0 Do Q");
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
        let page = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), Object::Real(pw), Object::Real(ph)],
            "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => img_id } },
            "Contents" => content_id,
        });
        kids.push(Object::Reference(page));
    }
    let n = kids.len();
    doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => n as i64 }));
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat);
    save(&mut doc, out)?;
    Ok(n as u32)
}

// ---- requests from the Explorer menu -----------------------------------------------------------

static REQUESTS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Queue PDFs (or images) for the view (`pdfmerge:<paths>` route) and wake it.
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

    /// A PDF with `n` pages, each with its number as text; inherited MediaBox / Resources.
    fn make_pdf(path: &Path, n: u32, tag: &str) {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" });
        let resources = doc.add_object(dictionary! { "Font" => dictionary! { "F1" => font } });
        let mut kids = Vec::new();
        for i in 1..=n {
            let text = format!("BT /F1 24 Tf 72 700 Td ({tag} page {i}) Tj ET");
            let c = doc.add_object(Stream::new(dictionary! {}, text.into_bytes()));
            let p = doc.add_object(dictionary! { "Type" => "Page", "Parent" => pages_id, "Contents" => c });
            kids.push(Object::Reference(p));
        }
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => kids, "Count" => n as i64, "Resources" => resources,
                "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()], "Rotate" => 90,
            }),
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", cat);
        doc.save(path).unwrap();
    }

    fn page_texts(path: &Path) -> Vec<String> {
        let doc = Document::load(path).unwrap();
        doc.page_iter().map(|p| String::from_utf8_lossy(&doc.get_page_content(p).unwrap()).into_owned()).collect()
    }

    #[test]
    fn ranges() {
        assert_eq!(parse_pages("1-3, 5, 8-", 10).unwrap(), vec![1..=3, 5..=5, 8..=10]);
        assert_eq!(parse_pages("-2", 10).unwrap(), vec![1..=2]);
        assert_eq!(parse_pages("١-٣، ٥", 10).unwrap(), vec![1..=3, 5..=5]);
        assert!(parse_pages("0", 10).is_err());
        assert!(parse_pages("4-2", 10).is_err());
        assert!(parse_pages("11", 10).is_err());
        assert!(parse_pages("x", 10).is_err());
        assert!(parse_pages(" ", 10).is_err());
        assert_eq!(split_plan(7, &SplitMode::Every(3)).unwrap(), vec![vec![1, 2, 3], vec![4, 5, 6], vec![7]]);
        assert_eq!(split_plan(9, &SplitMode::Extract("3, 1-2, 3".into())).unwrap(), vec![vec![3, 1, 2]]);
        assert_eq!(pages_label(&[1, 2, 3, 5, 7, 8]), "1-3, 5, 7-8");
    }

    #[test]
    fn merge_and_split_generated_pdfs() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.pdf");
        let b = d.path().join("ب.pdf");
        make_pdf(&a, 3, "A");
        make_pdf(&b, 2, "B");
        assert_eq!(page_count(&a).unwrap(), 3);

        let out = output_path(d.path(), "merged");
        assert_eq!(merge(&[b.clone(), a.clone()], &out).unwrap(), 5);
        let texts = page_texts(&out);
        assert_eq!(texts.len(), 5);
        assert!(texts[0].contains("B page 1") && texts[2].contains("A page 1") && texts[4].contains("A page 3"));
        // inherited attributes survived the new page tree
        let doc = Document::load(&out).unwrap();
        for p in doc.page_iter() {
            let pd = doc.get_dictionary(p).unwrap();
            assert!(pd.has(b"MediaBox") && pd.has(b"Resources"));
            assert_eq!(pd.get(b"Rotate").unwrap().as_i64().unwrap(), 90);
        }
        assert!(merge(std::slice::from_ref(&a), &output_path(d.path(), "x")).is_err());

        let parts = split(&out, &SplitMode::Ranges("1-2, 4-".into()), d.path()).unwrap();
        assert_eq!(parts.iter().map(|p| p.1).collect::<Vec<_>>(), vec![2, 2]);
        assert_eq!(file_name(&parts[0].0), "merged (1-2).pdf");
        let t = page_texts(&parts[1].0);
        assert!(t[0].contains("A page 2") && t[1].contains("A page 3"));

        let every = split(&out, &SplitMode::Every(2), d.path()).unwrap();
        assert_eq!(every.iter().map(|p| p.1).collect::<Vec<_>>(), vec![2, 2, 1]);

        let ex = split(&out, &SplitMode::Extract("5, 1".into()), d.path()).unwrap();
        let t = page_texts(&ex[0].0);
        assert_eq!(t.len(), 2);
        assert!(t[0].contains("A page 3") && t[1].contains("B page 1"));
        // the extracted file does not carry the dropped pages
        assert!(std::fs::metadata(&ex[0].0).unwrap().len() < std::fs::metadata(&out).unwrap().len());
    }

    #[test]
    fn rotate_pages() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.pdf");
        make_pdf(&a, 3, "A");
        let out = output_path(d.path(), "a (rotated)");
        assert_eq!(rotate(&a, "2-3", 270, &out).unwrap(), 2);
        let doc = Document::load(&out).unwrap();
        let rot: Vec<i64> = doc.page_iter().map(|p| doc.get_dictionary(p).unwrap().get(b"Rotate").unwrap().as_i64().unwrap()).collect();
        assert_eq!(rot, vec![90, 0, 0]);
        assert!(rotate(&a, "", 45, &output_path(d.path(), "bad")).is_err());
    }

    #[test]
    fn images_become_pages() {
        let d = tempfile::tempdir().unwrap();
        let png = d.path().join("p.png");
        image::RgbaImage::from_pixel(200, 100, image::Rgba([0, 128, 255, 128])).save(&png).unwrap();
        let jpg = d.path().join("j.jpg");
        image::RgbImage::from_pixel(60, 90, image::Rgb([10, 20, 30])).save(&jpg).unwrap();
        let out = output_path(d.path(), "images");
        assert_eq!(images_to_pdf(&[png, jpg], PageSize::A4, 36.0, &out).unwrap(), 2);
        let doc = Document::load(&out).unwrap();
        assert_eq!(doc.get_pages().len(), 2);
        // first page landscape (wide image), second portrait
        let mb = |i: usize| {
            let id = doc.page_iter().nth(i).unwrap();
            let a = doc.get_dictionary(id).unwrap().get(b"MediaBox").unwrap().as_array().unwrap().clone();
            (a[2].as_float().unwrap(), a[3].as_float().unwrap())
        };
        assert!(mb(0).0 > mb(0).1);
        assert!(mb(1).0 < mb(1).1);
        assert_eq!(jpeg_components(&std::fs::read(d.path().join("j.jpg")).unwrap()), Some(3));
        // layout never enlarges past 96 dpi and keeps the margin
        let ((pw, ph), (x, y, w, h)) = layout(4000, 3000, PageSize::A4, 36.0);
        assert!((pw - 841.89).abs() < 0.01 && (ph - 595.28).abs() < 0.01);
        assert!(x >= 35.9 && y >= 35.9 && w <= pw - 71.9 && h <= ph - 71.9);
        let (_, (_, _, w2, h2)) = layout(100, 100, PageSize::A4, 36.0);
        assert_eq!((w2, h2), (75.0, 75.0));
    }
}
