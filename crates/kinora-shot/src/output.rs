//! Getting a screenshot out: PNG / JPG files in `Pictures\Kinora Screenshots` (or
//! `shot.folder`), the Windows clipboard (DIB + PNG, so Paint, Office, browsers and chat apps all
//! paste it), and loading image files for OCR.

use std::path::{Path, PathBuf};

use kinora_shell_core::settings;

use crate::annotate::Image;
use crate::keys;

/// File format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// Lossless.
    Png,
    /// Smaller, lossy.
    Jpg,
}

impl Format {
    /// From the settings index (`shot.format`).
    pub fn from_index(i: i32) -> Format {
        if i == 1 {
            Format::Jpg
        } else {
            Format::Png
        }
    }
    /// File extension without the dot.
    pub fn ext(self) -> &'static str {
        match self {
            Format::Png => "png",
            Format::Jpg => "jpg",
        }
    }
    /// From a path's extension (PNG for anything unknown).
    pub fn of_path(p: &Path) -> Format {
        match p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
            Some("jpg" | "jpeg") => Format::Jpg,
            _ => Format::Png,
        }
    }
    /// The format chosen in Settings.
    pub fn current() -> Format {
        Format::from_index(settings::get_int(keys::FORMAT, 0))
    }
}

/// The images folder chosen in Settings → General (`general.imageFolder`), else
/// `Pictures\Kinora Screenshots`.
pub fn default_folder() -> PathBuf {
    let chosen = settings::get_str("general.imageFolder", "");
    if !chosen.trim().is_empty() {
        return PathBuf::from(chosen.trim());
    }
    known_folder(KnownFolder::Pictures).unwrap_or_else(std::env::temp_dir).join("Kinora Screenshots")
}

/// The folder screenshots are saved in (`shot.folder`, empty = [`default_folder`]).
pub fn folder() -> PathBuf {
    let s = settings::get_str(keys::FOLDER, "");
    let s = s.trim();
    if s.is_empty() {
        default_folder()
    } else {
        PathBuf::from(s)
    }
}

/// `Screenshot 2026-11-27 14-03-22` from local date-time parts.
pub fn file_stem(y: u16, mo: u16, d: u16, h: u16, mi: u16, s: u16) -> String {
    format!("Screenshot {y:04}-{mo:02}-{d:02} {h:02}-{mi:02}-{s:02}")
}

/// `dir\stem.ext`, or `dir\stem (2).ext`, … when taken.
pub fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.{ext}"));
    if !first.exists() {
        return first;
    }
    (2..10_000).map(|i| dir.join(format!("{stem} ({i}).{ext}"))).find(|p| !p.exists()).unwrap_or(first)
}

/// Encode as PNG.
pub fn encode_png(img: &Image) -> Result<Vec<u8>, String> {
    use image::ImageEncoder;
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out).write_image(&img.to_rgba(), img.w, img.h, image::ExtendedColorType::Rgba8).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Encode as JPEG (`quality` 1–100; alpha dropped on white).
pub fn encode_jpg(img: &Image, quality: u8) -> Result<Vec<u8>, String> {
    use image::ImageEncoder;
    let mut rgb = Vec::with_capacity((img.w as usize) * (img.h as usize) * 3);
    for p in img.px.as_chunks::<4>().0.iter() {
        let a = p[3] as u32;
        for c in [p[2], p[1], p[0]] {
            rgb.push(((c as u32 * a + 255 * (255 - a)) / 255) as u8);
        }
    }
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100)).write_image(&rgb, img.w, img.h, image::ExtendedColorType::Rgb8).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Write `img` to `path` in `format`.
pub fn save_to(img: &Image, path: &Path, format: Format) -> Result<(), String> {
    let bytes = match format {
        Format::Png => encode_png(img)?,
        Format::Jpg => encode_jpg(img, settings::get_int(keys::JPG_QUALITY, 90).clamp(1, 100) as u8)?,
    };
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, bytes).map_err(|e| e.to_string())
}

/// Save into [`folder`] with a time-stamped name; returns the file.
pub fn save(img: &Image) -> Result<PathBuf, String> {
    let fmt = Format::current();
    let (y, mo, d, h, mi, s) = local_now();
    let dir = folder();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = unique_path(&dir, &file_stem(y, mo, d, h, mi, s), fmt.ext());
    save_to(img, &path, fmt)?;
    Ok(path)
}

/// Suggested file name for "Save as…".
pub fn suggested_name() -> String {
    let (y, mo, d, h, mi, s) = local_now();
    format!("{}.{}", file_stem(y, mo, d, h, mi, s), Format::current().ext())
}

/// Load an image file (PNG, JPEG, BMP, GIF, WebP) for OCR / annotation.
pub fn load(path: &Path) -> Result<Image, String> {
    let img = image::ImageReader::open(path).map_err(|e| e.to_string())?.with_guessed_format().map_err(|e| e.to_string())?.decode().map_err(|e| e.to_string())?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Image::from_rgba(w, h, rgba.into_raw()).ok_or_else(|| "bad image".into())
}

/// Image file extensions [`load`] understands.
pub fn is_image(path: &Path) -> bool {
    matches!(path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(), Some("png" | "jpg" | "jpeg" | "bmp" | "gif" | "webp"))
}

