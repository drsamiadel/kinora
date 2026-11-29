//! Image tools: compress, resize (max width / height, never enlarges), convert (JPEG, PNG,
//! WebP lossy / lossless, AVIF), keep or strip EXIF, batch with progress and before / after sizes.
//!
//! Everything is pure Rust except lossy WebP (libwebp, compiled from source by the `webp`
//! crate). Photos are turned upright from their EXIF orientation; with "keep EXIF" the rest of
//! the EXIF data is copied with the orientation reset, so viewers do not rotate twice.
//! Originals are never replaced: results get a suffix next to the original, or go to a chosen
//! folder, always under a free name.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use image::codecs::avif::AvifEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::codecs::webp::WebPEncoder;
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, ImageReader};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::fsx::{self, file_name, split_name};

/// Output format.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    /// Same as the original (GIF / BMP / TIFF / ICO become PNG).
    Same,
    /// JPEG.
    Jpeg,
    /// PNG (lossless).
    Png,
    /// WebP (lossy or lossless).
    WebP,
    /// AVIF (slow to encode, smallest files).
    Avif,
}

/// Every choice in display order.
pub const FORMATS: [Format; 5] = [Format::Same, Format::Jpeg, Format::Png, Format::WebP, Format::Avif];

impl Format {
    /// English label.
    pub fn label(self) -> &'static str {
        match self {
            Format::Same => "Keep format",
            Format::Jpeg => "JPEG",
            Format::Png => "PNG",
            Format::WebP => "WebP",
            Format::Avif => "AVIF",
        }
    }
    /// File extension.
    pub fn ext(self) -> &'static str {
        match self {
            Format::Same | Format::Png => "png",
            Format::Jpeg => "jpg",
            Format::WebP => "webp",
            Format::Avif => "avif",
        }
    }
}

/// What to do with the images.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Options {
    /// Output format.
    pub format: Format,
    /// Quality 1–100 for JPEG, lossy WebP and AVIF.
    pub quality: u8,
    /// WebP without loss (bigger, exact pixels).
    pub webp_lossless: bool,
    /// PNG: strongest compression and the smallest pixel format that keeps every pixel.
    pub png_optimize: bool,
    /// Largest width in pixels (0 = any).
    pub max_width: u32,
    /// Largest height in pixels (0 = any).
    pub max_height: u32,
    /// Copy the EXIF data (camera, date, GPS!) into the result.
    pub keep_exif: bool,
    /// Write results here (`None`: next to each original).
    pub out_dir: Option<PathBuf>,
    /// Added to the file name (e.g. `photo-small.jpg`).
    pub suffix: String,
    /// When nothing is resized or converted and the result is not smaller, keep the original
    /// (no new file).
    pub skip_larger: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            format: Format::Same,
            quality: 82,
            webp_lossless: false,
            png_optimize: true,
            max_width: 0,
            max_height: 0,
            keep_exif: false,
            out_dir: None,
            suffix: "-small".into(),
            skip_larger: true,
        }
    }
}

/// Extensions this tool can read.
pub const INPUT_EXT: [&str; 11] = ["jpg", "jpeg", "jpe", "jfif", "png", "gif", "bmp", "webp", "tif", "tiff", "ico"];

/// Can this file be opened here (by extension)?
pub fn is_image(p: &Path) -> bool {
    let n = file_name(p);
    INPUT_EXT.contains(&split_name(&n, false).1.to_lowercase().as_str())
}

/// Format of an input file (by extension).
pub fn source_format(p: &Path) -> Format {
    let n = file_name(p);
    match split_name(&n, false).1.to_lowercase().as_str() {
        "jpg" | "jpeg" | "jpe" | "jfif" => Format::Jpeg,
        "webp" => Format::WebP,
        "avif" => Format::Avif,
        _ => Format::Png,
    }
}

/// Format the result of `src` will have.
pub fn out_format(src: &Path, opts: &Options) -> Format {
    match opts.format {
        Format::Same => source_format(src),
        f => f,
    }
}

