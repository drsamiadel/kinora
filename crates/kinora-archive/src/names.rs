//! Entry names stored as bytes (ZIP without the UTF-8 flag, tar): UTF-8 when valid, otherwise
//! DOS (CP437, the ZIP default) or Arabic Windows-1256 (old Arabic ZIPs made by Arabic Windows
//! tools), chosen once per archive.

/// How byte names are decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Hash)]
pub enum NameEncoding {
    /// UTF-8 when valid, else a guess between CP437 and Windows-1256 for the whole archive.
    #[default]
    Auto,
    /// DOS Latin US (the ZIP standard's legacy encoding).
    Cp437,
    /// Arabic (Windows-1256).
    Cp1256,
}

impl NameEncoding {
    /// Every choice, in UI order.
    pub const ALL: [NameEncoding; 3] = [NameEncoding::Auto, NameEncoding::Cp437, NameEncoding::Cp1256];

    /// English label.
    pub fn label(self) -> &'static str {
        match self {
            NameEncoding::Auto => "Automatic",
            NameEncoding::Cp437 => "DOS (437)",
            NameEncoding::Cp1256 => "Arabic (1256)",
        }
    }
}

/// CP437 bytes 0x80..=0xFF.
const CP437_HIGH: [char; 128] = [
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å', 'É', 'æ', 'Æ', 'ô', 'ö', 'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', '¢', '£', '¥', '₧', 'ƒ', 'á', 'í', 'ó', 'ú', 'ñ', 'Ñ', 'ª',
    'º', '¿', '⌐', '¬', '½', '¼', '¡', '«', '»', '░', '▒', '▓', '│', '┤', '╡', '╢', '╖', '╕', '╣', '║', '╗', '╝', '╜', '╛', '┐', '└', '┴', '┬', '├', '─', '┼', '╞', '╟', '╚', '╔', '╩', '╦', '╠', '═',
    '╬', '╧', '╨', '╤', '╥', '╙', '╘', '╒', '╓', '╫', '╪', '┘', '┌', '█', '▄', '▌', '▐', '▀', 'α', 'ß', 'Γ', 'π', 'Σ', 'σ', 'µ', 'τ', 'Φ', 'Θ', 'Ω', 'δ', '∞', 'φ', 'ε', '∩', '≡', '±', '≥', '≤', '⌠', '⌡',
    '÷', '≈', '°', '∙', '·', '√', 'ⁿ', '²', '■', '\u{a0}',
];

/// Decode CP437.
pub fn cp437(raw: &[u8]) -> String {
    raw.iter().map(|&b| if b < 0x80 { b as char } else { CP437_HIGH[(b - 0x80) as usize] }).collect()
}

/// Decode Windows-1256.
pub fn cp1256(raw: &[u8]) -> String {
    encoding_rs::WINDOWS_1256.decode_without_bom_handling(raw).0.into_owned()
}

fn is_arabic(c: char) -> bool {
    matches!(c as u32, 0x0600..=0x06FF | 0x0750..=0x077F | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF)
}

/// Is the user's ANSI code page Arabic (1256)?
pub fn system_is_arabic() -> bool {
    #[cfg(windows)]
    unsafe {
        windows::Win32::Globalization::GetACP() == 1256
    }
    #[cfg(not(windows))]
    false
}

/// Guess the legacy encoding of the non-UTF-8 names of one archive: Windows-1256 when most of
/// their non-ASCII characters become Arabic letters there (a lower bar on an Arabic system).
pub fn guess<'a>(raws: impl IntoIterator<Item = &'a [u8]>, arabic_system: bool) -> NameEncoding {
    let (mut high, mut arabic) = (0usize, 0usize);
    for raw in raws {
        if raw.is_ascii() || std::str::from_utf8(raw).is_ok() {
            continue;
        }
        for c in cp1256(raw).chars() {
            if !c.is_ascii() {
                high += 1;
                if is_arabic(c) {
                    arabic += 1;
                }
            }
        }
    }
    if high == 0 {
        return NameEncoding::Cp437;
    }
    let ratio = arabic as f64 / high as f64;
    if (arabic >= 2 && ratio >= 0.6) || (arabic_system && ratio >= 0.5) {
        NameEncoding::Cp1256
    } else {
        NameEncoding::Cp437
    }
}

/// Decode one name: `utf8_flag` (ZIP general-purpose bit 11) or valid UTF-8 wins; otherwise the
/// archive-wide legacy encoding `legacy` (never `Auto` here: resolve with [`guess`] first).
pub fn decode(raw: &[u8], utf8_flag: bool, legacy: NameEncoding) -> String {
    if utf8_flag || raw.is_ascii() {
        return String::from_utf8_lossy(raw).into_owned();
    }
    if let Ok(s) = std::str::from_utf8(raw) {
        return s.to_owned();
    }
    match legacy {
        NameEncoding::Cp1256 => cp1256(raw),
        _ => cp437(raw),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cp1256_arabic_names() {
        // "ملف.txt" in Windows-1256
        let raw: &[u8] = &[0xE3, 0xE1, 0xDD, b'.', b't', b'x', b't'];
        assert_eq!(cp1256(raw), "ملف.txt");
        assert_eq!(guess([raw], false), NameEncoding::Cp1256);
        assert_eq!(decode(raw, false, NameEncoding::Cp1256), "ملف.txt");
        // a German name in CP437 stays CP437
        let de: &[u8] = &[b'M', 0x81, b'l', b'l', b'e', b'r', b' ', 0x94, b'l'];
        assert_eq!(guess([de], false), NameEncoding::Cp437);
        assert_eq!(decode(de, false, NameEncoding::Cp437), "Müller öl");
        // UTF-8 always wins
        assert_eq!(decode("صور/ملف.txt".as_bytes(), false, NameEncoding::Cp437), "صور/ملف.txt");
    }
}
