//! In-memory fixes applied to the extractor's private copy of a document before `pdf-extract`
//! reads it (the file on disk is never touched):
//!
//! - [`repair_fonts`]: composite (`Type0`, `Identity-H/V`) fonts whose `/ToUnicode` map is
//!   missing or **empty** (some report generators write an empty `Adobe-Identity-UCS` CMap) get
//!   a map rebuilt from the embedded TrueType / OpenType font: its `cmap` table read backwards
//!   (glyph → code point, Arabic presentation forms included), else its glyph names
//!   (`uni0627`, `alef`, …). Without it pdf-extract decodes every glyph to "" and the page
//!   looks like it has no text at all (nothing can be selected).
//! - [`flatten_page`]: pdf-extract runs form XObjects (`Do`) with an identity matrix and a fresh
//!   graphics state (text inside forms lands at the wrong place, or panics without a font) and
//!   also feeds *image* XObjects to the content parser. The page content is rewritten with every
//!   form inlined as `q <Matrix> cm … Q` (resource names prefixed and merged into the page
//!   resources) and image / inline-image drawing dropped.
//! - [`ensure_media_box`]: pdf-extract panics on pages without an inherited `/MediaBox`.

use pdf_extract::content::{Content, Operation};
use pdf_extract::{Dictionary, Document, Object, ObjectId, Stream};
use std::collections::BTreeMap;

fn deref<'a>(doc: &'a Document, o: &'a Object) -> &'a Object {
    doc.dereference(o).map(|(_, o)| o).unwrap_or(o)
}

fn dict_of<'a>(doc: &'a Document, o: &'a Object) -> Option<&'a Dictionary> {
    match deref(doc, o) {
        Object::Dictionary(d) => Some(d),
        Object::Stream(s) => Some(&s.dict),
        _ => None,
    }
}

fn stream_bytes(s: &Stream) -> Vec<u8> {
    s.decompressed_content().unwrap_or_else(|_| s.content.clone())
}

// ================================================================================================
// ToUnicode from the embedded font
// ================================================================================================

/// Does a ToUnicode CMap contain at least one mapping?
pub fn cmap_has_mappings(cmap: &[u8]) -> bool {
    let s = String::from_utf8_lossy(cmap);
    for kw in ["beginbfchar", "beginbfrange"] {
        let mut from = 0;
        while let Some(p) = s[from..].find(kw) {
            let after = from + p + kw.len();
            let end = s[after..].find("endbf").map(|e| after + e).unwrap_or(s.len());
            if s[after..end].contains('<') {
                return true;
            }
            from = after;
        }
    }
    false
}

/// Code point for a glyph name (`uni0627`, `u1F600`, `uni06440627` → first, a few common names).
pub fn glyph_name_to_char(name: &str) -> Option<char> {
    let base = name.split('.').next().unwrap_or(name);
    if let Some(h) = base.strip_prefix("uni") {
        if h.len() >= 4 {
            return u32::from_str_radix(&h[..4], 16).ok().and_then(char::from_u32);
        }
    }
    if let Some(h) = base.strip_prefix('u') {
        if (4..=6).contains(&h.len()) {
            if let Ok(v) = u32::from_str_radix(h, 16) {
                return char::from_u32(v);
            }
        }
    }
    let mut cs = base.chars();
    if let (Some(c), None) = (cs.next(), cs.next()) {
        if c.is_ascii_alphabetic() {
            return Some(c);
        }
    }
    const NAMES: &[(&str, char)] = &[
        ("space", ' '),
        ("zero", '0'),
        ("one", '1'),
        ("two", '2'),
        ("three", '3'),
        ("four", '4'),
        ("five", '5'),
        ("six", '6'),
        ("seven", '7'),
        ("eight", '8'),
        ("nine", '9'),
        ("period", '.'),
        ("comma", ','),
        ("colon", ':'),
        ("semicolon", ';'),
        ("hyphen", '-'),
        ("slash", '/'),
        ("parenleft", '('),
        ("parenright", ')'),
        ("percent", '%'),
        ("quotesingle", '\''),
        ("quotedbl", '"'),
        ("question", '?'),
        ("exclam", '!'),
        ("at", '@'),
        ("ampersand", '&'),
        ("underscore", '_'),
        ("plus", '+'),
        ("equal", '='),
        ("numbersign", '#'),
    ];
    NAMES.iter().find(|(n, _)| *n == base).map(|(_, c)| *c)
}