/// Size that fits in `max_w` × `max_h` (0 = no limit) keeping the aspect ratio. Never enlarges;
/// never returns 0.
pub fn fit(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (w.max(1), h.max(1));
    }
    let sw = if max_w > 0 { max_w as f64 / w as f64 } else { f64::INFINITY };
    let sh = if max_h > 0 { max_h as f64 / h as f64 } else { f64::INFINITY };
    let s = sw.min(sh);
    if s >= 1.0 {
        return (w, h);
    }
    let nw = ((w as f64 * s).round() as u32).clamp(1, w);
    let nh = ((h as f64 * s).round() as u32).clamp(1, h);
    // keep the limit exact on the limiting side despite rounding
    if sw <= sh {
        (max_w.min(w), nh)
    } else {
        (nw, max_h.min(h))
    }
}

/// Percentage saved (negative when the result is bigger).
pub fn saved_percent(before: u64, after: u64) -> i32 {
    if before == 0 {
        return 0;
    }
    ((1.0 - after as f64 / before as f64) * 100.0).round() as i32
}

/// Where the result of `src` goes (a free name; never `src` itself).
pub fn output_path(src: &Path, fmt: Format, opts: &Options) -> PathBuf {
    let dir = opts.out_dir.clone().unwrap_or_else(|| src.parent().map(Path::to_path_buf).unwrap_or_default());
    let name = file_name(src);
    let stem = split_name(&name, false).0;
    fsx::unique_path(&dir.join(format!("{stem}{}.{}", opts.suffix.trim(), fmt.ext())))
}

/// Result of one image.
#[derive(Clone, Debug, PartialEq)]
pub struct Done {
    /// Original.
    pub src: PathBuf,
    /// Written file (`None` when the original was kept).
    pub out: Option<PathBuf>,
    /// Original size in bytes.
    pub before: u64,
    /// Result size in bytes (the original's when kept).
    pub after: u64,
    /// Original pixels (upright).
    pub size: (u32, u32),
    /// Result pixels.
    pub new_size: (u32, u32),
}

fn flatten_on_white(img: &DynamicImage) -> image::RgbImage {
    let rgba = img.to_rgba8();
    let mut out = image::RgbImage::new(rgba.width(), rgba.height());
    for (o, p) in out.pixels_mut().zip(rgba.pixels()) {
        let a = p[3] as u32;
        let mix = |c: u8| ((c as u32 * a + 255 * (255 - a) + 127) / 255) as u8;
        *o = image::Rgb([mix(p[0]), mix(p[1]), mix(p[2])]);
    }
    out
}

/// Smallest pixel format that keeps every pixel (opaque RGBA → RGB, grey RGB → L).
fn optimize_pixels(img: DynamicImage) -> DynamicImage {
    let img = match img {
        DynamicImage::ImageRgba8(ref b) if b.pixels().all(|p| p[3] == 255) => DynamicImage::ImageRgb8(DynamicImage::ImageRgba8(b.clone()).to_rgb8()),
        DynamicImage::ImageLumaA8(ref b) if b.pixels().all(|p| p[1] == 255) => DynamicImage::ImageLuma8(DynamicImage::ImageLumaA8(b.clone()).to_luma8()),
        other => other,
    };
    match img {
        DynamicImage::ImageRgb8(ref b) if b.pixels().all(|p| p[0] == p[1] && p[1] == p[2]) => DynamicImage::ImageLuma8(img.to_luma8()),
        DynamicImage::ImageRgba8(ref b) if b.pixels().all(|p| p[0] == p[1] && p[1] == p[2]) => DynamicImage::ImageLumaA8(img.to_luma_alpha8()),
        other => other,
    }
}

