//! Time zones on macOS / other systems (offline, DST-correct through the IANA database in
//! `chrono-tz`). Keys are the Windows zone names the city list and saved settings use
//! ("Egypt Standard Time"), mapped to IANA zones (CLDR `windowsZones`, plus the cities' own
//! choices); IANA names ("Africa/Cairo") are accepted too.

use chrono::{Offset, TimeZone};
use chrono_tz::Tz;

/// Windows zone key → IANA zone, for every key in [`crate::cities`].
const MAP: &[(&str, &str)] = &[
    ("AUS Eastern Standard Time", "Australia/Sydney"),
    ("Afghanistan Standard Time", "Asia/Kabul"),
    ("Arab Standard Time", "Asia/Riyadh"),
    ("Arabian Standard Time", "Asia/Dubai"),
    ("Arabic Standard Time", "Asia/Baghdad"),
    ("Azerbaijan Standard Time", "Asia/Baku"),
    ("Bangladesh Standard Time", "Asia/Dhaka"),
    ("Central Asia Standard Time", "Asia/Almaty"),
    ("Central Europe Standard Time", "Europe/Budapest"),
    ("Central European Standard Time", "Europe/Warsaw"),
    ("Central Standard Time", "America/Chicago"),
    ("E. Africa Standard Time", "Africa/Nairobi"),
    ("E. South America Standard Time", "America/Sao_Paulo"),
    ("Eastern Standard Time", "America/New_York"),
    ("Egypt Standard Time", "Africa/Cairo"),
    ("GMT Standard Time", "Europe/London"),
    ("GTB Standard Time", "Europe/Bucharest"),
    ("Greenwich Standard Time", "Africa/Abidjan"),
    ("India Standard Time", "Asia/Kolkata"),
    ("Iran Standard Time", "Asia/Tehran"),
    ("Jordan Standard Time", "Asia/Amman"),
    ("Libya Standard Time", "Africa/Tripoli"),
    ("Middle East Standard Time", "Asia/Beirut"),
    ("Morocco Standard Time", "Africa/Casablanca"),
    ("Mountain Standard Time", "America/Denver"),
    ("Pacific Standard Time", "America/Los_Angeles"),
    ("Pakistan Standard Time", "Asia/Karachi"),
    ("Romance Standard Time", "Europe/Paris"),
    ("Russian Standard Time", "Europe/Moscow"),
    ("SE Asia Standard Time", "Asia/Bangkok"),
    ("Singapore Standard Time", "Asia/Singapore"),
    ("South Africa Standard Time", "Africa/Johannesburg"),
    ("Sudan Standard Time", "Africa/Khartoum"),
    ("Syria Standard Time", "Asia/Damascus"),
    ("Turkey Standard Time", "Europe/Istanbul"),
    ("W. Central Africa Standard Time", "Africa/Lagos"),
    ("W. Europe Standard Time", "Europe/Berlin"),
    ("West Asia Standard Time", "Asia/Tashkent"),
    ("West Bank Standard Time", "Asia/Hebron"),
];

/// IANA aliases macOS may report that map to the same Windows key as their canonical zone.
const ALIASES: &[(&str, &str)] = &[("Asia/Calcutta", "Asia/Kolkata"), ("Asia/Saigon", "Asia/Bangkok"), ("Europe/Kiev", "Europe/Bucharest")];

fn zone(key: &str) -> Option<Tz> {
    let iana = MAP.iter().find(|(w, _)| w.eq_ignore_ascii_case(key)).map(|(_, i)| *i).unwrap_or(key);
    iana.parse::<Tz>().ok()
}

/// The system zone's IANA name, from `/etc/localtime` (`…/zoneinfo/Africa/Cairo`).
fn system_iana() -> Option<String> {
    let link = std::fs::read_link("/etc/localtime").ok()?;
    let s = link.to_string_lossy().into_owned();
    let i = s.find("zoneinfo/")?;
    Some(s[i + "zoneinfo/".len()..].to_owned())
}

/// Now, UTC epoch seconds.
pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// The system time zone's key: the Windows name when the city list knows the zone (so the
/// default city matches), else the IANA name.
pub fn system_key() -> String {
    let Some(iana) = system_iana() else { return String::new() };
    let canon = ALIASES.iter().find(|(a, _)| *a == iana).map(|(_, c)| *c).unwrap_or(iana.as_str());
    MAP.iter().find(|(_, i)| *i == canon).map(|(w, _)| (*w).to_owned()).unwrap_or(iana)
}

/// Is `key` a time zone we can compute?
pub fn known(key: &str) -> bool {
    key.is_empty() || zone(key).is_some()
}

/// UTC offset in minutes of zone `key` (`""` = the system zone) at `epoch`.
pub fn offset_min(key: &str, epoch: i64) -> i32 {
    let tz = if key.is_empty() { None } else { zone(key) };
    match tz {
        Some(z) => z.timestamp_opt(epoch, 0).single().map(|t| t.offset().fix().local_minus_utc() / 60).unwrap_or(0),
        None => chrono::Local.timestamp_opt(epoch, 0).single().map(|t| t.offset().local_minus_utc() / 60).unwrap_or(0),
    }
}

/// Local civil date and minutes after midnight in zone `key` at `epoch`.
pub fn local_parts(key: &str, epoch: i64) -> ((i32, u32, u32), i64) {
    let l = epoch + offset_min(key, epoch) as i64 * 60;
    let days = l.div_euclid(86_400);
    (crate::prayer::civil_from_days(days), l.rem_euclid(86_400) / 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prayer::days_from_civil;

    #[test]
    fn offsets_of_known_zones() {
        let jan = days_from_civil(2026, 1, 15) * 86_400 + 43_200;
        let jun = days_from_civil(2026, 6, 21) * 86_400 + 43_200;
        assert_eq!(offset_min("Arab Standard Time", jan), 180);
        assert_eq!(offset_min("Turkey Standard Time", jun), 180);
        assert_eq!(offset_min("GMT Standard Time", jan), 0);
        assert_eq!(offset_min("GMT Standard Time", jun), 60);
        assert_eq!(offset_min("Egypt Standard Time", jan), 120);
        assert_eq!(offset_min("Africa/Cairo", jan), 120);
        assert!(known("Egypt Standard Time") && !known("Nowhere Standard Time"));
        for c in crate::cities::CITIES {
            assert!(known(c.tz), "unmapped zone {}", c.tz);
        }
    }
}
