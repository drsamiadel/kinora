//! Last boot: when, how long it took, and which startup apps / services Windows measured as
//! slow (`Microsoft-Windows-Diagnostics-Performance/Operational`: event 100 = boot duration,
//! 101 = an app slowed the boot, 103 = a service slowed the boot). Reading that log usually
//! needs administrator rights; without them only the boot time from the uptime is known.

use std::collections::HashMap;

use windows::core::PCWSTR;
use windows::Win32::System::EventLog::*;
use windows::Win32::System::SystemInformation::GetTickCount64;

use crate::util::{unix_now, wide};

const CHANNEL: &str = "Microsoft-Windows-Diagnostics-Performance/Operational";

/// What is known about the last boot.
#[derive(Clone, Debug, Default)]
pub struct BootInfo {
    /// Last (full) boot, Unix seconds (from the uptime).
    pub boot_time: u64,
    /// The performance log could be read.
    pub log_readable: bool,
    /// Duration of the most recent measured boot (ms), with the time it was logged.
    pub boot_ms: Option<u32>,
    /// When that measured boot happened (Unix seconds).
    pub measured_at: u64,
    /// Apps Windows measured as slowing the boot: lower-case file name → ms.
    pub apps: HashMap<String, u32>,
    /// Services measured as slowing the boot: lower-case service name → ms.
    pub services: HashMap<String, u32>,
}

/// Read the boot facts (worker thread; a few ms, or nothing when the log is not readable).
pub fn read() -> BootInfo {
    let uptime = unsafe { GetTickCount64() } / 1000;
    let mut b = BootInfo { boot_time: unix_now().saturating_sub(uptime), ..Default::default() };
    let Some(events) = query("*[System[(EventID=100)]]", 1) else { return b };
    b.log_readable = true;
    if let Some(x) = events.first() {
        b.boot_ms = xml_data(x, "BootTime").and_then(|s| s.parse().ok());
        b.measured_at = xml_attr(x, "TimeCreated", "SystemTime").and_then(|s| parse_iso(&s)).unwrap_or(0);
    }
    for x in query("*[System[(EventID=101 or EventID=103)]]", 400).unwrap_or_default() {
        let id = xml_tag(&x, "EventID").unwrap_or_default();
        let ms: u32 = xml_data(&x, "TotalTime").and_then(|s| s.parse().ok()).unwrap_or(0);
        if id == "101" {
            if let Some(f) = xml_data(&x, "FileName").or_else(|| xml_data(&x, "Name")) {
                let f = f.rsplit(['\\', '/']).next().unwrap_or(&f).to_lowercase();
                b.apps.entry(f).or_insert(ms);
            }
        } else if let Some(n) = xml_data(&x, "Name") {
            b.services.entry(n.to_lowercase()).or_insert(ms);
        }
    }
    b
}

/// Newest-first events matching `xpath`, rendered as XML (None when the log cannot be read).
fn query(xpath: &str, max: usize) -> Option<Vec<String>> {
    let ch = wide(CHANNEL);
    let q = wide(xpath);
    unsafe {
        let h = EvtQuery(None, PCWSTR(ch.as_ptr()), PCWSTR(q.as_ptr()), EvtQueryChannelPath.0 | EvtQueryReverseDirection.0).ok()?;
        let mut out = Vec::new();
        'outer: while out.len() < max {
            let mut evs = [0isize; 16];
            let mut n = 0u32;
            if EvtNext(h, &mut evs, 1000, 0, &mut n).is_err() || n == 0 {
                break;
            }
            for &e in &evs[..n as usize] {
                let eh = EVT_HANDLE(e);
                if out.len() < max {
                    if let Some(x) = render(eh) {
                        out.push(x);
                    }
                }
                let _ = EvtClose(eh);
            }
            if out.len() >= max {
                break 'outer;
            }
        }
        let _ = EvtClose(h);
        Some(out)
    }
}