/// 8-bit buffer + color type the encoders accept.
fn eight_bit(img: &DynamicImage) -> (Vec<u8>, ExtendedColorType) {
    match img {
        DynamicImage::ImageLuma8(b) => (b.as_raw().clone(), ExtendedColorType::L8),
        DynamicImage::ImageLumaA8(b) => (b.as_raw().clone(), ExtendedColorType::La8),
        DynamicImage::ImageRgb8(b) => (b.as_raw().clone(), ExtendedColorType::Rgb8),
        _ if img.color().has_alpha() => (img.to_rgba8().into_raw(), ExtendedColorType::Rgba8),
        _ => (img.to_rgb8().into_raw(), ExtendedColorType::Rgb8),
    }
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Encode `img` as `fmt`.
pub fn encode(img: &DynamicImage, fmt: Format, opts: &Options, exif: Option<Vec<u8>>) -> Result<Vec<u8>, String> {
    let (w, h) = (img.width(), img.height());
    let q = opts.quality.clamp(1, 100);
    let mut buf = Vec::new();
    match fmt {
        Format::Jpeg => {
            let mut enc = JpegEncoder::new_with_quality(&mut buf, q);
            if let Some(e) = exif {
                let _ = enc.set_exif_metadata(e);
            }
            if matches!(img.color(), image::ColorType::L8 | image::ColorType::L16) {
                enc.write_image(img.to_luma8().as_raw(), w, h, ExtendedColorType::L8).map_err(err)?;
            } else {
                enc.write_image(flatten_on_white(img).as_raw(), w, h, ExtendedColorType::Rgb8).map_err(err)?;
            }
        }
        Format::Png | Format::Same => {
            let (comp, filter) = if opts.png_optimize { (CompressionType::Best, PngFilter::Adaptive) } else { (CompressionType::Default, PngFilter::Adaptive) };
            let mut enc = PngEncoder::new_with_quality(&mut buf, comp, filter);
            if let Some(e) = exif {
                let _ = enc.set_exif_metadata(e);
            }
            let img = if opts.png_optimize { optimize_pixels(img.clone()) } else { img.clone() };
            match &img {
                DynamicImage::ImageRgb16(_) | DynamicImage::ImageRgba16(_) | DynamicImage::ImageLuma16(_) | DynamicImage::ImageLumaA16(_) => {
                    // keep 16-bit depth
                    enc.write_image(img.as_bytes(), w, h, img.color().into()).map_err(err)?;
                }
                _ => {
                    let (px, ct) = eight_bit(&img);
                    enc.write_image(&px, w, h, ct).map_err(err)?;
                }
            }
        }
        Format::WebP if opts.webp_lossless => {
            let mut enc = WebPEncoder::new_lossless(&mut buf);
            if let Some(e) = exif {
                let _ = enc.set_exif_metadata(e);
            }
            let (px, ct) = eight_bit(img);
            enc.write_image(&px, w, h, ct).map_err(err)?;
        }
        Format::WebP => {
            let alpha = img.color().has_alpha();
            let mem = if alpha {
                let px = img.to_rgba8();
                webp::Encoder::from_rgba(px.as_raw(), w, h).encode(q as f32).to_vec()
            } else {
                let px = img.to_rgb8();
                webp::Encoder::from_rgb(px.as_raw(), w, h).encode(q as f32).to_vec()
            };
            buf = match exif {
                Some(e) => add_webp_exif(&mem, w, h, alpha, &e).unwrap_or(mem),
                None => mem,
            };
        }
        Format::Avif => {
            let mut enc = AvifEncoder::new_with_speed_quality(&mut buf, 6, q).with_num_threads(Some(2));
            if let Some(e) = exif {
                let _ = enc.set_exif_metadata(e);
            }
            let (px, ct) = match img.color().has_alpha() {
                true => (img.to_rgba8().into_raw(), ExtendedColorType::Rgba8),
                false => (img.to_rgb8().into_raw(), ExtendedColorType::Rgb8),
            };
            enc.write_image(&px, w, h, ct).map_err(err)?;
        }
    }
    Ok(buf)
}

/// Put an `EXIF` chunk into a simple WebP file (turning it into the extended `VP8X` layout).
fn add_webp_exif(webp: &[u8], w: u32, h: u32, alpha: bool, exif: &[u8]) -> Option<Vec<u8>> {
    if webp.len() < 20 || &webp[0..4] != b"RIFF" || &webp[8..12] != b"WEBP" {
        return None;
    }
    let body = &webp[12..];
    let mut chunks = Vec::new();
    if &body[0..4] == b"VP8X" {
        let mut b = body.to_vec();
        b[8] |= 0x08; // EXIF present
        chunks.extend(b);
    } else {
        let mut vp8x = Vec::with_capacity(18);
        vp8x.extend(b"VP8X");
        vp8x.extend(10u32.to_le_bytes());
        vp8x.push(0x08 | if alpha && &body[0..4] == b"VP8L" { 0x10 } else { 0 });
        vp8x.extend([0, 0, 0]);
        vp8x.extend(&(w - 1).to_le_bytes()[..3]);
        vp8x.extend(&(h - 1).to_le_bytes()[..3]);
        chunks.extend(vp8x);
        chunks.extend(body);
    }
    chunks.extend(b"EXIF");
    chunks.extend((exif.len() as u32).to_le_bytes());
    chunks.extend(exif);
    if exif.len() % 2 == 1 {
        chunks.push(0);
    }
    let mut out = Vec::with_capacity(chunks.len() + 12);
    out.extend(b"RIFF");
    out.extend(((chunks.len() + 4) as u32).to_le_bytes());
    out.extend(b"WEBP");
    out.extend(chunks);
    Some(out)
}

/// Decode an image upright (EXIF orientation applied). With `want_exif`, also its EXIF data
/// with the orientation reset.
pub fn load_upright(src: &Path, want_exif: bool) -> Result<(DynamicImage, Option<Vec<u8>>), String> {
    let data = std::fs::read(src).map_err(err)?;
    let reader = ImageReader::new(Cursor::new(data)).with_guessed_format().map_err(err)?;
    let mut dec = reader.into_decoder().map_err(err)?;
    let mut exif = dec.exif_metadata().ok().flatten();
    let orient = dec.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(dec).map_err(err)?;
    img.apply_orientation(orient);
    if let Some(e) = exif.as_mut() {
        let _ = Orientation::remove_from_exif_chunk(e);
    }
    Ok((img, if want_exif { exif } else { None }))
}

/// Process one image.
pub fn process(src: &Path, opts: &Options) -> Result<Done, String> {
    let before = std::fs::metadata(src).map_err(err)?.len();
    let (mut img, exif) = load_upright(src, opts.keep_exif)?;
    let size = (img.width(), img.height());
    let new_size = fit(size.0, size.1, opts.max_width, opts.max_height);
    if new_size != size {
        img = img.resize_exact(new_size.0, new_size.1, FilterType::Lanczos3);
    }
    let fmt = out_format(src, opts);
    let bytes = encode(&img, fmt, opts, exif)?;
    let same_kind = fmt == source_format(src) && new_size == size;
    if opts.skip_larger && same_kind && bytes.len() as u64 >= before {
        return Ok(Done { src: src.to_path_buf(), out: None, before, after: before, size, new_size });
    }
    let out = output_path(src, fmt, opts);
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d).map_err(err)?;
    }
    // create_new: never replace a file that appeared meanwhile
    use std::io::Write;
    let mut f = std::fs::File::options().write(true).create_new(true).open(&out).map_err(err)?;
    f.write_all(&bytes).map_err(err)?;
    Ok(Done { src: src.to_path_buf(), out: Some(out), before, after: bytes.len() as u64, size, new_size })
}

