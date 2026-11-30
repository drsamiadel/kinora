//! Minimal WMI client (COM `IWbemServices`), enough for read-only `SELECT` queries.
//! Call from a thread that initialised COM ([`crate::util::Worker`] does).

use std::collections::HashMap;

use windows::core::{BSTR, PCWSTR};
use windows::Win32::System::Com::{
    CoCreateInstance, CoSetProxyBlanket, CLSCTX_INPROC_SERVER, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE, SAFEARRAY,
};
use windows::Win32::System::Ole::{SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayGetVartype};
use windows::Win32::System::Variant::*;
use windows::Win32::System::Wmi::{IWbemLocator, IWbemServices, WbemLocator, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_GENERIC_FLAG_TYPE};

/// A property value.
#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    /// NULL / empty / unsupported type.
    Null,
    /// Boolean.
    Bool(bool),
    /// Any integer type.
    Int(i64),
    /// Floating point.
    Num(f64),
    /// String (WMI also uses strings for 64-bit integers).
    Str(String),
    /// Array.
    Arr(Vec<Val>),
}

impl Val {
    /// As a signed integer (strings are parsed; WMI sends `uint64` as text).
    pub fn int(&self) -> Option<i64> {
        match self {
            Val::Int(i) => Some(*i),
            Val::Num(f) => Some(f.round() as i64),
            Val::Bool(b) => Some(*b as i64),
            Val::Str(s) => s.trim().parse::<i64>().ok().or_else(|| s.trim().parse::<u64>().ok().map(|u| u.min(i64::MAX as u64) as i64)),
            _ => None,
        }
    }
    /// As an unsigned integer.
    pub fn uint(&self) -> Option<u64> {
        match self {
            Val::Str(s) => s.trim().parse::<u64>().ok(),
            _ => self.int().filter(|i| *i >= 0).map(|i| i as u64),
        }
    }
    /// As text (None for NULL / arrays).
    pub fn text(&self) -> Option<String> {
        match self {
            Val::Str(s) => Some(s.trim().to_owned()),
            Val::Int(i) => Some(i.to_string()),
            Val::Num(f) => Some(f.to_string()),
            Val::Bool(b) => Some(b.to_string()),
            _ => None,
        }
    }
    /// As a bool.
    pub fn bool(&self) -> Option<bool> {
        match self {
            Val::Bool(b) => Some(*b),
            _ => self.int().map(|i| i != 0),
        }
    }
    /// Integers of an array (a scalar becomes a one-item list).
    pub fn ints(&self) -> Vec<i64> {
        match self {
            Val::Arr(a) => a.iter().filter_map(Val::int).collect(),
            v => v.int().into_iter().collect(),
        }
    }
}

/// One result row: property name → value.
pub type Row = HashMap<String, Val>;

/// Helpers to read a property out of a [`Row`].
pub trait RowExt {
    /// Property as u64.
    fn u64(&self, k: &str) -> Option<u64>;
    /// Property as i64.
    fn i64(&self, k: &str) -> Option<i64>;
    /// Property as non-empty text.
    fn str(&self, k: &str) -> Option<String>;
    /// Property as bool.
    fn flag(&self, k: &str) -> Option<bool>;
}

impl RowExt for Row {
    fn u64(&self, k: &str) -> Option<u64> {
        self.get(k).and_then(Val::uint)
    }
    fn i64(&self, k: &str) -> Option<i64> {
        self.get(k).and_then(Val::int)
    }
    fn str(&self, k: &str) -> Option<String> {
        self.get(k).and_then(Val::text).filter(|s| !s.is_empty())
    }
    fn flag(&self, k: &str) -> Option<bool> {
        self.get(k).and_then(Val::bool)
    }
}

/// A connection to one WMI namespace.
pub struct Wmi {
    svc: IWbemServices,
}

