//! Offline prayer-time calculation (pure, no I/O; unit-tested).
//!
//! The standard astronomical method (as in PrayTimes.org / adhan): sun declination and equation
//! of time from the Julian day, Dhuhr at solar noon, Fajr / Isha at a sun depression angle (or a
//! fixed interval after Maghrib), Asr when an object's shadow is 1× (standard) or 2× (Hanafi) its
//! length plus the noon shadow, sunrise / sunset at −0.833°. High latitudes where the sun does
//! not go deep enough use a night-portion rule. Results are local clock hours of the given UTC
//! offset; each method's published minute offsets and the user's adjustments are added last.

use std::f64::consts::PI;

/// Calculation method (authority). The order is the `faith.method` choice order (after
/// "Automatic").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Method {
    /// Egyptian General Authority of Survey: Fajr 19.5°, Isha 17.5°.
    Egypt,
    /// Umm al-Qura University, Makkah: Fajr 18.5°, Isha 90 min after Maghrib (120 in Ramadan).
    UmmAlQura,
    /// Muslim World League: Fajr 18°, Isha 17°.
    Mwl,
    /// Islamic Society of North America: 15° / 15°.
    Isna,
    /// University of Islamic Sciences, Karachi: 18° / 18°.
    Karachi,
    /// Dubai (UAE): 18.2° / 18.2°, published offsets.
    Dubai,
    /// Kuwait: 18° / 17.5°.
    Kuwait,
    /// Qatar: Fajr 18°, Isha 90 min.
    Qatar,
    /// Diyanet İşleri Başkanlığı (Turkey): 18° / 17° with Diyanet's temkin offsets.
    Turkey,
    /// Institute of Geophysics, University of Tehran: 17.7° / 14°, Maghrib 4.5°, Jafari midnight.
    Tehran,
}

/// Every method, in `faith.method` order (index + 1; 0 = automatic).
pub const METHODS: [Method; 10] =
    [Method::Egypt, Method::UmmAlQura, Method::Mwl, Method::Isna, Method::Karachi, Method::Dubai, Method::Kuwait, Method::Qatar, Method::Turkey, Method::Tehran];

/// Isha / Maghrib rule: an angle below the horizon or minutes after the previous time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rule {
    /// Sun depression angle (degrees).
    Angle(f64),
    /// Minutes after Maghrib (Isha) / sunset (Maghrib).
    Minutes(f64),
}

impl Method {
    /// English name (translated by the UI).
    pub fn name(self) -> &'static str {
        match self {
            Method::Egypt => "Egyptian General Authority of Survey",
            Method::UmmAlQura => "Umm al-Qura, Makkah",
            Method::Mwl => "Muslim World League",
            Method::Isna => "ISNA (North America)",
            Method::Karachi => "University of Islamic Sciences, Karachi",
            Method::Dubai => "Dubai",
            Method::Kuwait => "Kuwait",
            Method::Qatar => "Qatar",
            Method::Turkey => "Diyanet (Turkey)",
            Method::Tehran => "Tehran (Institute of Geophysics)",
        }
    }
    /// Fajr angle.
    pub fn fajr(self) -> f64 {
        match self {
            Method::Egypt => 19.5,
            Method::UmmAlQura => 18.5,
            Method::Isna => 15.0,
            Method::Dubai => 18.2,
            Method::Tehran => 17.7,
            _ => 18.0,
        }
    }
    /// Isha rule.
    pub fn isha(self) -> Rule {
        match self {
            Method::Egypt | Method::Kuwait => Rule::Angle(17.5),
            Method::UmmAlQura | Method::Qatar => Rule::Minutes(90.0),
            Method::Isna => Rule::Angle(15.0),
            Method::Karachi => Rule::Angle(18.0),
            Method::Dubai => Rule::Angle(18.2),
            Method::Tehran => Rule::Angle(14.0),
            Method::Mwl | Method::Turkey => Rule::Angle(17.0),
        }
    }
    /// Maghrib rule (minutes after sunset, or an angle).
    pub fn maghrib(self) -> Rule {
        match self {
            Method::Tehran => Rule::Angle(4.5),
            _ => Rule::Minutes(0.0),
        }
    }
    /// The method's own published offsets in minutes: Fajr, sunrise, Dhuhr, Asr, Maghrib, Isha.
    pub fn offsets(self) -> [f64; 6] {
        match self {
            Method::Dubai => [0.0, -3.0, 3.0, 3.0, 3.0, 0.0],
            Method::Turkey => [0.0, -7.0, 5.0, 4.0, 7.0, 0.0],
            _ => [0.0; 6],
        }
    }
    /// Default method for an ISO country code.
    pub fn for_country(cc: &str) -> Method {
        match cc {
            "EG" | "SD" | "LY" | "SY" | "LB" | "IQ" | "MY" => Method::Egypt,
            "SA" | "YE" | "BH" | "OM" => Method::UmmAlQura,
            "AE" => Method::Dubai,
            "KW" => Method::Kuwait,
            "QA" => Method::Qatar,
            "TR" | "AZ" => Method::Turkey,
            "IR" => Method::Tehran,
            "PK" | "IN" | "BD" | "AF" => Method::Karachi,
            "US" | "CA" => Method::Isna,
            _ => Method::Mwl,
        }
    }
}