/// Glyph id → text, from the font's `cmap` (see `rank` for glyphs shared by several code points)
/// and glyph names.
pub fn reverse_cmap(font: &[u8]) -> BTreeMap<u16, char> {
    let mut out: BTreeMap<u16, char> = BTreeMap::new();
    let Ok(face) = ttf_parser::Face::parse(font, 0) else { return out };
    // Shared glyphs (e.g. the medial form of Arabic and Farsi yeh) resolve to the most common
    // letter: plain code points, then extended Arabic, then Persian/Urdu presentation forms
    // (Forms-A), then private use; ties go to the lowest code point.
    let rank = |c: char| match c as u32 {
        0xE000..=0xF8FF => 3,
        0xFB50..=0xFDFF => 2,
        0x0671..=0x06FF => 1,
        _ => 0,
    };
    let better = |old: Option<&char>, new: char| match old {
        None => true,
        Some(&o) => (rank(new), new) < (rank(o), o),
    };
    if let Some(cmap) = face.tables().cmap {
        for st in cmap.subtables {
            let symbol = st.platform_id == ttf_parser::PlatformId::Windows && st.encoding_id == 0;
            if !st.is_unicode() && !symbol {
                continue;
            }
            st.codepoints(|cp| {
                let Some(g) = st.glyph_index(cp) else { return };
                // Symbol fonts map their codes at U+F0xx.
                let cp = if symbol && (0xF020..=0xF0FF).contains(&cp) { cp - 0xF000 } else { cp };
                let Some(c) = char::from_u32(cp) else { return };
                if c.is_control() || g.0 == 0 {
                    return;
                }
                if better(out.get(&g.0), c) {
                    out.insert(g.0, c);
                }
            });
        }
    }
    for g in 1..face.number_of_glyphs() {
        if out.contains_key(&g) {
            continue;
        }
        if let Some(c) = face.glyph_name(ttf_parser::GlyphId(g)).and_then(glyph_name_to_char) {
            out.insert(g, c);
        }
    }
    out
}

/// A ToUnicode CMap (2-byte codes) from `code → text`.
pub fn build_to_unicode(map: &BTreeMap<u16, char>) -> Vec<u8> {
    let mut s = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Kinora-UCS def\n/CMapType 2 def\n1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
    );
    let items: Vec<(&u16, &char)> = map.iter().collect();
    for chunk in items.chunks(100) {
        s.push_str(&format!("{} beginbfchar\n", chunk.len()));
        for (code, c) in chunk {
            let mut u = [0u16; 2];
            let hex: String = c.encode_utf16(&mut u).iter().map(|x| format!("{x:04X}")).collect();
            s.push_str(&format!("<{code:04X}> <{hex}>\n"));
        }
        s.push_str("endbfchar\n");
    }
    s.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    s.into_bytes()
}

/// CID → text for one `Type0` font dictionary, when its ToUnicode is missing / empty and the
/// embedded font can tell. `None` when nothing needs (or can) be done.
fn font_cid_map(doc: &Document, font: &Dictionary) -> Option<BTreeMap<u16, char>> {
    if font.get(b"Subtype").ok()?.as_name().ok()? != b"Type0" {
        return None;
    }
    let enc = deref(doc, font.get(b"Encoding").ok()?).as_name().ok()?;
    if enc != b"Identity-H" && enc != b"Identity-V" {
        return None;
    }
    if let Ok(tu) = font.get(b"ToUnicode") {
        if let Object::Stream(s) = deref(doc, tu) {
            if cmap_has_mappings(&stream_bytes(s)) {
                return None;
            }
        }
    }
    let desc = deref(doc, font.get(b"DescendantFonts").ok()?).as_array().ok()?.first()?;
    let desc = dict_of(doc, desc)?;
    let fd = dict_of(doc, desc.get(b"FontDescriptor").ok()?)?;
    let file = fd.get(b"FontFile2").or_else(|_| fd.get(b"FontFile3")).ok()?;
    let Object::Stream(fs) = deref(doc, file) else { return None };
    let gid_map = reverse_cmap(&stream_bytes(fs));
    if gid_map.is_empty() {
        return None;
    }
    // CID → GID: identity unless /CIDToGIDMap is a stream of big-endian u16.
    let mut out = BTreeMap::new();
    match desc.get(b"CIDToGIDMap").map(|o| deref(doc, o)) {
        Ok(Object::Stream(m)) => {
            let b = stream_bytes(m);
            for (cid, pair) in b.as_chunks::<2>().0.iter().enumerate().take(65536) {
                let gid = u16::from_be_bytes(*pair);
                if let Some(c) = gid_map.get(&gid) {
                    out.insert(cid as u16, *c);
                }
            }
        }
        _ => out = gid_map,
    }
    (!out.is_empty()).then_some(out)
}

