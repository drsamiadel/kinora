//! Page rendering with Windows' built-in PDF engine (`Windows.Data.Pdf`, WinRT): no extra
//! binaries. One worker thread per document (MTA, background priority) owns the `PdfDocument`;
//! the view replaces the wanted list whenever the visible pages change, so stale requests are
//! dropped. Pages come back as BGRA bitmaps (the BMP encoder output is parsed directly, no
//! PNG round trip). A region of a page can be rendered at high resolution for clips.

use crate::geom::NRect;
use parking_lot::{Condvar, Mutex};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// What to render.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderReq {
    pub page: u32,
    /// Output width in device pixels (height follows the aspect ratio).
    pub width: u32,
    /// Only this normalized region of the page (clips).
    pub region: Option<NRect>,
    /// Caller tag (page / thumbnail / clip id).
    pub tag: u64,
}

/// Top-down BGRA pixels.
#[derive(Clone)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl std::fmt::Debug for Bitmap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Bitmap({}x{})", self.width, self.height)
    }
}

impl Bitmap {
    /// PNG bytes (RGBA).
    pub fn to_png(&self) -> Result<Vec<u8>, String> {
        let mut rgba = self.bgra.clone();
        for p in rgba.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
        }
        let img = image::RgbaImage::from_raw(self.width, self.height, rgba).ok_or("bad bitmap")?;
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).map_err(|e| e.to_string())?;
        Ok(out.into_inner())
    }
}

/// Document info from the renderer.
#[derive(Clone, Debug, Default)]
pub struct DocInfo {
    /// Displayed page sizes in points (rotation applied).
    pub sizes: Vec<(f32, f32)>,
    pub error: Option<String>,
    /// The file needs a password (not supported).
    pub password: bool,
}

#[derive(Default)]
struct Queue {
    wanted: Vec<RenderReq>,
    urgent: Vec<RenderReq>,
}

struct Shared {
    queue: Mutex<Queue>,
    cv: Condvar,
    results: Mutex<Vec<(RenderReq, Result<Bitmap, String>)>>,
    info: Mutex<Option<DocInfo>>,
    quit: AtomicBool,
    notify: Box<dyn Fn() + Send + Sync>,
}

pub struct Renderer {
    shared: Arc<Shared>,
}

impl Drop for Renderer {
    fn drop(&mut self) {
        self.shared.quit.store(true, Ordering::SeqCst);
        self.shared.cv.notify_all();
    }
}

impl Renderer {
    /// Open `path` on a new worker. `notify` is called (from the worker) when the document info
    /// or a result is ready.
    pub fn open(path: PathBuf, notify: Box<dyn Fn() + Send + Sync>) -> Renderer {
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue::default()),
            cv: Condvar::new(),
            results: Mutex::new(Vec::new()),
            info: Mutex::new(None),
            quit: AtomicBool::new(false),
            notify,
        });
        let s = shared.clone();
        let spawned = std::thread::Builder::new().name("kinora-pdf-render".into()).spawn(move || {
            crate::background_thread();
            #[cfg(windows)]
            win::worker(&path, &s);
            #[cfg(target_os = "macos")]
            mac::worker(&path, &s);
            #[cfg(not(any(windows, target_os = "macos")))]
            {
                let _ = path;
                *s.info.lock() = Some(DocInfo { error: Some("not supported".into()), ..Default::default() });
                (s.notify)();
            }
        });
        if spawned.is_err() {
            *shared.info.lock() = Some(DocInfo { error: Some("could not start the renderer".into()), ..Default::default() });
        }
        Renderer { shared }
    }

    /// Document info once the file is open.
    pub fn info(&self) -> Option<DocInfo> {
        self.shared.info.lock().clone()
    }

    /// Replace the list of wanted renders (most important first).
    pub fn want(&self, list: Vec<RenderReq>) {
        let mut q = self.shared.queue.lock();
        if q.wanted != list {
            q.wanted = list;
            self.shared.cv.notify_all();
        }
    }

    /// Render before anything else (clips).
    pub fn urgent(&self, req: RenderReq) {
        self.shared.queue.lock().urgent.push(req);
        self.shared.cv.notify_all();
    }

    /// Finished renders since the last call.
    pub fn take(&self) -> Vec<(RenderReq, Result<Bitmap, String>)> {
        std::mem::take(&mut *self.shared.results.lock())
    }
}

