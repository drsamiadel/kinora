//! Thin PDH wrapper (English counter paths, so it works on Arabic / Turkish Windows).

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::System::Performance::*;

/// Double, not capped at 100 (`PDH_FMT_NOCAP100`).
const FMT: PDH_FMT = PDH_FMT(PDH_FMT_DOUBLE.0 | 0x8000);

/// An open PDH query. Closed on drop.
pub struct Query {
    q: PDH_HQUERY,
}

/// A counter of a [`Query`].
#[derive(Clone, Copy)]
pub struct Counter(PDH_HCOUNTER);

impl Query {
    /// Open a query on the local machine.
    pub fn open() -> Option<Query> {
        let mut q = PDH_HQUERY::default();
        (unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut q) } == 0).then_some(Query { q })
    }

    /// Add an English counter path (wildcard instances allowed). None when it does not exist.
    pub fn add(&self, path: &str) -> Option<Counter> {
        let mut c = PDH_HCOUNTER::default();
        let p = HSTRING::from(path);
        (unsafe { PdhAddEnglishCounterW(self.q, &p, 0, &mut c) } == 0).then_some(Counter(c))
    }

    /// Take a sample of every counter.
    pub fn collect(&self) -> bool {
        unsafe { PdhCollectQueryData(self.q) == 0 }
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.q);
        }
    }
}

impl Counter {
    /// Value of a single-instance counter (needs two collects for rate counters).
    pub fn value(&self) -> Option<f64> {
        let mut v = PDH_FMT_COUNTERVALUE::default();
        unsafe {
            if PdhGetFormattedCounterValue(self.0, FMT, None, &mut v) != 0 {
                return None;
            }
            (v.CStatus == PDH_CSTATUS_VALID_DATA || v.CStatus == PDH_CSTATUS_NEW_DATA).then_some(v.Anonymous.doubleValue)
        }
    }

    /// Every instance of a wildcard counter as `(instance name, value)`.
    pub fn each(&self) -> Vec<(String, f64)> {
        let mut out = Vec::new();
        unsafe {
            let (mut bytes, mut count) = (0u32, 0u32);
            if PdhGetFormattedCounterArrayW(self.0, FMT, &mut bytes, &mut count, None) != PDH_MORE_DATA || bytes == 0 {
                return out;
            }
            let mut buf = vec![0u64; (bytes as usize).div_ceil(8)];
            let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            if PdhGetFormattedCounterArrayW(self.0, FMT, &mut bytes, &mut count, Some(items)) != 0 {
                return out;
            }
            for i in 0..count as usize {
                let it = &*items.add(i);
                let st = it.FmtValue.CStatus;
                if st == PDH_CSTATUS_VALID_DATA || st == PDH_CSTATUS_NEW_DATA {
                    out.push((it.szName.to_string().unwrap_or_default(), it.FmtValue.Anonymous.doubleValue));
                }
            }
        }
        out
    }
}