/// Asr shadow factor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asr {
    /// Shafi'i, Maliki, Hanbali (shadow = 1× length).
    Standard,
    /// Hanafi (shadow = 2× length).
    Hanafi,
}

/// Rule for high latitudes (when Fajr / Isha are missing or very far from sunrise / sunset).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HighLat {
    /// No adjustment (times may be missing in summer at high latitudes).
    None,
    /// Middle of the night.
    MiddleOfNight,
    /// One seventh of the night.
    OneSeventh,
    /// Angle / 60 of the night (default).
    AngleBased,
}

/// Everything the calculation needs besides date and place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    /// Authority.
    pub method: Method,
    /// Asr factor.
    pub asr: Asr,
    /// High-latitude rule.
    pub high_lat: HighLat,
    /// User minute adjustments: Fajr, sunrise, Dhuhr, Asr, Maghrib, Isha.
    pub adjust: [f64; 6],
    /// It is Ramadan (Umm al-Qura: Isha 120 min after Maghrib).
    pub ramadan: bool,
}

impl Params {
    /// Defaults of a method (standard Asr, angle-based high-latitude rule, no adjustments).
    pub fn new(method: Method) -> Params {
        Params { method, asr: Asr::Standard, high_lat: HighLat::AngleBased, adjust: [0.0; 6], ramadan: false }
    }
}

/// The six times of one day, in local clock hours (`NaN` when the sun never gets there).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Times {
    /// Fajr.
    pub fajr: f64,
    /// Sunrise (shurooq).
    pub sunrise: f64,
    /// Dhuhr.
    pub dhuhr: f64,
    /// Asr.
    pub asr: f64,
    /// Maghrib.
    pub maghrib: f64,
    /// Isha.
    pub isha: f64,
}

impl Times {
    /// As an array: Fajr, sunrise, Dhuhr, Asr, Maghrib, Isha.
    pub fn all(&self) -> [f64; 6] {
        [self.fajr, self.sunrise, self.dhuhr, self.asr, self.maghrib, self.isha]
    }
}

// ---- math helpers (degrees) ----------------------------------------------------------------------

fn dtr(d: f64) -> f64 {
    d * PI / 180.0
}
fn rtd(r: f64) -> f64 {
    r * 180.0 / PI
}
fn sin(d: f64) -> f64 {
    dtr(d).sin()
}
fn cos(d: f64) -> f64 {
    dtr(d).cos()
}
fn tan(d: f64) -> f64 {
    dtr(d).tan()
}
fn arcsin(x: f64) -> f64 {
    rtd(x.asin())
}
fn arccos(x: f64) -> f64 {
    rtd(x.acos())
}
fn arctan2(y: f64, x: f64) -> f64 {
    rtd(y.atan2(x))
}
fn arccot(x: f64) -> f64 {
    rtd((1.0 / x).atan())
}
fn fix(a: f64, b: f64) -> f64 {
    let a = a - b * (a / b).floor();
    if a < 0.0 {
        a + b
    } else {
        a
    }
}
fn fix_angle(a: f64) -> f64 {
    fix(a, 360.0)
}
fn fix_hour(a: f64) -> f64 {
    fix(a, 24.0)
}
/// Hours from `a` forward to `b` (wrapping at midnight).
fn time_diff(a: f64, b: f64) -> f64 {
    fix_hour(b - a)
}

