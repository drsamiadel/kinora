//! QR code of the share URL as a BGRA bitmap (dark modules on white, 4-module quiet zone) for
//! the GPUI window.

use qrcode::{Color, EcLevel, QrCode};

/// A rendered QR code.
#[derive(Clone, Debug)]
pub struct QrImage {
    /// Width = height in pixels.
    pub size: u32,
    /// `size * size * 4` bytes, B G R A.
    pub bgra: Vec<u8>,
}

/// Modules per side (with the quiet zone) for `text`, if it fits in a QR code.
pub fn modules(text: &str) -> Option<(usize, Vec<bool>)> {
    let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M).ok()?;
    let w = code.width();
    let dark: Vec<bool> = code.to_colors().into_iter().map(|c| c == Color::Dark).collect();
    let q = 4;
    let side = w + 2 * q;
    let mut out = vec![false; side * side];
    for y in 0..w {
        for x in 0..w {
            out[(y + q) * side + x + q] = dark[y * w + x];
        }
    }
    Some((side, out))
}

/// Render `text` with `px` pixels per module.
pub fn render(text: &str, px: u32) -> Option<QrImage> {
    let (side, m) = modules(text)?;
    let px = px.max(1) as usize;
    let size = side * px;
    let mut bgra = vec![255u8; size * size * 4];
    for my in 0..side {
        for mx in 0..side {
            if !m[my * side + mx] {
                continue;
            }
            for y in my * px..(my + 1) * px {
                let row = y * size * 4;
                for x in mx * px..(mx + 1) * px {
                    let i = row + x * 4;
                    bgra[i] = 0x12;
                    bgra[i + 1] = 0x0e;
                    bgra[i + 2] = 0x0e;
                }
            }
        }
    }
    Some(QrImage { size: size as u32, bgra })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_url() {
        let url = "http://192.168.1.20:53127/0123456789ABCDEFabcdef/";
        let (side, m) = modules(url).unwrap();
        // Version 3 (29) or 4 (33) modules + quiet zone.
        assert!((29 + 8..=41 + 8).contains(&side), "{side}");
        // Quiet zone is light, the finder pattern's corner is dark.
        assert!(!m[0]);
        assert!(m[4 * side + 4]);
        let img = render(url, 6).unwrap();
        assert_eq!(img.size as usize, side * 6);
        assert_eq!(img.bgra.len(), (img.size * img.size * 4) as usize);
        assert_eq!(&img.bgra[..4], &[255, 255, 255, 255]);
    }
}
