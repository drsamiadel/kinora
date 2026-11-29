//! macOS page rendering with CoreGraphics' built-in PDF engine (`CGPDFDocument`): the same
//! worker contract as the Windows (`Windows.Data.Pdf`) worker in `render.rs` — document info
//! first, then the wanted / urgent queue — and the same output (opaque top-down BGRA).

#![allow(non_upper_case_globals)]

use super::{Bitmap, DocInfo, RenderReq, Shared};
use std::ffi::c_void;
use std::sync::atomic::Ordering;

type CFTypeRef = *const c_void;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGAffineTransform {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    tx: f64,
    ty: f64,
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFURLCreateFromFileSystemRepresentation(alloc: CFTypeRef, buf: *const u8, len: isize, is_dir: u8) -> CFTypeRef;
    fn CFRelease(cf: CFTypeRef);
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    static kCGColorSpaceSRGB: CFTypeRef;
    fn CGPDFDocumentCreateWithURL(url: CFTypeRef) -> CFTypeRef;
    fn CGPDFDocumentRelease(doc: CFTypeRef);
    fn CGPDFDocumentIsUnlocked(doc: CFTypeRef) -> bool;
    fn CGPDFDocumentGetNumberOfPages(doc: CFTypeRef) -> usize;
    fn CGPDFDocumentGetPage(doc: CFTypeRef, n: usize) -> CFTypeRef;
    fn CGPDFPageGetBoxRect(page: CFTypeRef, box_: i32) -> CGRect;
    fn CGPDFPageGetRotationAngle(page: CFTypeRef) -> i32;
    fn CGColorSpaceCreateWithName(name: CFTypeRef) -> CFTypeRef;
    fn CGBitmapContextCreate(data: *mut c_void, w: usize, h: usize, bpc: usize, bpr: usize, cs: CFTypeRef, info: u32) -> CFTypeRef;
    fn CGBitmapContextGetData(ctx: CFTypeRef) -> *mut u8;
    fn CGBitmapContextGetBytesPerRow(ctx: CFTypeRef) -> usize;
    fn CGContextSetRGBFillColor(ctx: CFTypeRef, r: f64, g: f64, b: f64, a: f64);
    fn CGContextFillRect(ctx: CFTypeRef, r: CGRect);
    fn CGContextTranslateCTM(ctx: CFTypeRef, tx: f64, ty: f64);
    fn CGContextConcatCTM(ctx: CFTypeRef, t: CGAffineTransform);
    fn CGContextClipToRect(ctx: CFTypeRef, r: CGRect);
    fn CGContextSetInterpolationQuality(ctx: CFTypeRef, q: i32);
    fn CGContextDrawPDFPage(ctx: CFTypeRef, page: CFTypeRef);
}

/// `kCGPDFCropBox`: what viewers show.
const CROP_BOX: i32 = 1;
/// `kCGImageAlphaNoneSkipFirst | kCGBitmapByteOrder32Little`: opaque BGRX.
const BITMAP_BGRX: u32 = 6 | (2 << 12);

struct Doc(CFTypeRef);
impl Drop for Doc {
    fn drop(&mut self) {
        unsafe { CGPDFDocumentRelease(self.0) }
    }
}
// The document is only used from the worker thread that opened it.
unsafe impl Send for Doc {}

/// Displayed size (points, rotation applied) and the crop box + rotation of page `i` (0-based).
fn page_geom(doc: &Doc, i: usize) -> Option<(CFTypeRef, CGRect, i32)> {
    let page = unsafe { CGPDFDocumentGetPage(doc.0, i + 1) };
    if page.is_null() {
        return None;
    }
    let b = unsafe { CGPDFPageGetBoxRect(page, CROP_BOX) };
    let rot = unsafe { CGPDFPageGetRotationAngle(page) }.rem_euclid(360);
    Some((page, b, rot))
}

fn open(path: &std::path::Path) -> Result<(Doc, Vec<(f32, f32)>), String> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    let url = unsafe { CFURLCreateFromFileSystemRepresentation(std::ptr::null(), bytes.as_ptr(), bytes.len() as isize, 0) };
    if url.is_null() {
        return Err("Could not open the file.".into());
    }
    let d = unsafe { CGPDFDocumentCreateWithURL(url) };
    unsafe { CFRelease(url) };
    if d.is_null() {
        return Err("This file is not a PDF Kinora can read.".into());
    }
    let doc = Doc(d);
    if !unsafe { CGPDFDocumentIsUnlocked(doc.0) } {
        return Err("This PDF needs a password.".into());
    }
    let n = unsafe { CGPDFDocumentGetNumberOfPages(doc.0) };
    let mut sizes = Vec::with_capacity(n);
    for i in 0..n {
        let sz = match page_geom(&doc, i) {
            Some((_, b, rot)) if rot == 90 || rot == 270 => (b.size.height as f32, b.size.width as f32),
            Some((_, b, _)) => (b.size.width as f32, b.size.height as f32),
            None => (612.0, 792.0),
        };
        sizes.push((sz.0.max(1.0), sz.1.max(1.0)));
    }
    Ok((doc, sizes))
}

