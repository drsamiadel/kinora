//! Placeholders: `{date}`, `{time}`, `{clipboard}`, `{cursor}` (case-insensitive). Unknown
//! `{words}` stay as typed.

/// Values for the placeholders.
#[derive(Clone, Debug, Default)]
pub struct Ctx {
    /// Short date in the user's format.
    pub date: String,
    /// Time (hours and minutes) in the user's format.
    pub time: String,
    /// Clipboard text (empty when it holds none).
    pub clipboard: String,
}

/// Expanded text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expanded {
    /// Final text (`\n` line breaks).
    pub text: String,
    /// Left-arrow presses needed after inserting to land where `{cursor}` was (0 = at the end).
    pub back: usize,
}

/// Does the text use `{clipboard}` (the caller then reads the clipboard)?
pub fn needs_clipboard(text: &str) -> bool {
    text.to_lowercase().contains("{clipboard}")
}

/// Fill the placeholders. Only the first `{cursor}` counts; others are dropped.
pub fn expand(text: &str, ctx: &Ctx) -> Expanded {
    let mut out = String::new();
    let mut cursor: Option<usize> = None; // byte offset in `out`
    let mut rest = text;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let after = &rest[i..];
        let Some(j) = after.find('}') else {
            out.push_str(after);
            rest = "";
            break;
        };
        let name = after[1..j].to_lowercase();
        match name.as_str() {
            "date" => out.push_str(&ctx.date),
            "time" => out.push_str(&ctx.time),
            "clipboard" => out.push_str(&crate::store::normalize(&ctx.clipboard)),
            "cursor" => {
                if cursor.is_none() {
                    cursor = Some(out.len());
                }
            }
            _ => out.push_str(&after[..=j]),
        }
        rest = &after[j + 1..];
    }
    out.push_str(rest);
    let back = cursor.map(|c| out[c..].chars().count()).unwrap_or(0);
    Expanded { text: out, back }
}

/// Today's date / the time now in the user's format (shell or worker thread).
pub fn now_ctx(clipboard: String) -> Ctx {
    use windows::Win32::Globalization::{GetDateFormatEx, GetTimeFormatEx, DATE_SHORTDATE, TIME_FORMAT_FLAGS};
    const TIME_NOSECONDS: u32 = 0x2;
    let mut d = [0u16; 128];
    let mut t = [0u16; 128];
    let (nd, nt) = unsafe {
        (
            GetDateFormatEx(windows::core::PCWSTR::null(), DATE_SHORTDATE, None, windows::core::PCWSTR::null(), Some(&mut d), windows::core::PCWSTR::null()),
            GetTimeFormatEx(windows::core::PCWSTR::null(), TIME_FORMAT_FLAGS(TIME_NOSECONDS), None, windows::core::PCWSTR::null(), Some(&mut t)),
        )
    };
    let s = |b: &[u16], n: i32| if n > 1 { String::from_utf16_lossy(&b[..n as usize - 1]) } else { String::new() };
    Ctx { date: s(&d, nd), time: s(&t, nt), clipboard }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> Ctx {
        Ctx { date: "2026-11-27".into(), time: "09:30".into(), clipboard: "copied\r\ntext".into() }
    }

    #[test]
    fn placeholders() {
        assert_eq!(expand("Today is {date} at {TIME}", &ctx()), Expanded { text: "Today is 2026-11-27 at 09:30".into(), back: 0 });
        assert_eq!(expand("[{clipboard}]", &ctx()).text, "[copied\ntext]");
        assert_eq!(expand("{unknown} {", &ctx()).text, "{unknown} {");
        assert_eq!(expand("no placeholders", &ctx()).text, "no placeholders");
    }

    #[test]
    fn cursor() {
        let e = expand("Dear {cursor},\nThanks", &ctx());
        assert_eq!(e.text, "Dear ,\nThanks");
        assert_eq!(e.back, ",\nThanks".chars().count());
        let e = expand("<b>{cursor}</b>{cursor}", &ctx());
        assert_eq!((e.text.as_str(), e.back), ("<b></b>", 4));
        let e = expand("مرحبا {cursor} يا صديقي", &ctx());
        assert_eq!(e.back, " يا صديقي".chars().count());
        assert!(needs_clipboard("x {Clipboard}") && !needs_clipboard("{date}"));
    }
}