/// Parse a BMP file (WIC BMP encoder output: 24 or 32 bpp, BI_RGB or BI_BITFIELDS, bottom-up or
/// top-down) into opaque top-down BGRA.
pub fn parse_bmp(b: &[u8]) -> Result<Bitmap, String> {
    let rd32 = |o: usize| -> Result<u32, String> { b.get(o..o + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]])).ok_or_else(|| "short BMP".to_string()) };
    let rd16 = |o: usize| -> Result<u16, String> { b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]])).ok_or_else(|| "short BMP".to_string()) };
    if b.get(0..2) != Some(b"BM") {
        return Err("not a BMP".into());
    }
    let off = rd32(10)? as usize;
    let hdr = rd32(14)? as usize;
    let w = rd32(18)? as i32;
    let h = rd32(22)? as i32;
    let bpp = rd16(28)?;
    let comp = rd32(30)?;
    if w <= 0 || h == 0 || !(bpp == 24 || bpp == 32) || !(comp == 0 || comp == 3) || hdr < 40 {
        return Err(format!("unsupported BMP ({bpp} bpp, compression {comp})"));
    }
    // Channel order for BI_BITFIELDS (masks right after a 40-byte header, or inside V4/V5).
    let (mut rs, mut gs, mut bs) = (16u32, 8u32, 0u32);
    if comp == 3 {
        let (rm, gm, bm) = (rd32(54)?, rd32(58)?, rd32(62)?);
        if rm == 0 || gm == 0 || bm == 0 {
            return Err("bad BMP masks".into());
        }
        rs = rm.trailing_zeros();
        gs = gm.trailing_zeros();
        bs = bm.trailing_zeros();
    }
    let (w, top_down, hh) = (w as usize, h < 0, h.unsigned_abs() as usize);
    let bypp = bpp as usize / 8;
    let stride = (w * bypp).div_ceil(4) * 4;
    if b.len() < off + stride * hh {
        return Err("short BMP".into());
    }
    let mut out = vec![0u8; w * hh * 4];
    for y in 0..hh {
        let src_row = if top_down { y } else { hh - 1 - y };
        let row = &b[off + src_row * stride..off + src_row * stride + w * bypp];
        let dst = &mut out[y * w * 4..(y + 1) * w * 4];
        if bypp == 3 {
            for x in 0..w {
                dst[x * 4] = row[x * 3];
                dst[x * 4 + 1] = row[x * 3 + 1];
                dst[x * 4 + 2] = row[x * 3 + 2];
                dst[x * 4 + 3] = 255;
            }
        } else if comp == 0 || (rs, gs, bs) == (16, 8, 0) {
            for x in 0..w {
                dst[x * 4..x * 4 + 3].copy_from_slice(&row[x * 4..x * 4 + 3]);
                dst[x * 4 + 3] = 255;
            }
        } else {
            for x in 0..w {
                let p = u32::from_le_bytes([row[x * 4], row[x * 4 + 1], row[x * 4 + 2], row[x * 4 + 3]]);
                dst[x * 4] = (p >> bs) as u8;
                dst[x * 4 + 1] = (p >> gs) as u8;
                dst[x * 4 + 2] = (p >> rs) as u8;
                dst[x * 4 + 3] = 255;
            }
        }
    }
    Ok(Bitmap { width: w as u32, height: hh as u32, bgra: out })
}