fn render(e: EVT_HANDLE) -> Option<String> {
    unsafe {
        let mut used = 0u32;
        let mut count = 0u32;
        let _ = EvtRender(None, e, EvtRenderEventXml.0, 0, None, &mut used, &mut count);
        if used == 0 {
            return None;
        }
        let mut buf = vec![0u16; used as usize / 2 + 1];
        EvtRender(None, e, EvtRenderEventXml.0, (buf.len() * 2) as u32, Some(buf.as_mut_ptr() as *mut _), &mut used, &mut count).ok()?;
        Some(crate::util::from_wide(&buf))
    }
}

/// `<Data Name="name">value</Data>`
pub fn xml_data(xml: &str, name: &str) -> Option<String> {
    for q in ['"', '\''] {
        let pat = format!("<Data Name={q}{name}{q}>");
        if let Some(i) = xml.find(&pat) {
            let rest = &xml[i + pat.len()..];
            let end = rest.find('<')?;
            return Some(unescape(rest[..end].trim()));
        }
    }
    None
}

/// `<tag>value</tag>` (first, attributes allowed).
pub fn xml_tag(xml: &str, tag: &str) -> Option<String> {
    let i = xml.find(&format!("<{tag}"))?;
    let rest = &xml[i + tag.len() + 1..];
    let gt = rest.find('>')?;
    if rest[..gt].ends_with('/') {
        return None;
    }
    let body = &rest[gt + 1..];
    let end = body.find('<')?;
    Some(unescape(body[..end].trim()))
}

/// `<tag attr="value" …>`
pub fn xml_attr(xml: &str, tag: &str, attr: &str) -> Option<String> {
    let i = xml.find(&format!("<{tag}"))?;
    let rest = &xml[i..];
    let gt = rest.find('>')?;
    attr_in(&rest[..gt], attr)
}

/// `attr="value"` inside one start tag.
pub fn attr_in(tag: &str, attr: &str) -> Option<String> {
    for q in ['"', '\''] {
        let pat = format!(" {attr}={q}");
        if let Some(j) = tag.find(&pat) {
            let v = &tag[j + pat.len()..];
            let end = v.find(q)?;
            return Some(unescape(&v[..end]));
        }
    }
    None
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// `2026-11-27T08:00:00.1234567Z` → Unix seconds.
pub fn parse_iso(s: &str) -> Option<u64> {
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let time = time.trim_end_matches('Z');
    let mut t = time.split(':');
    let (hh, mm) = (t.next()?.parse::<i64>().ok()?, t.next()?.parse::<i64>().ok()?);
    let ss = t.next().and_then(|x| x.split('.').next()?.parse::<i64>().ok()).unwrap_or(0);
    // days from civil (Howard Hinnant)
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = if y2 >= 0 { y2 } else { y2 - 399 } / 400;
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86400 + hh * 3600 + mm * 60 + ss;
    (secs >= 0).then_some(secs as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EV: &str = r#"<Event xmlns="http://schemas.microsoft.com/win/2004/08/events/event"><System><Provider Name="Microsoft-Windows-Diagnostics-Performance"/><EventID>101</EventID><TimeCreated SystemTime="2026-11-27T08:00:05.1234567Z"/></System><EventData><Data Name="FileName">C:\Program Files\Spotify\Spotify.exe</Data><Data Name="Name">Spotify</Data><Data Name="TotalTime">4210</Data><Data Name="BootTime">41234</Data></EventData></Event>"#;

    #[test]
    fn parses_event_xml() {
        assert_eq!(xml_tag(EV, "EventID").as_deref(), Some("101"));
        assert_eq!(xml_data(EV, "TotalTime").as_deref(), Some("4210"));
        assert_eq!(xml_data(EV, "FileName").as_deref(), Some("C:\\Program Files\\Spotify\\Spotify.exe"));
        assert_eq!(xml_attr(EV, "TimeCreated", "SystemTime").as_deref(), Some("2026-11-27T08:00:05.1234567Z"));
        assert_eq!(xml_data(EV, "Missing"), None);
    }

    #[test]
    fn iso_dates() {
        assert_eq!(parse_iso("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso("2000-03-01T00:00:01.5Z"), Some(951_868_801));
    }

    #[test]
    fn read_never_panics() {
        let b = read();
        assert!(b.boot_time > 0);
    }
}