/// Rebuild missing / empty ToUnicode maps (see the module docs). Returns how many fonts changed.
pub fn repair_fonts(doc: &mut Document) -> usize {
    let ids: Vec<ObjectId> = doc.objects.iter().filter(|(_, o)| matches!(o, Object::Dictionary(d) if d.get(b"Type").and_then(Object::as_name).is_ok_and(|n| n == b"Font"))).map(|(id, _)| *id).collect();
    let mut n = 0;
    for id in ids {
        let map = match doc.get_dictionary(id) {
            Ok(d) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| font_cid_map(doc, d))).ok().flatten(),
            Err(_) => None,
        };
        let Some(map) = map else { continue };
        let sid = doc.add_object(Stream::new(Dictionary::new(), build_to_unicode(&map)));
        if let Ok(d) = doc.get_dictionary_mut(id) {
            d.set("ToUnicode", sid);
            n += 1;
        }
    }
    n
}

// ================================================================================================
// Page flattening
// ================================================================================================

/// Resource categories whose names appear in operators pdf-extract resolves.
const CATS: [&[u8]; 4] = [b"Font", b"ExtGState", b"ColorSpace", b"Pattern"];

fn rename(op: &Operation, prefix: &str) -> Operation {
    if prefix.is_empty() {
        return op.clone();
    }
    let mut op = op.clone();
    let idx: Option<usize> = match op.operator.as_str() {
        "Tf" | "gs" | "cs" | "CS" | "sh" => Some(0),
        "scn" | "SCN" => op.operands.len().checked_sub(1),
        _ => None,
    };
    if let Some(i) = idx {
        if let Some(Object::Name(n)) = op.operands.get_mut(i) {
            let mut v = prefix.as_bytes().to_vec();
            v.extend_from_slice(n);
            *n = v;
        }
    }
    op
}

fn merge_resources(doc: &Document, into: &mut Dictionary, res: &Dictionary, prefix: &str) {
    for cat in CATS {
        let Some(src) = res.get(cat).ok().and_then(|o| dict_of(doc, o)) else { continue };
        let mut target = into.get(cat).ok().and_then(|o| dict_of(doc, o)).cloned().unwrap_or_default();
        for (k, v) in src.iter() {
            let mut name = prefix.as_bytes().to_vec();
            name.extend_from_slice(k);
            if !target.has(&name) {
                target.set(name, v.clone());
            }
        }
        into.set(cat.to_vec(), Object::Dictionary(target));
    }
}

struct Flat<'a> {
    doc: &'a Document,
    out: Vec<Operation>,
    merged: Dictionary,
    seq: usize,
    changed: bool,
}

impl Flat<'_> {
    fn expand(&mut self, ops: &[Operation], res: &Dictionary, prefix: &str, depth: u32) {
        for op in ops {
            match op.operator.as_str() {
                "Do" => {
                    self.changed = true;
                    let Some(name) = op.operands.first().and_then(|o| o.as_name().ok()) else { continue };
                    let xobj = res.get(b"XObject").ok().and_then(|o| dict_of(self.doc, o)).and_then(|x| x.get(name).ok()).map(|o| deref(self.doc, o));
                    let Some(Object::Stream(s)) = xobj else { continue };
                    let is_form = s.dict.get(b"Subtype").and_then(Object::as_name).is_ok_and(|n| n == b"Form");
                    if !is_form || depth >= 8 || self.out.len() > 500_000 {
                        continue; // images (and runaway nesting) are not text
                    }
                    let Ok(content) = Content::decode(&stream_bytes(s)) else { continue };
                    self.seq += 1;
                    let p = format!("K{}_", self.seq);
                    let form_res = s.dict.get(b"Resources").ok().and_then(|o| dict_of(self.doc, o)).unwrap_or(res).clone();
                    let doc = self.doc;
                    merge_resources(doc, &mut self.merged, &form_res, &p);
                    self.out.push(Operation::new("q", vec![]));
                    if let Ok(m) = s.dict.get(b"Matrix").and_then(Object::as_array) {
                        if m.len() == 6 {
                            self.out.push(Operation::new("cm", m.clone()));
                        }
                    }
                    self.expand(&content.operations, &form_res, &p, depth + 1);
                    self.out.push(Operation::new("Q", vec![]));
                }
                "BI" | "ID" | "EI" => self.changed = true,
                _ => self.out.push(rename(op, prefix)),
            }
        }
    }
}

fn inherited_resources(doc: &Document, page: ObjectId) -> Dictionary {
    let mut id = Some(page);
    for _ in 0..32 {
        let Some(d) = id.and_then(|i| doc.get_dictionary(i).ok()) else { break };
        if let Some(r) = d.get(b"Resources").ok().and_then(|o| dict_of(doc, o)) {
            return r.clone();
        }
        id = d.get(b"Parent").and_then(Object::as_reference).ok();
    }
    Dictionary::new()
}