/// A DIB (clipboard `CF_DIB` / `CF_DIBV5`: header + masks + pixels, no file header) as a BMP file.
pub fn dib_to_bmp(dib: &[u8]) -> Option<Vec<u8>> {
    if dib.len() < 40 {
        return None;
    }
    let hdr = u32::from_le_bytes([dib[0], dib[1], dib[2], dib[3]]) as usize;
    let bpp = u16::from_le_bytes([dib[14], dib[15]]);
    let comp = u32::from_le_bytes([dib[16], dib[17], dib[18], dib[19]]);
    let colors = u32::from_le_bytes([dib[32], dib[33], dib[34], dib[35]]) as usize;
    let masks = if comp == 3 && hdr == 40 { 12 } else { 0 };
    let palette = if bpp <= 8 { (if colors == 0 { 1usize << bpp } else { colors }) * 4 } else { colors * 4 };
    let off = 14 + hdr + masks + palette;
    let mut out = Vec::with_capacity(dib.len() + 14);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&((dib.len() + 14) as u32).to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&(off as u32).to_le_bytes());
    out.extend_from_slice(dib);
    // parse_bmp reads masks at file offset 54 for BI_BITFIELDS; for V4/V5 headers they are at
    // the same place (offset 40 of the header).
    Some(out)
}

#[cfg(target_os = "macos")]
#[path = "render_mac.rs"]
mod mac;

#[cfg(windows)]
mod win {
    use super::*;
    use windows::core::HSTRING;
    use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
    use windows::Foundation::Rect;
    use windows::Graphics::Imaging::BitmapEncoder;
    use windows::Storage::StorageFile;
    use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

    const DIP_TO_PT: f32 = 72.0 / 96.0;

    pub(super) fn worker(path: &std::path::Path, s: &Shared) {
        // SAFETY: COM init for this thread, balanced at the end.
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        let doc = open(path);
        match &doc {
            Ok((_, sizes)) => *s.info.lock() = Some(DocInfo { sizes: sizes.clone(), ..Default::default() }),
            Err(e) => {
                let password = e.contains("0x8007052B") || e.to_lowercase().contains("password");
                *s.info.lock() = Some(DocInfo { error: Some(e.clone()), password, ..Default::default() })
            }
        }
        (s.notify)();
        if let Ok((doc, sizes)) = doc {
            let encoder = BitmapEncoder::BmpEncoderId().ok();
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
                let r = render(&doc, &sizes, &req, encoder);
                s.results.lock().push((req, r));
                (s.notify)();
            }
            drop(doc);
        }
        if com {
            // SAFETY: balanced with the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
    }

    fn open(path: &std::path::Path) -> Result<(PdfDocument, Vec<(f32, f32)>), String> {
        let p = HSTRING::from(path.as_os_str());
        let file = StorageFile::GetFileFromPathAsync(&p).and_then(|op| op.join()).map_err(|e| format!("{} ({:#x})", e.message(), e.code().0))?;
        let doc = PdfDocument::LoadFromFileAsync(&file).and_then(|op| op.join()).map_err(|e| format!("{} ({:#X})", e.message(), e.code().0))?;
        let n = doc.PageCount().map_err(|e| e.message().to_string())?;
        let mut sizes = Vec::with_capacity(n as usize);
        for i in 0..n {
            let sz = doc.GetPage(i).and_then(|p| p.Size()).map(|s| (s.Width * DIP_TO_PT, s.Height * DIP_TO_PT)).unwrap_or((612.0, 792.0));
            sizes.push((sz.0.max(1.0), sz.1.max(1.0)));
        }
        Ok((doc, sizes))
    }