fn render(doc: &Doc, sizes: &[(f32, f32)], req: &RenderReq) -> Result<Bitmap, String> {
    let (page, b, rot) = page_geom(doc, req.page as usize).ok_or("No such page")?;
    let (wpt, hpt) = sizes.get(req.page as usize).copied().unwrap_or((612.0, 792.0));
    let width = req.width.clamp(16, 12_000);
    let r = req.region.map(|r| r.clamp());
    let (rx0, ry1, rw, rh) = match r {
        Some(r) => (r.x0 as f64, r.y1 as f64, (r.w() as f64).max(1e-4), (r.h() as f64).max(1e-4)),
        None => (0.0, 1.0, 1.0, 1.0),
    };
    let (src_w, src_h) = (wpt as f64 * rw, hpt as f64 * rh);
    let height = ((width as f64) * src_h / src_w).round().clamp(1.0, 16_000.0) as usize;
    let width = width as usize;
    // Pixels per point of the whole displayed page.
    let s = width as f64 / src_w;
    let (full_w, full_h) = (wpt as f64 * s, hpt as f64 * s);
    unsafe {
        let cs = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        let ctx = CGBitmapContextCreate(std::ptr::null_mut(), width, height, 8, 0, cs, BITMAP_BGRX);
        CFRelease(cs);
        if ctx.is_null() {
            return Err("Out of memory".into());
        }
        CGContextSetInterpolationQuality(ctx, 3);
        CGContextSetRGBFillColor(ctx, 1.0, 1.0, 1.0, 1.0);
        CGContextFillRect(ctx, CGRect { origin: CGPoint::default(), size: CGSize { width: width as f64, height: height as f64 } });
        // Region: shift the full page so the region's bottom-left lands at the origin.
        CGContextTranslateCTM(ctx, -rx0 * full_w, -full_h * (1.0 - ry1));
        // Crop box → displayed page (scale s, rotation clockwise in 90° steps).
        let (bw, bh) = (b.size.width, b.size.height);
        let (a, bb, c, d, tx, ty) = match rot {
            90 => (0.0, -s, s, 0.0, 0.0, s * bw),
            180 => (-s, 0.0, 0.0, -s, s * bw, s * bh),
            270 => (0.0, s, -s, 0.0, s * bh, 0.0),
            _ => (s, 0.0, 0.0, s, 0.0, 0.0),
        };
        let (bx, by) = (b.origin.x, b.origin.y);
        CGContextConcatCTM(ctx, CGAffineTransform { a, b: bb, c, d, tx: tx - a * bx - c * by, ty: ty - bb * bx - d * by });
        CGContextClipToRect(ctx, b);
        CGContextDrawPDFPage(ctx, page);
        let data = CGBitmapContextGetData(ctx);
        let bpr = CGBitmapContextGetBytesPerRow(ctx);
        let mut bgra = Vec::with_capacity(width * height * 4);
        if !data.is_null() {
            let src = std::slice::from_raw_parts(data, bpr * height);
            for y in 0..height {
                for p in src[y * bpr..y * bpr + width * 4].chunks_exact(4) {
                    bgra.extend_from_slice(&[p[0], p[1], p[2], 255]);
                }
            }
        }
        CFRelease(ctx);
        if bgra.is_empty() {
            return Err("Render failed".into());
        }
        Ok(Bitmap { width: width as u32, height: height as u32, bgra })
    }
}

pub(super) fn worker(path: &std::path::Path, s: &Shared) {
    let doc = open(path);
    match &doc {
        Ok((_, sizes)) => *s.info.lock() = Some(DocInfo { sizes: sizes.clone(), ..Default::default() }),
        Err(e) => {
            let password = e.contains("password");
            *s.info.lock() = Some(DocInfo { error: Some(e.clone()), password, ..Default::default() })
        }
    }
    (s.notify)();
    let Ok((doc, sizes)) = doc else { return };
    loop {
        let req = {
            let mut q = s.queue.lock();
            loop {
                if s.quit.load(Ordering::SeqCst) {
                    break None;
                }
                if !q.urgent.is_empty() {
                    break Some(q.urgent.remove(0));
                }
                if !q.wanted.is_empty() {
                    break Some(q.wanted.remove(0));
                }
                s.cv.wait(&mut q);
            }
        };
        let Some(req) = req else { break };
        let r = render(&doc, &sizes, &req);
        s.results.lock().push((req, r));
        (s.notify)();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::NRect;

    /// A 200×100 pt page with a black 50×50 square at the top-left corner.
    fn sample_pdf() -> Vec<u8> {
        let content = "0 0 0 rg 0 50 50 50 re f";
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R >>".to_string(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offs = vec![];
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
        out
    }

    #[test]
    fn renders_pages_and_regions() {
        let p = std::env::temp_dir().join(format!("kinora-pdf-test-{}.pdf", std::process::id()));
        std::fs::write(&p, sample_pdf()).unwrap();
        let (doc, sizes) = open(&p).expect("open");
        assert_eq!(sizes, vec![(200.0, 100.0)]);
        let px = |b: &Bitmap, x: u32, y: u32| b.bgra[((y * b.width + x) * 4) as usize];
        let full = render(&doc, &sizes, &RenderReq { page: 0, width: 400, region: None, tag: 0 }).unwrap();
        assert_eq!((full.width, full.height), (400, 200));
        assert!(px(&full, 10, 10) < 30, "square at top-left");
        assert!(px(&full, 300, 150) > 230, "white elsewhere");
        // The top-left quarter, rendered at 400 px wide: the square fills its left half.
        let clip = render(&doc, &sizes, &RenderReq { page: 0, width: 400, region: Some(NRect::new(0.0, 0.0, 0.5, 0.5)), tag: 0 }).unwrap();
        assert_eq!((clip.width, clip.height), (400, 200));
        assert!(px(&clip, 100, 100) < 30 && px(&clip, 300, 100) > 230);
        drop(doc);
        let _ = std::fs::remove_file(&p);
    }
}