/// Inline form XObjects and drop images in the content of `page` (see the module docs).
/// Returns true when the page was rewritten.
pub fn flatten_page(doc: &mut Document, page: ObjectId) -> bool {
    let Ok(bytes) = doc.get_page_content(page) else { return false };
    let Ok(content) = Content::decode(&bytes) else { return false };
    if !content.operations.iter().any(|o| matches!(o.operator.as_str(), "Do" | "BI")) {
        return false;
    }
    let res = inherited_resources(doc, page);
    let mut f = Flat { doc, out: Vec::with_capacity(content.operations.len()), merged: res.clone(), seq: 0, changed: false };
    f.expand(&content.operations, &res, "", 0);
    if !f.changed {
        return false;
    }
    let (ops, merged) = (std::mem::take(&mut f.out), std::mem::take(&mut f.merged));
    let Ok(encoded) = (Content { operations: ops }).encode() else { return false };
    let sid = doc.add_object(Stream::new(Dictionary::new(), encoded));
    let Ok(d) = doc.get_dictionary_mut(page) else { return false };
    d.set("Contents", sid);
    d.set("Resources", Object::Dictionary(merged));
    true
}

/// Give pages without an (inherited) `/MediaBox` the US Letter box pdf-extract needs.
pub fn ensure_media_box(doc: &mut Document, page: ObjectId) {
    let mut id = Some(page);
    for _ in 0..32 {
        let Some(d) = id.and_then(|i| doc.get_dictionary(i).ok()) else { break };
        if d.has(b"MediaBox") {
            return;
        }
        id = d.get(b"Parent").and_then(Object::as_reference).ok();
    }
    if let Ok(d) = doc.get_dictionary_mut(page) {
        d.set("MediaBox", vec![0.into(), 0.into(), 612.into(), 792.into()]);
    }
}

/// Everything above for a freshly loaded document (fonts once, pages lazily via
/// [`prepare_page`]).
pub fn prepare(doc: &mut Document) {
    let n = repair_fonts(doc);
    if n > 0 {
        log::info!("pdf: rebuilt the text map of {n} font(s)");
    }
}

/// Per-page fixes, right before the page's text is extracted.
pub fn prepare_page(doc: &mut Document, page: ObjectId) {
    ensure_media_box(doc, page);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| flatten_page(doc, page)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmap_detection_and_building() {
        assert!(!cmap_has_mappings(b"begincmap 1 begincodespacerange <0000> <FFFF> endcodespacerange endcmap"));
        assert!(!cmap_has_mappings(b"0 beginbfchar\nendbfchar"));
        assert!(cmap_has_mappings(b"1 beginbfchar\n<0003> <0020>\nendbfchar"));
        assert!(cmap_has_mappings(b"1 beginbfrange\n<0010> <0020> <0041>\nendbfrange"));
        let mut m = BTreeMap::new();
        m.insert(3u16, ' ');
        m.insert(0x3e1, '\u{0627}');
        m.insert(9, '\u{1F600}');
        let c = String::from_utf8(build_to_unicode(&m)).unwrap();
        assert!(c.contains("<0003> <0020>") && c.contains("<03E1> <0627>") && c.contains("<0009> <D83DDE00>"));
        assert!(cmap_has_mappings(c.as_bytes()));
    }

    #[test]
    fn glyph_names() {
        assert_eq!(glyph_name_to_char("uni0627"), Some('\u{0627}'));
        assert_eq!(glyph_name_to_char("uni0644.init"), Some('\u{0644}'));
        assert_eq!(glyph_name_to_char("u1F600"), Some('\u{1F600}'));
        assert_eq!(glyph_name_to_char("A"), Some('A'));
        assert_eq!(glyph_name_to_char("seven"), Some('7'));
        assert_eq!(glyph_name_to_char(".notdef"), None);
    }

    #[test]
    fn reverse_cmap_prefers_plain_letters() {
        let Ok(ttf) = std::fs::read(r"C:\Windows\Fonts\arial.ttf") else { return };
        let face = ttf_parser::Face::parse(&ttf, 0).unwrap();
        let m = reverse_cmap(&ttf);
        let g = |c: char| face.glyph_index(c).unwrap().0;
        assert_eq!(m.get(&g('A')), Some(&'A'));
        assert_eq!(m.get(&g(' ')), Some(&' '));
        // The isolated meem glyph is reached from U+0645 and U+FEE1: the letter wins.
        assert_eq!(m.get(&g('\u{FEE1}')), Some(&'\u{0645}'));
        // Medial yeh: Arabic (FEF4) over Farsi (FBFF) when the glyph is shared.
        assert_eq!(m.get(&g('\u{FEF4}')), Some(&'\u{FEF4}'));
    }
}