    fn render(doc: &PdfDocument, sizes: &[(f32, f32)], req: &RenderReq, encoder: Option<windows::core::GUID>) -> Result<Bitmap, String> {
        let e = |e: windows::core::Error| e.message().to_string();
        let page = doc.GetPage(req.page).map_err(e)?;
        let (wpt, hpt) = sizes.get(req.page as usize).copied().unwrap_or((612.0, 792.0));
        let (wdip, hdip) = (wpt / DIP_TO_PT, hpt / DIP_TO_PT);
        let opts = PdfPageRenderOptions::new().map_err(e)?;
        let width = req.width.clamp(16, 12_000);
        let (src_w, src_h) = match req.region {
            Some(r) => {
                let r = r.clamp();
                let rect = Rect { X: r.x0 * wdip, Y: r.y0 * hdip, Width: (r.w() * wdip).max(1.0), Height: (r.h() * hdip).max(1.0) };
                opts.SetSourceRect(rect).map_err(e)?;
                (rect.Width, rect.Height)
            }
            None => (wdip, hdip),
        };
        let height = ((width as f32) * src_h / src_w).round().clamp(1.0, 16_000.0) as u32;
        opts.SetDestinationWidth(width).map_err(e)?;
        opts.SetDestinationHeight(height).map_err(e)?;
        opts.SetBackgroundColor(windows::UI::Color { A: 255, R: 255, G: 255, B: 255 }).map_err(e)?;
        if let Some(id) = encoder {
            opts.SetBitmapEncoderId(id).map_err(e)?;
        }
        let stream = InMemoryRandomAccessStream::new().map_err(e)?;
        page.RenderWithOptionsToStreamAsync(&stream, &opts).and_then(|a| a.join()).map_err(e)?;
        let size = stream.Size().map_err(e)? as u32;
        let input = stream.GetInputStreamAt(0).map_err(e)?;
        let reader = DataReader::CreateDataReader(&input).map_err(e)?;
        reader.LoadAsync(size).and_then(|a| a.join()).map_err(e)?;
        let mut buf = vec![0u8; size as usize];
        reader.ReadBytes(&mut buf).map_err(e)?;
        if encoder.is_some() {
            if let Ok(b) = parse_bmp(&buf) {
                return Ok(b);
            }
        }
        // Default encoder (PNG) or an unexpected BMP layout: decode with `image`.
        let img = image::load_from_memory(&buf).map_err(|e| e.to_string())?.to_rgba8();
        let (w, h) = img.dimensions();
        let mut bgra = img.into_raw();
        for p in bgra.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
        }
        Ok(Bitmap { width: w, height: h, bgra })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bmp(w: i32, h: i32, bpp: u16, comp: u32, pixels: &[u8]) -> Vec<u8> {
        let masks = if comp == 3 { 12 } else { 0 };
        let off = 14 + 40 + masks;
        let mut b = Vec::new();
        b.extend_from_slice(b"BM");
        b.extend_from_slice(&((off + pixels.len()) as u32).to_le_bytes());
        b.extend_from_slice(&[0; 4]);
        b.extend_from_slice(&(off as u32).to_le_bytes());
        b.extend_from_slice(&40u32.to_le_bytes());
        b.extend_from_slice(&w.to_le_bytes());
        b.extend_from_slice(&h.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&bpp.to_le_bytes());
        b.extend_from_slice(&comp.to_le_bytes());
        b.extend_from_slice(&[0; 20]);
        if comp == 3 {
            b.extend_from_slice(&0x00FF_0000u32.to_le_bytes());
            b.extend_from_slice(&0x0000_FF00u32.to_le_bytes());
            b.extend_from_slice(&0x0000_00FFu32.to_le_bytes());
        }
        b.extend_from_slice(pixels);
        b
    }

    #[test]
    fn bmp_24_bottom_up_padded() {
        // 1x2: bottom row blue (BGR 255,0,0), top row red (0,0,255); rows padded to 4 bytes.
        let px = [255, 0, 0, 0, 0, 0, 255, 0];
        let b = parse_bmp(&bmp(1, 2, 24, 0, &px)).unwrap();
        assert_eq!((b.width, b.height), (1, 2));
        assert_eq!(&b.bgra[0..4], &[0, 0, 255, 255]); // top = red
        assert_eq!(&b.bgra[4..8], &[255, 0, 0, 255]);
    }

    #[test]
    fn bmp_32_bitfields_top_down() {
        let px = [1, 2, 3, 0, 4, 5, 6, 0];
        let b = parse_bmp(&bmp(2, -1, 32, 3, &px)).unwrap();
        assert_eq!(b.bgra, vec![1, 2, 3, 255, 4, 5, 6, 255]);
        assert!(parse_bmp(b"nope").is_err());
        // DIB from the clipboard → same pixels.
        let file = bmp(2, -1, 32, 3, &px);
        let again = parse_bmp(&dib_to_bmp(&file[14..]).unwrap()).unwrap();
        assert_eq!(again.bgra, b.bgra);
        assert!(b.to_png().unwrap().starts_with(b"\x89PNG"));
    }
}
