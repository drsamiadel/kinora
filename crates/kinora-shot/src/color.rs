//! Colour picker values: HEX / RGB / HSL text, parsing, and the picked-colour history
//! (`shot.colors`, newest first).

use kinora_shell_core::settings;

use crate::keys;

/// An sRGB colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgb(pub u8, pub u8, pub u8);

/// Text format for copied colours (`shot.pickerFormat`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// `#1A2B3C`
    Hex,
    /// `rgb(26, 43, 60)`
    Rgb,
    /// `hsl(210, 40%, 17%)`
    Hsl,
}

impl Format {
    /// All formats, settings order.
    pub const ALL: [Format; 3] = [Format::Hex, Format::Rgb, Format::Hsl];

    /// From the settings index.
    pub fn from_index(i: i32) -> Format {
        match i {
            1 => Format::Rgb,
            2 => Format::Hsl,
            _ => Format::Hex,
        }
    }

    /// Settings index.
    pub fn index(self) -> i32 {
        match self {
            Format::Hex => 0,
            Format::Rgb => 1,
            Format::Hsl => 2,
        }
    }

    /// Short label.
    pub fn label(self) -> &'static str {
        match self {
            Format::Hex => "HEX",
            Format::Rgb => "RGB",
            Format::Hsl => "HSL",
        }
    }

    /// The format chosen in Settings.
    pub fn current() -> Format {
        Format::from_index(settings::get_int(keys::PICKER_FORMAT, 0))
    }
}

impl Rgb {
    /// From `0xRRGGBB`.
    pub fn from_u32(c: u32) -> Rgb {
        Rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
    }

    /// As `0xRRGGBB`.
    pub fn to_u32(self) -> u32 {
        (self.0 as u32) << 16 | (self.1 as u32) << 8 | self.2 as u32
    }

    /// `#RRGGBB` (upper case).
    pub fn hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.0, self.1, self.2)
    }

    /// `rgb(r, g, b)`.
    pub fn rgb(self) -> String {
        format!("rgb({}, {}, {})", self.0, self.1, self.2)
    }

    /// Hue (0..360), saturation and lightness (0..100), rounded.
    pub fn to_hsl(self) -> (u32, u32, u32) {
        let (r, g, b) = (self.0 as f32 / 255.0, self.1 as f32 / 255.0, self.2 as f32 / 255.0);
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let l = (max + min) / 2.0;
        let d = max - min;
        if d < 1e-6 {
            return (0, 0, (l * 100.0).round() as u32);
        }
        let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
        let h = if max == r {
            ((g - b) / d).rem_euclid(6.0)
        } else if max == g {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        } * 60.0;
        ((h.round() as u32) % 360, (s * 100.0).round() as u32, (l * 100.0).round() as u32)
    }

    /// `hsl(h, s%, l%)`.
    pub fn hsl(self) -> String {
        let (h, s, l) = self.to_hsl();
        format!("hsl({h}, {s}%, {l}%)")
    }

    /// Text in a format.
    pub fn format(self, f: Format) -> String {
        match f {
            Format::Hex => self.hex(),
            Format::Rgb => self.rgb(),
            Format::Hsl => self.hsl(),
        }
    }

    /// Relative luminance is high (draw dark text on it)?
    pub fn is_light(self) -> bool {
        (0.299 * self.0 as f32 + 0.587 * self.1 as f32 + 0.114 * self.2 as f32) > 150.0
    }

    /// Parse `#abc`, `#aabbcc`, `aabbcc` or `rgb(1, 2, 3)`.
    pub fn parse(s: &str) -> Option<Rgb> {
        let s = s.trim();
        if let Some(inner) = s.strip_prefix("rgb(").and_then(|r| r.strip_suffix(')')) {
            let v: Vec<u8> = inner.split(',').map(|p| p.trim().parse::<u8>()).collect::<Result<_, _>>().ok()?;
            return (v.len() == 3).then(|| Rgb(v[0], v[1], v[2]));
        }
        let h = s.strip_prefix('#').unwrap_or(s);
        if !h.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        match h.len() {
            3 => {
                let d: Vec<u8> = h.chars().map(|c| c.to_digit(16).unwrap() as u8 * 17).collect();
                Some(Rgb(d[0], d[1], d[2]))
            }
            6 => u32::from_str_radix(h, 16).ok().map(Rgb::from_u32),
            _ => None,
        }
    }
}

/// Most colours kept in the history.
pub const HISTORY_MAX: usize = 24;

/// `list` with `c` moved / added to the front, at most `max` long.
pub fn push_history(list: &[Rgb], c: Rgb, max: usize) -> Vec<Rgb> {
    let mut v = Vec::with_capacity(max);
    v.push(c);
    v.extend(list.iter().copied().filter(|x| *x != c));
    v.truncate(max);
    v
}

/// Picked colours, newest first.
pub fn history() -> Vec<Rgb> {
    settings::get_list(keys::COLORS).iter().filter_map(|s| Rgb::parse(s)).collect()
}

/// Remember a picked colour.
pub fn remember(c: Rgb) {
    let v = push_history(&history(), c, HISTORY_MAX);
    let s: Vec<String> = v.iter().map(|c| c.hex()).collect();
    settings::set_list(keys::COLORS, &s);
}

/// Forget every picked colour.
pub fn clear_history() {
    settings::remove(keys::COLORS);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        let c = Rgb(26, 43, 60);
        assert_eq!(c.hex(), "#1A2B3C");
        assert_eq!(c.rgb(), "rgb(26, 43, 60)");
        assert_eq!(c.hsl(), "hsl(210, 40%, 17%)");
        assert_eq!(Rgb(255, 0, 0).hsl(), "hsl(0, 100%, 50%)");
        assert_eq!(Rgb(0, 255, 0).hsl(), "hsl(120, 100%, 50%)");
        assert_eq!(Rgb(0, 0, 255).hsl(), "hsl(240, 100%, 50%)");
        assert_eq!(Rgb(128, 128, 128).hsl(), "hsl(0, 0%, 50%)");
        assert_eq!(Rgb(255, 0, 128).to_hsl().0, 330);
        assert_eq!(Rgb::from_u32(0x1a2b3c), c);
        assert_eq!(c.to_u32(), 0x1a2b3c);
        assert_eq!(c.format(Format::from_index(2)), c.hsl());
        assert!(Rgb(250, 250, 250).is_light() && !Rgb(10, 10, 10).is_light());
    }

    #[test]
    fn parsing() {
        assert_eq!(Rgb::parse("#1A2B3C"), Some(Rgb(26, 43, 60)));
        assert_eq!(Rgb::parse("1a2b3c"), Some(Rgb(26, 43, 60)));
        assert_eq!(Rgb::parse("#fff"), Some(Rgb(255, 255, 255)));
        assert_eq!(Rgb::parse("rgb(1, 2, 3)"), Some(Rgb(1, 2, 3)));
        assert_eq!(Rgb::parse("rgb(1, 2)"), None);
        assert_eq!(Rgb::parse("#12345"), None);
        assert_eq!(Rgb::parse("#zzzzzz"), None);
    }

    #[test]
    fn history_order() {
        let (a, b, c) = (Rgb(1, 1, 1), Rgb(2, 2, 2), Rgb(3, 3, 3));
        let v = push_history(&[a, b, c], b, 24);
        assert_eq!(v, vec![b, a, c]);
        let v = push_history(&[a, b, c], Rgb(9, 9, 9), 3);
        assert_eq!(v, vec![Rgb(9, 9, 9), a, b]);
    }
}