/// Packed DIB (`BITMAPINFOHEADER` + bottom-up 32-bit BGRA rows) for `CF_DIB`.
pub fn dib_bytes(img: &Image) -> Vec<u8> {
    let mut v = Vec::with_capacity(40 + img.px.len());
    v.extend_from_slice(&40u32.to_le_bytes()); // biSize
    v.extend_from_slice(&(img.w as i32).to_le_bytes());
    v.extend_from_slice(&(img.h as i32).to_le_bytes()); // positive = bottom-up
    v.extend_from_slice(&1u16.to_le_bytes()); // planes
    v.extend_from_slice(&32u16.to_le_bytes()); // bit count
    v.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    v.extend_from_slice(&(img.px.len() as u32).to_le_bytes());
    v.extend_from_slice(&2835i32.to_le_bytes()); // 72 DPI
    v.extend_from_slice(&2835i32.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    let row = img.w as usize * 4;
    for y in (0..img.h as usize).rev() {
        v.extend_from_slice(&img.px[y * row..(y + 1) * row]);
    }
    v
}

/// Known user folders.
#[derive(Clone, Copy, Debug)]
pub enum KnownFolder {
    /// `%USERPROFILE%\Pictures` (or where the user moved it).
    Pictures,
    /// `%USERPROFILE%\Downloads`.
    Downloads,
}

#[cfg(windows)]
pub use win::{copy_image, known_folder, local_now};

#[cfg(windows)]
mod win {
    use super::*;
    use windows::core::w;
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData};
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::CF_DIB;
    use windows::Win32::System::SystemInformation::GetLocalTime;
    use windows::Win32::UI::Shell::{FOLDERID_Downloads, FOLDERID_Pictures, SHGetKnownFolderPath, KF_FLAG_DEFAULT};

    /// Path of a known folder.
    pub fn known_folder(f: KnownFolder) -> Option<PathBuf> {
        let id = match f {
            KnownFolder::Pictures => &FOLDERID_Pictures,
            KnownFolder::Downloads => &FOLDERID_Downloads,
        };
        // SAFETY: the returned string is freed with CoTaskMemFree after copying.
        unsafe {
            let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const _));
            s.map(PathBuf::from)
        }
    }

    /// Local date and time `(year, month, day, hour, minute, second)`.
    pub fn local_now() -> (u16, u16, u16, u16, u16, u16) {
        // SAFETY: plain query.
        let t = unsafe { GetLocalTime() };
        (t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
    }

    fn global(bytes: &[u8]) -> Option<HGLOBAL> {
        // SAFETY: allocate, copy into the locked block, unlock; ownership passes to the clipboard.
        unsafe {
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).ok()?;
            let p = GlobalLock(h) as *mut u8;
            if p.is_null() {
                let _ = GlobalFree(Some(h));
                return None;
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            let _ = GlobalUnlock(h);
            Some(h)
        }
    }

    /// Put an image on the clipboard as `CF_DIB` and `PNG`.
    pub fn copy_image(img: &Image) -> Result<(), String> {
        if img.is_empty() {
            return Err("The image is empty.".into());
        }
        let dib = dib_bytes(img);
        let png = encode_png(img)?;
        // SAFETY: open/close balanced; handles given to SetClipboardData are owned by the system
        // afterwards (freed by us only when SetClipboardData failed).
        unsafe {
            let mut opened = false;
            for _ in 0..10 {
                if OpenClipboard(None).is_ok() {
                    opened = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            if !opened {
                return Err("The clipboard is busy. Try again.".into());
            }
            let _ = EmptyClipboard();
            let mut ok = false;
            if let Some(h) = global(&dib) {
                if SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(h.0))).is_ok() {
                    ok = true;
                } else {
                    let _ = GlobalFree(Some(h));
                }
            }
            let fmt = RegisterClipboardFormatW(w!("PNG"));
            if fmt != 0 {
                if let Some(h) = global(&png) {
                    if SetClipboardData(fmt, Some(HANDLE(h.0))).is_ok() {
                        ok = true;
                    } else {
                        let _ = GlobalFree(Some(h));
                    }
                }
            }
            let _ = CloseClipboard();
            if ok {
                Ok(())
            } else {
                Err("Could not copy the image.".into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(file_stem(2026, 11, 7, 9, 3, 2), "Screenshot 2026-11-07 09-03-02");
        let dir = std::env::temp_dir().join(format!("kinora-shot-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = unique_path(&dir, "x", "png");
        assert_eq!(a.file_name().unwrap(), "x.png");
        std::fs::write(&a, b"1").unwrap();
        assert_eq!(unique_path(&dir, "x", "png").file_name().unwrap(), "x (2).png");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(Format::of_path(Path::new("a.JPEG")), Format::Jpg);
        assert_eq!(Format::of_path(Path::new("a.bmp")), Format::Png);
        assert!(is_image(Path::new("x.WebP")) && !is_image(Path::new("x.pdf")));
    }

    #[test]
    fn encoders_roundtrip() {
        let mut img = Image::filled(3, 2, [10, 20, 30, 255]);
        img.put(2, 1, [200, 100, 50, 255]);
        let png = encode_png(&img).unwrap();
        let back = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(back.get_pixel(2, 1).0, [50, 100, 200, 255]);
        let jpg = encode_jpg(&img, 90).unwrap();
        assert_eq!(&jpg[..2], &[0xFF, 0xD8]);
        let dir = std::env::temp_dir().join(format!("kinora-shot-load-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.png");
        std::fs::write(&p, &png).unwrap();
        assert_eq!(load(&p).unwrap(), img);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dib_layout() {
        let mut img = Image::filled(2, 2, [1, 1, 1, 255]);
        img.put(0, 0, [9, 8, 7, 255]); // top-left
        let d = dib_bytes(&img);
        assert_eq!(d.len(), 40 + 16);
        assert_eq!(&d[0..4], &40u32.to_le_bytes());
        assert_eq!(i32::from_le_bytes(d[8..12].try_into().unwrap()), 2, "bottom-up");
        // Last row in the DIB is the top row of the image.
        assert_eq!(&d[40 + 8..40 + 12], &[9, 8, 7, 255]);
    }
}