/// Julian day at 0h UT of a Gregorian date.
pub fn julian(year: i32, month: u32, day: u32) -> f64 {
    let (mut y, mut m) = (year as f64, month as f64);
    if m <= 2.0 {
        y -= 1.0;
        m += 12.0;
    }
    let a = (y / 100.0).floor();
    let b = 2.0 - a + (a / 4.0).floor();
    (365.25 * (y + 4716.0)).floor() + (30.6001 * (m + 1.0)).floor() + day as f64 + b - 1524.5
}

/// Sun declination (degrees) and equation of time (hours) at Julian day `jd`.
pub fn sun_position(jd: f64) -> (f64, f64) {
    let d = jd - 2451545.0;
    let g = fix_angle(357.529 + 0.98560028 * d);
    let q = fix_angle(280.459 + 0.98564736 * d);
    let l = fix_angle(q + 1.915 * sin(g) + 0.020 * sin(2.0 * g));
    let e = 23.439 - 0.00000036 * d;
    let ra = fix_hour(arctan2(cos(e) * sin(l), cos(l)) / 15.0);
    let eqt = q / 15.0 - ra;
    let decl = arcsin(sin(e) * sin(l));
    (decl, eqt)
}

struct Calc {
    lat: f64,
    jdate: f64,
}

impl Calc {
    fn mid_day(&self, t: f64) -> f64 {
        let (_, eqt) = sun_position(self.jdate + t);
        fix_hour(12.0 - eqt)
    }
    /// Time the sun is `angle` degrees below the horizon (`ccw`: before noon).
    fn sun_angle_time(&self, angle: f64, t: f64, ccw: bool) -> f64 {
        let (decl, _) = sun_position(self.jdate + t);
        let noon = self.mid_day(t);
        let x = (-sin(angle) - sin(decl) * sin(self.lat)) / (cos(decl) * cos(self.lat));
        if !(-1.0..=1.0).contains(&x) {
            return f64::NAN;
        }
        let h = arccos(x) / 15.0;
        noon + if ccw { -h } else { h }
    }
    fn asr_time(&self, factor: f64, t: f64) -> f64 {
        let (decl, _) = sun_position(self.jdate + t);
        let angle = -arccot(factor + tan((self.lat - decl).abs()));
        self.sun_angle_time(angle, t, false)
    }
}

/// Sunrise / sunset depression (refraction + sun radius), sea level.
const RISE_SET: f64 = 0.833;