// ---- batch -------------------------------------------------------------------------------------

/// The current / last batch.
#[derive(Clone, Debug, Default)]
pub struct Job {
    /// Images in the batch.
    pub total: usize,
    /// Images finished.
    pub done: usize,
    /// Still working.
    pub running: bool,
    /// Stopped by the user.
    pub cancelled: bool,
    /// Results in order.
    pub results: Vec<(PathBuf, Result<Done, String>)>,
}

impl Job {
    /// Sum of (before, after) over the successful results.
    pub fn totals(&self) -> (u64, u64) {
        self.results.iter().filter_map(|(_, r)| r.as_ref().ok()).fold((0, 0), |(a, b), d| (a + d.before, b + d.after))
    }
}

static JOB: Mutex<Job> = Mutex::new(Job { total: 0, done: 0, running: false, cancelled: false, results: Vec::new() });
static CANCEL: AtomicBool = AtomicBool::new(false);

/// Snapshot of the batch.
pub fn job() -> Job {
    JOB.lock().clone()
}

/// Start a batch on a background thread (low priority). False when one is running.
pub fn start(paths: Vec<PathBuf>, opts: Options) -> bool {
    {
        let mut j = JOB.lock();
        if j.running {
            return false;
        }
        *j = Job { total: paths.len(), running: true, ..Default::default() };
    }
    CANCEL.store(false, Ordering::SeqCst);
    crate::SIGNAL.bump();
    let r = std::thread::Builder::new().name("kinora-images".into()).spawn(move || {
        background_priority();
        for p in paths {
            if CANCEL.load(Ordering::SeqCst) {
                JOB.lock().cancelled = true;
                break;
            }
            let r = process(&p, &opts);
            {
                let mut j = JOB.lock();
                j.done += 1;
                j.results.push((p, r));
            }
            crate::SIGNAL.bump();
        }
        JOB.lock().running = false;
        crate::SIGNAL.bump();
    });
    if r.is_err() {
        JOB.lock().running = false;
        return false;
    }
    true
}

