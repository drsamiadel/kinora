//! Developer probe: `cargo run -p kinora-pdf --example probe -- <file.pdf>...` prints, per page,
//! how many glyphs the text extractor found (and any extractor error).
fn main() {
    for path in std::env::args().skip(1) {
        let mut doc = match kinora_pdf::extract::load(std::path::Path::new(&path)) {
            Ok(d) => d,
            Err(e) => {
                println!("{path}: load error {e}");
                continue;
            }
        };
        if std::env::var("NOFIX").is_err() {
            kinora_pdf::repair::prepare(&mut doc);
        }
        let pages = kinora_pdf::extract::page_ids(&doc);
        println!("{path}: {} pages", pages.len());
        for (num, id) in pages.iter().take(12) {
            let g = kinora_pdf::extract::page_geom(&doc, *id);
            let (pt, err) = if std::env::var("NOFIX").is_err() { kinora_pdf::extract::extract_page(&mut doc, *num, *id, g) } else { kinora_pdf::extract::page_text(&doc, *num, g) };
            let first: String = pt.text.chars().take(60).collect::<String>().replace('\n', " | ");
            let r = pt.glyphs.iter().find(|g| !g.synthetic).map(|g| g.rect);
            println!("  p{num}: rot {} crop {:?} glyphs {} err {:?}\n      first rect {:?} text {:?}", g.rotate, g.crop, pt.glyphs.len(), err.map(|e| e.chars().take(120).collect::<String>()), r, first);
        }
    }
}
