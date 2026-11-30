//! Exports: notes + clips as Markdown or HTML (images copied next to the file), and an
//! **annotated copy** of the PDF with the highlights / underlines / strike-throughs / notes written
//! as real PDF annotations (with appearance streams, so every viewer shows them). The original
//! file is never modified.

use crate::geom::PageGeom;
use crate::store::{Annot, AnnotStore, Kind};
use pdf_extract::{dictionary, Dictionary, Object, Stream, StringFormat};
use std::path::{Path, PathBuf};

fn md_escape_line(s: &str) -> String {
    s.replace('\r', "").lines().map(|l| l.trim_end()).collect::<Vec<_>>().join(" ")
}

fn html_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            c => o.push(c),
        }
    }
    o
}

/// Labels used in exports (already translated by the caller).
pub struct Labels {
    pub title: String,
    pub page: String,
    pub note: String,
    pub tags: String,
    pub exported: String,
}

/// Copy the images of `items` into `<stem>_files\`; returns the folder name (relative).
fn copy_images(store: &AnnotStore, items: &[&Annot], out: &Path) -> std::io::Result<String> {
    let stem = out.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "notes".into());
    let folder = format!("{stem}_files");
    let any = items.iter().any(|a| !a.images.is_empty());
    if any {
        let dir = out.parent().unwrap_or(Path::new(".")).join(&folder);
        std::fs::create_dir_all(&dir)?;
        for a in items {
            for img in &a.images {
                if crate::store::is_safe_name(img) {
                    let src = store.image_path(img);
                    if src.exists() {
                        std::fs::copy(&src, dir.join(img))?;
                    }
                }
            }
        }
    }
    Ok(folder)
}

/// Markdown export.
pub fn markdown(store: &AnnotStore, items: &[&Annot], labels: &Labels, out: &Path) -> std::io::Result<()> {
    let folder = copy_images(store, items, out)?;
    let mut s = format!("# {}\n\n_{}_\n", labels.title, labels.exported);
    let mut page = u32::MAX;
    for a in items {
        if a.page != page {
            page = a.page;
            s.push_str(&format!("\n## {} {}\n\n", labels.page, page + 1));
        }
        let kind = match a.kind {
            Kind::Highlight => "==",
            _ => "",
        };
        if !a.text.trim().is_empty() {
            s.push_str(&format!("> {kind}{}{kind}\n", md_escape_line(&a.text)));
            if !a.note.trim().is_empty() {
                s.push('\n');
            }
        }
        if !a.note.trim().is_empty() {
            for l in a.note.trim().lines() {
                s.push_str(l.trim_end());
                s.push_str("  \n");
            }
        }
        for img in &a.images {
            s.push_str(&format!("\n![]({}/{})\n", folder.replace(' ', "%20"), img));
        }
        if !a.tags.is_empty() {
            s.push_str(&format!("\n{}: {}\n", labels.tags, a.tags.iter().map(|t| format!("#{t}")).collect::<Vec<_>>().join(" ")));
        }
        s.push_str("\n---\n\n");
    }
    kinora_shell_core::util::write_atomic(out, s.as_bytes())
}