/// Prayer times of a Gregorian date at `lat` / `lon` (degrees, east positive) in local clock
/// hours of UTC offset `tz` (hours, e.g. 2.0 for Cairo in winter).
pub fn compute(year: i32, month: u32, day: u32, lat: f64, lon: f64, tz: f64, p: &Params) -> Times {
    let c = Calc { lat, jdate: julian(year, month, day) - lon / (15.0 * 24.0) };
    let m = p.method;
    // One refinement pass from rough guesses (day portions), as PrayTimes does.
    let fajr = c.sun_angle_time(m.fajr(), 5.0 / 24.0, true);
    let sunrise = c.sun_angle_time(RISE_SET, 6.0 / 24.0, true);
    let dhuhr = c.mid_day(12.0 / 24.0);
    let asr = c.asr_time(if p.asr == Asr::Hanafi { 2.0 } else { 1.0 }, 13.0 / 24.0);
    let sunset = c.sun_angle_time(RISE_SET, 18.0 / 24.0, false);
    let maghrib_a = match m.maghrib() {
        Rule::Angle(a) => c.sun_angle_time(a, 18.0 / 24.0, false),
        Rule::Minutes(_) => sunset,
    };
    let isha_a = match m.isha() {
        Rule::Angle(a) => c.sun_angle_time(a, 18.0 / 24.0, false),
        Rule::Minutes(_) => f64::NAN,
    };
    // To local time.
    let shift = tz - lon / 15.0;
    let (mut fajr, sunrise, dhuhr, asr, sunset, mut maghrib, mut isha) =
        (fajr + shift, sunrise + shift, dhuhr + shift, asr + shift, sunset + shift, maghrib_a + shift, isha_a + shift);
    // High latitudes.
    if p.high_lat != HighLat::None && sunrise.is_finite() && sunset.is_finite() {
        let night = time_diff(sunset, sunrise);
        let portion = |angle: f64| {
            night
                * match p.high_lat {
                    HighLat::MiddleOfNight => 0.5,
                    HighLat::OneSeventh => 1.0 / 7.0,
                    _ => angle / 60.0,
                }
        };
        let pf = portion(m.fajr());
        if fajr.is_nan() || time_diff(fajr, sunrise) > pf {
            fajr = sunrise - pf;
        }
        if let Rule::Angle(a) = m.isha() {
            let pi = portion(a);
            if isha.is_nan() || time_diff(sunset, isha) > pi {
                isha = sunset + pi;
            }
        }
        if let Rule::Angle(a) = m.maghrib() {
            let pm = portion(a);
            if maghrib.is_nan() || time_diff(sunset, maghrib) > pm {
                maghrib = sunset + pm;
            }
        }
    }
    if let Rule::Minutes(mins) = m.maghrib() {
        maghrib = sunset + mins / 60.0;
    }
    if let Rule::Minutes(mins) = m.isha() {
        let mins = if m == Method::UmmAlQura && p.ramadan { 120.0 } else { mins };
        isha = maghrib + mins / 60.0;
    }
    let off = m.offsets();
    let t = [fajr, sunrise, dhuhr, asr, maghrib, isha];
    let mut out = [0.0; 6];
    for i in 0..6 {
        out[i] = t[i] + (off[i] + p.adjust[i]) / 60.0;
    }
    Times { fajr: out[0], sunrise: out[1], dhuhr: out[2], asr: out[3], maghrib: out[4], isha: out[5] }
}

/// Round local hours to the nearest whole minute of the day (0..1440, may exceed for after
/// midnight). `None` for `NaN`.
pub fn to_minutes(h: f64) -> Option<i64> {
    h.is_finite().then(|| (h * 60.0 + 0.5).floor() as i64)
}

/// "HH:MM" (24 h) of local hours, `--:--` when missing. For tests and logs.
pub fn hhmm(h: f64) -> String {
    match to_minutes(h) {
        Some(m) => {
            let m = m.rem_euclid(1440);
            format!("{:02}:{:02}", m / 60, m % 60)
        }
        None => "--:--".into(),
    }
}

// ---- civil dates ----------------------------------------------------------------------------------

/// Days since 1970-01-01 of a Gregorian date.
pub fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y } as i64;
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Gregorian date of days since 1970-01-01.
pub fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    ((if m <= 2 { y + 1 } else { y }) as i32, m, d)
}