/// Stop after the current image.
pub fn cancel() {
    CANCEL.store(true, Ordering::SeqCst);
}

/// Forget the last batch's results.
pub fn clear() {
    let mut j = JOB.lock();
    if !j.running {
        *j = Job::default();
    }
    drop(j);
    crate::SIGNAL.bump();
}

/// Lower the calling thread's CPU and I/O priority (never lag a game).
#[cfg(not(windows))]
pub(crate) fn background_priority() {}

/// Lower the calling thread's CPU and I/O priority (never lag a game).
#[cfg(windows)]
pub(crate) fn background_priority() {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}

// ---- requests from the Explorer menu -----------------------------------------------------------

static REQUESTS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Queue images for the view (`images:<paths>` route) and wake it.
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

    #[test]
    fn size_math() {
        assert_eq!(fit(4000, 3000, 1920, 0), (1920, 1440));
        assert_eq!(fit(4000, 3000, 0, 1080), (1440, 1080));
        assert_eq!(fit(4000, 3000, 1920, 1080), (1440, 1080));
        assert_eq!(fit(3000, 4000, 1920, 1920), (1440, 1920));
        assert_eq!(fit(800, 600, 1920, 1080), (800, 600)); // never enlarges
        assert_eq!(fit(800, 600, 0, 0), (800, 600));
        assert_eq!(fit(10000, 1, 100, 0), (100, 1)); // never 0
        assert_eq!(fit(1, 10000, 0, 100), (1, 100));
        assert_eq!(fit(1001, 1001, 1000, 1000), (1000, 1000));
        assert_eq!(saved_percent(1000, 250), 75);
        assert_eq!(saved_percent(1000, 1200), -20);
        assert_eq!(saved_percent(0, 5), 0);
    }

    fn sample(dir: &Path, name: &str, w: u32, h: u32) -> PathBuf {
        let mut img = image::RgbImage::new(w, h);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgb([(x * 255 / w) as u8, (y * 255 / h) as u8, ((x ^ y) & 0xff) as u8]);
        }
        let p = dir.join(name);
        img.save(&p).unwrap();
        p
    }

    #[test]
    fn convert_resize_and_never_overwrite() {
        let d = tempfile::tempdir().unwrap();
        let src = sample(d.path(), "صورة.png", 640, 480);
        let opts = Options { format: Format::Jpeg, max_width: 320, ..Default::default() };
        let r = process(&src, &opts).unwrap();
        assert_eq!(r.new_size, (320, 240));
        let out = r.out.unwrap();
        assert_eq!(file_name(&out), "صورة-small.jpg");
        assert_eq!(image::image_dimensions(&out).unwrap(), (320, 240));
        // second run: a free name, the first result stays
        let r2 = process(&src, &opts).unwrap();
        assert_eq!(file_name(r2.out.as_ref().unwrap()), "صورة-small (2).jpg");
        assert!(src.exists());

        for (fmt, lossless) in [(Format::WebP, false), (Format::WebP, true), (Format::Png, false), (Format::Avif, false)] {
            let out_dir = d.path().join("out");
            let o = Options { format: fmt, webp_lossless: lossless, out_dir: Some(out_dir.clone()), suffix: String::new(), max_width: 64, ..Default::default() };
            let r = process(&src, &o).unwrap();
            let out = r.out.unwrap();
            assert!(out.starts_with(&out_dir));
            assert!(r.after > 0 && r.after == std::fs::metadata(&out).unwrap().len());
            if fmt != Format::Avif {
                // AVIF decoding needs dav1d (not built); the others read back
                assert_eq!(image::image_dimensions(&out).unwrap(), (64, 48), "{fmt:?}");
            }
        }
    }

    #[test]
    fn keeps_original_when_not_smaller() {
        let d = tempfile::tempdir().unwrap();
        // a JPEG already at low quality: re-encoding at 95 only grows it
        let p = d.path().join("low.jpg");
        let img = image::RgbImage::from_fn(64, 64, |x, y| image::Rgb([(x * 4) as u8, (y * 4) as u8, ((x * y) % 256) as u8]));
        let mut buf = Vec::new();
        JpegEncoder::new_with_quality(&mut buf, 30).write_image(img.as_raw(), 64, 64, ExtendedColorType::Rgb8).unwrap();
        std::fs::write(&p, &buf).unwrap();
        let r = process(&p, &Options { quality: 95, ..Default::default() }).unwrap();
        assert!(r.out.is_none());
        assert_eq!(r.after, r.before);
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
        // without the option the bigger file is written
        let r = process(&p, &Options { quality: 95, skip_larger: false, ..Default::default() }).unwrap();
        assert!(r.out.is_some() && r.after > r.before);
    }

    #[test]
    fn exif_is_kept_or_stripped() {
        // minimal little-endian TIFF with Orientation = 6 (rotate 90°) and a Make tag
        let mut tiff = vec![0x49, 0x49, 42, 0, 8, 0, 0, 0, 2, 0];
        tiff.extend([0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0]); // Orientation SHORT 6
        tiff.extend([0x0f, 0x01, 2, 0, 4, 0, 0, 0, b'K', b'i', b'n', 0]); // Make "Kin"
        tiff.extend([0, 0, 0, 0]);
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("cam.jpg");
        let img = image::RgbImage::from_pixel(40, 20, image::Rgb([200, 30, 30]));
        let mut buf = Vec::new();
        let mut enc = JpegEncoder::new_with_quality(&mut buf, 90);
        enc.set_exif_metadata(tiff.clone()).unwrap();
        enc.write_image(img.as_raw(), 40, 20, ExtendedColorType::Rgb8).unwrap();
        std::fs::write(&src, buf).unwrap();

        // stripped: upright pixels (rotated), no EXIF
        let o = Options { skip_larger: false, ..Default::default() };
        let r = process(&src, &o).unwrap();
        assert_eq!(r.size, (20, 40));
        let (_, ex) = load_upright(r.out.as_ref().unwrap(), true).unwrap();
        assert!(ex.is_none());

        // kept: EXIF copied, orientation reset to 1 so nothing rotates twice
        for fmt in [Format::Jpeg, Format::WebP, Format::Png] {
            let o = Options { keep_exif: true, skip_larger: false, format: fmt, ..Default::default() };
            let r = process(&src, &o).unwrap();
            let out = r.out.unwrap();
            assert_eq!(image::image_dimensions(&out).unwrap(), (20, 40), "{fmt:?}");
            let (_, ex) = load_upright(&out, true).unwrap();
            let ex = ex.unwrap_or_else(|| panic!("{fmt:?} lost EXIF"));
            assert_eq!(Orientation::from_exif_chunk(&ex), Some(Orientation::NoTransforms));
            assert!(ex.windows(3).any(|w| w == b"Kin"));
        }
    }
}