/// HTML export (self-contained page; images in the `_files` folder). `rtl` sets the page direction.
pub fn html(store: &AnnotStore, items: &[&Annot], labels: &Labels, out: &Path, rtl: bool) -> std::io::Result<()> {
    let folder = copy_images(store, items, out)?;
    let mut s = String::new();
    s.push_str(&format!(
        "<!doctype html>\n<html dir=\"{}\"><head><meta charset=\"utf-8\"><title>{}</title>\n<style>\
         body{{font-family:'Segoe UI',Tahoma,sans-serif;max-width:860px;margin:32px auto;padding:0 16px;color:#1d1d22;line-height:1.55}}\
         h1{{font-size:24px}}h2{{font-size:17px;margin-top:28px;border-bottom:1px solid #ddd;padding-bottom:4px}}\
         .a{{margin:12px 0;padding:10px 12px;border-radius:8px;background:#f6f6f8}}\
         blockquote{{margin:0 0 6px;padding:2px 8px;unicode-bidi:plaintext}}\
         .n{{white-space:pre-wrap;unicode-bidi:plaintext}}.t{{color:#666;font-size:13px}}img{{max-width:100%;border:1px solid #ddd;border-radius:6px;margin-top:6px}}\
         </style></head><body>\n<h1>{}</h1><p class=\"t\">{}</p>\n",
        if rtl { "rtl" } else { "ltr" },
        html_escape(&labels.title),
        html_escape(&labels.title),
        html_escape(&labels.exported)
    ));
    let mut page = u32::MAX;
    for a in items {
        if a.page != page {
            page = a.page;
            s.push_str(&format!("<h2>{} {}</h2>\n", html_escape(&labels.page), page + 1));
        }
        let color = format!("#{:06x}", a.color.rgb());
        s.push_str("<div class=\"a\">");
        if !a.text.trim().is_empty() {
            let style = match a.kind {
                Kind::Highlight => format!("background:{color}66"),
                Kind::Underline => format!("text-decoration:underline {color} 2px"),
                Kind::Strike => "text-decoration:line-through".to_owned(),
                _ => format!("border-inline-start:3px solid {color}"),
            };
            s.push_str(&format!("<blockquote style=\"{style}\">{}</blockquote>", html_escape(a.text.trim())));
        }
        if !a.note.trim().is_empty() {
            s.push_str(&format!("<div class=\"n\">{}</div>", html_escape(a.note.trim())));
        }
        for img in &a.images {
            s.push_str(&format!("<img src=\"{}/{}\" alt=\"\">", html_escape(&folder), html_escape(img)));
        }
        if !a.tags.is_empty() {
            s.push_str(&format!("<div class=\"t\">{}: {}</div>", html_escape(&labels.tags), html_escape(&a.tags.iter().map(|t| format!("#{t}")).collect::<Vec<_>>().join(" "))));
        }
        s.push_str("</div>\n");
    }
    s.push_str("</body></html>\n");
    kinora_shell_core::util::write_atomic(out, s.as_bytes())
}

fn pdf_text(s: &str) -> Object {
    // UTF-16BE with BOM: safe for any script.
    let mut b = vec![0xFE, 0xFF];
    for u in s.encode_utf16() {
        b.extend_from_slice(&u.to_be_bytes());
    }
    Object::String(b, StringFormat::Hexadecimal)
}

fn reals(v: &[f64]) -> Object {
    Object::Array(v.iter().map(|x| Object::Real(*x as f32)).collect())
}

fn rgbf(c: u32) -> [f64; 3] {
    [((c >> 16) & 255) as f64 / 255.0, ((c >> 8) & 255) as f64 / 255.0, (c & 255) as f64 / 255.0]
}

fn pdf_date() -> String {
    let t = crate::store::now() as i64;
    // Civil date from days since epoch (UTC).
    let days = t.div_euclid(86_400);
    let secs = t.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("D:{y:04}{m:02}{d:02}{:02}{:02}{:02}Z", secs / 3600, (secs / 60) % 60, secs % 60)
}

/// Write `src` with the annotations of `store` to `out` (a new file). Returns how many
/// annotations were written.
pub fn annotated_copy(src: &Path, store: &AnnotStore, out: &Path) -> Result<usize, String> {
    if same_file(src, out) {
        return Err("Choose a different file name: the original PDF is never overwritten.".into());
    }
    let mut doc = crate::extract::load(src)?;
    if doc.was_encrypted() {
        // Contents were decrypted on load; write the copy unencrypted.
        doc.trailer.remove(b"Encrypt");
    }
    let pages: Vec<(u32, pdf_extract::ObjectId)> = doc.get_pages().into_iter().collect();
    let geoms: Vec<PageGeom> = pages.iter().map(|(_, id)| crate::extract::page_geom(&doc, *id)).collect();
    let date = pdf_date();
    let mut count = 0;
    for a in &store.data.items {
        let Some(&(_, page_id)) = pages.get(a.page as usize) else { continue };
        let g = geoms[a.page as usize];
        let Some(annot) = build_annot(&mut doc, a, &g, &date) else { continue };
        let annot_id = doc.add_object(annot);
        let Ok(page) = doc.get_dictionary_mut(page_id) else { continue };
        // /Annots may be missing, a direct array or a reference to an array.
        match page.get(b"Annots").cloned() {
            Ok(Object::Array(mut arr)) => {
                arr.push(Object::Reference(annot_id));
                page.set("Annots", Object::Array(arr));
            }
            Ok(Object::Reference(r)) => {
                if let Ok(Object::Array(arr)) = doc.get_object_mut(r) {
                    arr.push(Object::Reference(annot_id));
                } else if let Ok(page) = doc.get_dictionary_mut(page_id) {
                    page.set("Annots", Object::Array(vec![Object::Reference(annot_id)]));
                }
            }
            _ => page.set("Annots", Object::Array(vec![Object::Reference(annot_id)])),
        }
        count += 1;
    }
    let tmp = out.with_extension("pdf.tmp");
    doc.save(&tmp).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, out).map_err(|e| e.to_string())?;
    Ok(count)
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