/// Day of the week, 0 = Sunday.
pub fn weekday(y: i32, m: u32, d: u32) -> u32 {
    (days_from_civil(y, m, d) + 4).rem_euclid(7) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Within ±2 minutes of a published / reference "HH:MM".
    fn near(got: f64, want: &str, what: &str) {
        let (h, m) = want.split_once(':').unwrap();
        let want_m = h.parse::<i64>().unwrap() * 60 + m.parse::<i64>().unwrap();
        let got_m = to_minutes(got).expect(what);
        assert!((got_m - want_m).abs() <= 2, "{what}: got {} want {want}", hhmm(got));
    }

    fn check(t: Times, want: [&str; 6], place: &str) {
        let names = ["Fajr", "Sunrise", "Dhuhr", "Asr", "Maghrib", "Isha"];
        for (i, w) in want.iter().enumerate() {
            near(t.all()[i], w, &format!("{place} {}", names[i]));
        }
    }

    // Reference tables: the Egyptian survey / Umm al-Qura / Diyanet / MWL methods as published
    // (cross-checked with api.aladhan.com for the same method, date and coordinates).

    #[test]
    fn cairo_egyptian() {
        let p = Params::new(Method::Egypt);
        check(compute(2026, 1, 15, 30.0444, 31.2357, 2.0, &p), ["05:21", "06:52", "12:04", "14:57", "17:17", "18:39"], "Cairo Jan");
        // Egypt observes summer time (UTC+3) in June.
        check(compute(2026, 6, 21, 30.0444, 31.2357, 3.0, &p), ["04:08", "05:54", "12:57", "16:32", "19:59", "21:33"], "Cairo Jun");
    }

    #[test]
    fn mecca_umm_al_qura() {
        let p = Params::new(Method::UmmAlQura);
        check(compute(2026, 1, 15, 21.4225, 39.8262, 3.0, &p), ["05:41", "07:01", "12:30", "15:37", "17:59", "19:29"], "Mecca Jan");
        check(compute(2026, 6, 21, 21.4225, 39.8262, 3.0, &p), ["04:11", "05:39", "12:22", "15:42", "19:06", "20:36"], "Mecca Jun");
        // Ramadan: Isha two hours after Maghrib.
        let r = compute(2026, 1, 15, 21.4225, 39.8262, 3.0, &Params { ramadan: true, ..p });
        near(r.isha, "19:59", "Mecca Ramadan Isha");
    }

    #[test]
    fn istanbul_diyanet() {
        let p = Params::new(Method::Turkey);
        check(compute(2026, 1, 15, 41.0082, 28.9784, 3.0, &p), ["06:50", "08:20", "13:18", "15:44", "18:07", "19:32"], "Istanbul Jan");
        check(compute(2026, 6, 21, 41.0082, 28.9784, 3.0, &p), ["03:24", "05:25", "13:11", "17:11", "20:47", "22:38"], "Istanbul Jun");
    }

    #[test]
    fn london_mwl_high_latitude() {
        let p = Params::new(Method::Mwl);
        check(compute(2026, 1, 15, 51.5074, -0.1278, 0.0, &p), ["05:59", "08:00", "12:10", "14:00", "16:21", "18:15"], "London Jan");
        // In June the sun never reaches 18° below London's horizon: angle-based rule.
        check(compute(2026, 6, 21, 51.5074, -0.1278, 1.0, &p), ["02:31", "04:43", "13:02", "17:25", "21:22", "23:27"], "London Jun");
        let none = compute(2026, 6, 21, 51.5074, -0.1278, 1.0, &Params { high_lat: HighLat::None, ..p });
        assert!(none.fajr.is_nan(), "no adjustment: Fajr missing in June");
    }

    #[test]
    fn hanafi_asr_is_later_and_adjustments_apply() {
        let p = Params::new(Method::Karachi);
        let s = compute(2026, 3, 1, 24.8607, 67.0011, 5.0, &p);
        let h = compute(2026, 3, 1, 24.8607, 67.0011, 5.0, &Params { asr: Asr::Hanafi, ..p });
        assert!(h.asr - s.asr > 0.5, "Hanafi Asr about an hour later");
        let a = compute(2026, 3, 1, 24.8607, 67.0011, 5.0, &Params { adjust: [2.0, 0.0, 0.0, 0.0, -3.0, 0.0], ..p });
        assert!((a.fajr - s.fajr - 2.0 / 60.0).abs() < 1e-9);
        assert!((a.maghrib - s.maghrib + 3.0 / 60.0).abs() < 1e-9);
    }

    #[test]
    fn civil_roundtrip() {
        for z in [-1000i64, 0, 1, 365, 10_000, 20_449, 30_000] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m, d), z);
        }
        assert_eq!(days_from_civil(2026, 11, 27), 20_784);
        assert_eq!(weekday(2026, 11, 27), 5); // Friday
        assert_eq!(hhmm(13.999), "14:00");
    }
}
