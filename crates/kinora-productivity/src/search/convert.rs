//! Unit conversions for quick search: length, weight, temperature.
//!
//! Query shape: `<number> <unit> [to|in|as|=|->|>|إلى|الى] [<unit>]`, e.g. `5 km to mi`,
//! `72 f`, `١٠ كم إلى ميل`. Without a target unit each unit has a sensible default
//! (`km` → `mi`, `°C` → `°F`…). Feed it [`normalise`](super::fuzzy::normalise)d text.

use super::calc::format_number;
use crate::text::lower;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cat {
    Length,
    Weight,
    Temp,
}

struct Unit {
    /// `|`-separated lower-case aliases.
    names: &'static str,
    cat: Cat,
    /// Factor to the base unit (m, kg); for temperatures 0 = °C, 1 = °F, 2 = K.
    factor: f64,
    sym: &'static str,
    /// Default target (one of its aliases).
    def: &'static str,
}

const UNITS: &[Unit] = &[
    Unit { names: "mm|millimeter|millimeters|millimetre|millimetres|مم|ملم|مليمتر", cat: Cat::Length, factor: 0.001, sym: "mm", def: "in" },
    Unit { names: "cm|centimeter|centimeters|centimetre|centimetres|سم|سنتيمتر|سنتمتر", cat: Cat::Length, factor: 0.01, sym: "cm", def: "in" },
    Unit { names: "m|meter|meters|metre|metres|م|متر|أمتار", cat: Cat::Length, factor: 1.0, sym: "m", def: "ft" },
    Unit { names: "km|kilometer|kilometers|kilometre|kilometres|كم|كيلومتر", cat: Cat::Length, factor: 1000.0, sym: "km", def: "mi" },
    Unit { names: "in|inch|inches|\"|بوصة|إنش|انش", cat: Cat::Length, factor: 0.0254, sym: "in", def: "cm" },
    Unit { names: "ft|foot|feet|'|قدم|أقدام", cat: Cat::Length, factor: 0.3048, sym: "ft", def: "m" },
    Unit { names: "yd|yard|yards|ياردة", cat: Cat::Length, factor: 0.9144, sym: "yd", def: "m" },
    Unit { names: "mi|mile|miles|ميل|أميال", cat: Cat::Length, factor: 1609.344, sym: "mi", def: "km" },
    Unit { names: "nmi|nautical mile|nautical miles|ميل بحري", cat: Cat::Length, factor: 1852.0, sym: "nmi", def: "km" },
    Unit { names: "mg|milligram|milligrams|ملغ|مجم|مليغرام", cat: Cat::Weight, factor: 1e-6, sym: "mg", def: "g" },
    Unit { names: "g|gram|grams|غ|جم|غرام|جرام", cat: Cat::Weight, factor: 0.001, sym: "g", def: "oz" },
    Unit { names: "kg|kilogram|kilograms|kilo|kilos|كغ|كجم|كيلو|كيلوغرام|كيلوجرام", cat: Cat::Weight, factor: 1.0, sym: "kg", def: "lb" },
    Unit { names: "t|tonne|tonnes|ton|tons|طن", cat: Cat::Weight, factor: 1000.0, sym: "t", def: "lb" },
    Unit { names: "oz|ounce|ounces|أونصة|اونصة", cat: Cat::Weight, factor: 0.028349523125, sym: "oz", def: "g" },
    Unit { names: "lb|lbs|pound|pounds|رطل|باوند", cat: Cat::Weight, factor: 0.45359237, sym: "lb", def: "kg" },
    Unit { names: "st|stone|stones", cat: Cat::Weight, factor: 6.35029318, sym: "st", def: "kg" },
    Unit { names: "c|°c|celsius|centigrade|مئوية|سيليزي", cat: Cat::Temp, factor: 0.0, sym: "°C", def: "°f" },
    Unit { names: "f|°f|fahrenheit|فهرنهايت", cat: Cat::Temp, factor: 1.0, sym: "°F", def: "°c" },
    Unit { names: "k|kelvin|كلفن", cat: Cat::Temp, factor: 2.0, sym: "K", def: "°c" },
];