fn build_annot(doc: &mut pdf_extract::Document, a: &Annot, g: &PageGeom, date: &str) -> Option<Dictionary> {
    let color = rgbf(a.color.rgb());
    let contents = if a.note.trim().is_empty() { String::new() } else { a.note.trim().to_owned() };
    let mut d = dictionary! {
        "Type" => "Annot",
        "F" => 4,
        "T" => pdf_text("Kinora"),
        "M" => Object::string_literal(date.as_bytes().to_vec()),
        "C" => reals(&color),
    };
    if !contents.is_empty() {
        d.set("Contents", pdf_text(&contents));
    }
    match a.kind {
        Kind::Highlight | Kind::Underline | Kind::Strike => {
            if a.rects.is_empty() {
                return None;
            }
            let mut quads = Vec::with_capacity(a.rects.len() * 8);
            let mut bbox = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
            for r in &a.rects {
                quads.extend_from_slice(&g.nrect_to_quad(r));
                let u = g.nrect_to_user(r);
                bbox = [bbox[0].min(u[0]), bbox[1].min(u[1]), bbox[2].max(u[2]), bbox[3].max(u[3])];
            }
            let sub = match a.kind {
                Kind::Highlight => "Highlight",
                Kind::Underline => "Underline",
                _ => "StrikeOut",
            };
            d.set("Subtype", Object::Name(sub.as_bytes().to_vec()));
            d.set("Rect", reals(&bbox));
            d.set("QuadPoints", reals(&quads));
            if a.kind == Kind::Highlight {
                d.set("CA", Object::Real(1.0));
            }
            // Appearance stream in user space (BBox = Rect, Matrix identity).
            let mut ops = String::from("q\n");
            match a.kind {
                Kind::Highlight => {
                    ops.push_str("/GS0 gs\n");
                    ops.push_str(&format!("{:.3} {:.3} {:.3} rg\n", color[0], color[1], color[2]));
                    for q in quads.chunks(8) {
                        ops.push_str(&format!("{:.2} {:.2} m {:.2} {:.2} l {:.2} {:.2} l {:.2} {:.2} l h f\n", q[0], q[1], q[2], q[3], q[6], q[7], q[4], q[5]));
                    }
                }
                _ => {
                    ops.push_str(&format!("{:.3} {:.3} {:.3} RG\n", color[0], color[1], color[2]));
                    for q in quads.chunks(8) {
                        // Line from lower-left→lower-right (underline) or mid-left→mid-right.
                        let t = if a.kind == Kind::Underline { 0.08 } else { 0.5 };
                        let lx0 = q[4] + (q[0] - q[4]) * t;
                        let ly0 = q[5] + (q[1] - q[5]) * t;
                        let lx1 = q[6] + (q[2] - q[6]) * t;
                        let ly1 = q[7] + (q[3] - q[7]) * t;
                        let h = ((q[0] - q[4]).powi(2) + (q[1] - q[5]).powi(2)).sqrt();
                        ops.push_str(&format!("{:.2} w {:.2} {:.2} m {:.2} {:.2} l S\n", (h * 0.07).max(0.6), lx0, ly0, lx1, ly1));
                    }
                }
            }
            ops.push_str("Q\n");
            let gs = dictionary! { "Type" => "ExtGState", "BM" => "Multiply", "ca" => Object::Real(0.45), "CA" => Object::Real(0.45) };
            let res = dictionary! { "ExtGState" => dictionary! { "GS0" => gs } };
            let ap = Stream::new(
                dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => reals(&bbox), "Resources" => res },
                ops.into_bytes(),
            );
            let ap_id = doc.add_object(ap);
            d.set("AP", dictionary! { "N" => ap_id });
        }
        Kind::Note | Kind::PageNote => {
            let (nx, ny) = match (a.point, a.rects.first()) {
                (Some(p), _) => (p[0], p[1]),
                (None, Some(r)) => (r.x1, r.y0),
                (None, None) => (0.02, 0.02),
            };
            let (x, y) = g.norm_to_user(nx as f64, ny as f64);
            d.set("Subtype", "Text");
            d.set("Name", if a.kind == Kind::PageNote { "Note" } else { "Comment" });
            d.set("Rect", reals(&[x, y - 20.0, x + 20.0, y]));
            d.set("Open", false);
            let mut c = contents.clone();
            if !a.text.trim().is_empty() {
                c = format!("“{}”\n{}", a.text.trim(), c);
            }
            if !a.tags.is_empty() {
                c.push_str(&format!("\n#{}", a.tags.join(" #")));
            }
            d.set("Contents", pdf_text(c.trim()));
        }
        Kind::Clip => {
            let r = a.rects.first()?;
            let u = g.nrect_to_user(r);
            d.set("Subtype", "Square");
            d.set("Rect", reals(&u));
            d.set("BS", dictionary! { "W" => 1 });
            let ops = format!("q {:.3} {:.3} {:.3} RG 1 w {:.2} {:.2} {:.2} {:.2} re S Q\n", color[0], color[1], color[2], u[0] + 0.5, u[1] + 0.5, u[2] - u[0] - 1.0, u[3] - u[1] - 1.0);
            let ap = Stream::new(dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => reals(&u) }, ops.into_bytes());
            let ap_id = doc.add_object(ap);
            d.set("AP", dictionary! { "N" => ap_id });
        }
    }
    Some(d)
}