impl Wmi {
    /// Connect to a namespace such as `root\cimv2`, `root\WMI`,
    /// `root\Microsoft\Windows\Storage`. None when WMI is unavailable.
    pub fn connect(namespace: &str) -> Option<Wmi> {
        unsafe {
            let loc: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).ok()?;
            let empty = BSTR::new();
            let svc = loc.ConnectServer(&BSTR::from(namespace), &empty, &empty, &empty, 0, &empty, None).ok()?;
            // Impersonation on the proxy: required by most providers when the process did not
            // call CoInitializeSecurity itself (GPUI does not).
            let _ = CoSetProxyBlanket(&svc, 10 /* RPC_C_AUTHN_WINNT */, 0 /* RPC_C_AUTHZ_NONE */, PCWSTR::null(), RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE, None, EOAC_NONE);
            Some(Wmi { svc })
        }
    }

    /// Run a WQL query and read `props` of every result (missing / denied properties are
    /// absent from the row). Err carries the HRESULT text (e.g. access denied).
    pub fn query(&self, wql: &str, props: &[&str]) -> Result<Vec<Row>, String> {
        let mut rows = Vec::new();
        unsafe {
            let flags = WBEM_GENERIC_FLAG_TYPE(WBEM_FLAG_FORWARD_ONLY.0 | WBEM_FLAG_RETURN_IMMEDIATELY.0);
            let en = self.svc.ExecQuery(&BSTR::from("WQL"), &BSTR::from(wql), flags, None).map_err(|e| e.message())?;
            let _ = CoSetProxyBlanket(&en, 10, 0, PCWSTR::null(), RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE, None, EOAC_NONE);
            let names: Vec<Vec<u16>> = props.iter().map(|p| p.encode_utf16().chain(Some(0)).collect()).collect();
            loop {
                let mut objs = [None];
                let mut n = 0u32;
                let hr = en.Next(15_000, &mut objs, &mut n);
                if n == 0 {
                    if hr.is_err() && rows.is_empty() {
                        return Err(windows::core::Error::from_hresult(hr).message());
                    }
                    break;
                }
                let Some(obj) = objs[0].take() else { break };
                let mut row = Row::new();
                for (p, w) in props.iter().zip(&names) {
                    let mut v = VARIANT::default();
                    if obj.Get(PCWSTR(w.as_ptr()), 0, &mut v, None, None).is_ok() {
                        row.insert((*p).to_owned(), conv(&v));
                        let _ = VariantClear(&mut v);
                    }
                }
                rows.push(row);
            }
        }
        Ok(rows)
    }
}

unsafe fn conv(v: &VARIANT) -> Val {
    unsafe {
        let inner = &v.Anonymous.Anonymous;
        let vt = inner.vt;
        let d = &inner.Anonymous;
        if vt.0 & VT_ARRAY.0 != 0 {
            return array(d.parray);
        }
        match vt {
            VT_BSTR => Val::Str(d.bstrVal.to_string()),
            VT_BOOL => Val::Bool(d.boolVal.0 != 0),
            VT_I1 => Val::Int(d.cVal as i64),
            VT_UI1 => Val::Int(d.bVal as i64),
            VT_I2 => Val::Int(d.iVal as i64),
            VT_UI2 => Val::Int(d.uiVal as i64),
            VT_I4 | VT_INT => Val::Int(d.lVal as i64),
            VT_UI4 | VT_UINT => Val::Int(d.ulVal as i64),
            VT_I8 => Val::Int(d.llVal),
            VT_UI8 => Val::Int(d.ullVal.min(i64::MAX as u64) as i64),
            VT_R4 => Val::Num(d.fltVal as f64),
            VT_R8 => Val::Num(d.dblVal),
            _ => Val::Null,
        }
    }
}

unsafe fn array(sa: *mut SAFEARRAY) -> Val {
    if sa.is_null() {
        return Val::Arr(Vec::new());
    }
    unsafe {
        let (Ok(lo), Ok(hi), Ok(vt)) = (SafeArrayGetLBound(sa, 1), SafeArrayGetUBound(sa, 1), SafeArrayGetVartype(sa)) else {
            return Val::Arr(Vec::new());
        };
        let mut out = Vec::new();
        for i in lo..=hi.min(lo + 4096) {
            let idx = i;
            macro_rules! el {
                ($t:ty, $map:expr) => {{
                    let mut x: $t = Default::default();
                    if SafeArrayGetElement(sa, &idx, &mut x as *mut _ as *mut _).is_ok() {
                        out.push($map(x));
                    }
                }};
            }
            match vt {
                VT_I4 | VT_INT => el!(i32, |x: i32| Val::Int(x as i64)),
                VT_UI4 | VT_UINT => el!(u32, |x: u32| Val::Int(x as i64)),
                VT_I2 => el!(i16, |x: i16| Val::Int(x as i64)),
                VT_UI2 => el!(u16, |x: u16| Val::Int(x as i64)),
                VT_UI1 => el!(u8, |x: u8| Val::Int(x as i64)),
                VT_I8 => el!(i64, Val::Int),
                VT_R8 => el!(f64, Val::Num),
                VT_BSTR => el!(windows::core::BSTR, |x: windows::core::BSTR| Val::Str(x.to_string())),
                _ => {}
            }
        }
        Val::Arr(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn val_conversions() {
        assert_eq!(Val::Str("500107862016".into()).uint(), Some(500107862016));
        assert_eq!(Val::Str("18446744073709551615".into()).int(), Some(i64::MAX));
        assert_eq!(Val::Int(3).bool(), Some(true));
        assert_eq!(Val::Arr(vec![Val::Int(2), Val::Int(5)]).ints(), vec![2, 5]);
        assert_eq!(Val::Int(7).ints(), vec![7]);
        assert_eq!(Val::Null.text(), None);
    }

    #[test]
    fn live_query_memory() {
        let _w = crate::util::Worker::enter(false);
        let Some(w) = Wmi::connect("root\\cimv2") else { return };
        let rows = w.query("SELECT Capacity FROM Win32_PhysicalMemory", &["Capacity"]).unwrap_or_default();
        for r in &rows {
            assert!(r.u64("Capacity").unwrap_or(0) > 0);
        }
    }
}