fn find_unit(n: &str) -> Option<&'static Unit> {
    let n = lower(n.trim());
    if n.is_empty() {
        return None;
    }
    UNITS.iter().find(|u| u.names.split('|').any(|a| a == n))
}

fn to_kelvin(v: f64, t: usize) -> f64 {
    match t {
        0 => v + 273.15,
        1 => (v - 32.0) * 5.0 / 9.0 + 273.15,
        _ => v,
    }
}

fn from_kelvin(k: f64, t: usize) -> f64 {
    match t {
        0 => k - 273.15,
        1 => (k - 273.15) * 9.0 / 5.0 + 32.0,
        _ => k,
    }
}

/// A conversion result.
#[derive(Clone, Debug, PartialEq)]
pub struct Conversion {
    /// `"5 km = 3.1069 mi"`.
    pub title: String,
    /// The converted number alone (what Enter copies), e.g. `"3.1069"`.
    pub value: String,
}

/// Convert, or `None` when the query is not a conversion.
pub fn convert(q: &str) -> Option<Conversion> {
    let c: Vec<char> = q.chars().collect();
    let mut i = 0;
    while i < c.len() && c[i].is_whitespace() {
        i += 1;
    }
    let st = i;
    if i < c.len() && (c[i] == '-' || c[i] == '+') {
        i += 1;
    }
    let mut digits = false;
    while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.') {
        digits |= c[i].is_ascii_digit();
        i += 1;
    }
    if !digits {
        return None;
    }
    let v: f64 = c[st..i].iter().collect::<String>().parse().ok()?;
    let rest = lower(&c[i..].iter().collect::<String>());
    let (mut from_s, mut to_s) = (rest.clone(), String::new());
    for sep in [" to ", " in ", " as ", "->", "=", ">", " إلى ", " الى "] {
        if let Some(p) = rest.find(sep) {
            from_s = rest[..p].to_owned();
            to_s = rest[p + sep.len()..].to_owned();
            break;
        }
    }
    let from = find_unit(&from_s)?;
    let to = if to_s.trim().is_empty() { find_unit(from.def)? } else { find_unit(&to_s)? };
    if to.cat != from.cat || std::ptr::eq(to, from) {
        return None;
    }
    let r = if from.cat == Cat::Temp {
        from_kelvin(to_kelvin(v, from.factor as usize), to.factor as usize)
    } else {
        v * from.factor / to.factor
    };
    if !r.is_finite() {
        return None;
    }
    let rs = format_number((r * 10000.0).round() / 10000.0);
    Some(Conversion { title: format!("{} {} = {} {}", format_number(v), from.sym, rs, to.sym), value: rs })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::fuzzy::normalise;

    fn val(q: &str) -> String {
        convert(q).unwrap_or_else(|| panic!("{q} did not convert")).value
    }

    #[test]
    fn lengths_and_weights() {
        assert_eq!(val("5 km to mi"), "3.1069");
        assert_eq!(val("1 mi"), "1.6093");
        assert_eq!(val("12in in cm"), "30.48");
        assert_eq!(val("2 kg"), "4.4092");
        assert_eq!(val("1 lb -> g"), "453.5924");
        assert_eq!(convert("3 m = ft").unwrap().title, "3 m = 9.8425 ft");
    }

    #[test]
    fn temperatures() {
        assert_eq!(val("100 c"), "212");
        assert_eq!(val("32 °F"), "0");
        assert_eq!(val("0 k to c"), "-273.15");
        assert_eq!(val("-40 f to c"), "-40");
    }

    #[test]
    fn arabic() {
        assert_eq!(val(&normalise("١٠ كم إلى ميل")), "6.2137");
        assert_eq!(val(&normalise("٥ كغ")), "11.0231");
        assert_eq!(val("100 مئوية الى فهرنهايت"), "212");
    }

    #[test]
    fn rejects() {
        for q in ["km", "5", "5 parsecs", "5 km to kg", "5 km to km", "hello 5 km"] {
            assert!(convert(q).is_none(), "{q} should not convert");
        }
    }
}