/// Suggested file names next to the PDF.
pub fn default_name(pdf: &Path, suffix: &str, ext: &str) -> PathBuf {
    let stem = pdf.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "document".into());
    pdf.with_file_name(format!("{stem} {suffix}.{ext}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::NRect;
    use crate::store::Color;

    fn store_with_items(dir: &Path) -> AnnotStore {
        let mut s = AnnotStore::open_in(dir, &"9a".repeat(32));
        let base = Annot {
            id: 0,
            kind: Kind::Highlight,
            page: 0,
            rects: vec![NRect::new(0.1, 0.1, 0.4, 0.13)],
            point: None,
            color: Color::Green,
            text: "Hello <PDF>".into(),
            note: "my note".into(),
            tags: vec!["exam".into()],
            images: vec![],
            ai: None,
            created: 0,
            modified: 0,
        };
        s.add(base.clone());
        s.add(Annot { kind: Kind::Underline, ..base.clone() });
        s.add(Annot { kind: Kind::Note, point: Some([0.5, 0.5]), rects: vec![], page: 1, ..base.clone() });
        s.add(Annot { kind: Kind::PageNote, rects: vec![], text: String::new(), page: 1, ..base });
        s
    }

    #[test]
    fn markdown_and_html() {
        let dir = std::env::temp_dir().join(format!("kinora-pdf-export-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let s = store_with_items(&dir);
        let items = s.list(&Default::default());
        let labels = Labels { title: "Doc".into(), page: "Page".into(), note: "Note".into(), tags: "Tags".into(), exported: "x".into() };
        let md = dir.join("notes.md");
        markdown(&s, &items, &labels, &md).unwrap();
        let t = std::fs::read_to_string(&md).unwrap();
        assert!(t.contains("## Page 1") && t.contains("## Page 2") && t.contains("> ==Hello <PDF>==") && t.contains("#exam"));
        let h = dir.join("notes.html");
        html(&s, &items, &labels, &h, true).unwrap();
        let t = std::fs::read_to_string(&h).unwrap();
        assert!(t.contains("dir=\"rtl\"") && t.contains("Hello &lt;PDF&gt;"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn annotated_copy_round_trip() {
        let dir = std::env::temp_dir().join(format!("kinora-pdf-annot-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let src = dir.join("in.pdf");
        std::fs::write(&src, crate::extract::tests::sample_pdf()).unwrap();
        let before = std::fs::read(&src).unwrap();
        let s = store_with_items(&dir);
        let out = dir.join("out.pdf");
        assert!(annotated_copy(&src, &s, &src).is_err());
        assert_eq!(annotated_copy(&src, &s, &out).unwrap(), 4);
        assert_eq!(std::fs::read(&src).unwrap(), before, "original untouched");
        let doc = pdf_extract::Document::load(&out).unwrap();
        let pages: Vec<_> = doc.get_pages().into_values().collect();
        let annots = doc.get_dictionary(pages[0]).unwrap().get(b"Annots").unwrap().as_array().unwrap().len();
        assert_eq!(annots, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn date_format() {
        let d = pdf_date();
        assert!(d.starts_with("D:20") && d.ends_with('Z') && d.len() == 17, "{d}");
    }
}
