//! Files and folders through the Windows Search index (OLE DB provider `Search.CollatorDSO`).
//!
//! One background worker; [`request`] replaces the pending query and returns its generation,
//! the worker waits a short debounce, runs only the newest query (older ones are cancelled
//! between rows) and stores the result for [`take`]. Nothing runs while nobody searches.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Condvar, Mutex};
use windows::core::{Interface, GUID, PCWSTR};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Search::*;

use super::{Hit, Kind};

/// `DBGUID_DEFAULT` (not exported by the `windows` crate).
const DBGUID_DEFAULT: GUID = GUID::from_u128(0xc8b521fb_5cf3_11ce_ade5_00aa0044773d);
const DEBOUNCE: Duration = Duration::from_millis(130);

#[derive(Default)]
struct Shared {
    query: Mutex<Option<String>>,
    cv: Condvar,
    gen: AtomicU64,
    quit: AtomicBool,
    result: Mutex<Option<(u64, Vec<Hit>)>>,
}

static SHARED: Mutex<Option<Arc<Shared>>> = Mutex::new(None);

fn shared() -> Option<Arc<Shared>> {
    let mut g = SHARED.lock();
    if g.is_none() {
        let st = Arc::new(Shared::default());
        let w = st.clone();
        if std::thread::Builder::new().name("kinora-search-files".into()).spawn(move || worker(w)).is_err() {
            return None;
        }
        *g = Some(st);
    }
    g.clone()
}

/// Ask for the files matching `query` (already normalised). Returns the generation to pass to
/// [`take`]. An empty or 1-char query only cancels the previous one.
pub fn request(query: &str) -> u64 {
    let Some(st) = shared() else { return 0 };
    let gen = st.gen.fetch_add(1, Ordering::SeqCst) + 1;
    *st.result.lock() = None;
    if query.chars().count() >= 2 {
        *st.query.lock() = Some(query.to_owned());
        st.cv.notify_one();
    } else {
        *st.query.lock() = None;
    }
    gen
}

/// Results of generation `gen`, once ready (returned once).
pub fn take(gen: u64) -> Option<Vec<Hit>> {
    let st = SHARED.lock().clone()?;
    let mut r = st.result.lock();
    match r.as_ref() {
        Some((g, _)) if *g == gen => r.take().map(|(_, v)| v),
        _ => None,
    }
}

/// Cancel the pending query (popup closed).
pub fn cancel() {
    if let Some(st) = SHARED.lock().clone() {
        st.gen.fetch_add(1, Ordering::SeqCst);
        *st.query.lock() = None;
        *st.result.lock() = None;
    }
}

/// Stop the worker (module stop).
pub fn shutdown() {
    if let Some(st) = SHARED.lock().take() {
        st.quit.store(true, Ordering::SeqCst);
        st.gen.fetch_add(1, Ordering::SeqCst);
        st.cv.notify_one();
    }
}

fn worker(st: Arc<Shared>) {
    crate::background_thread();
    if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
        return;
    }
    let mut idx = Index::default();
    loop {
        let (q, gen) = {
            let mut g = st.query.lock();
            while g.is_none() && !st.quit.load(Ordering::SeqCst) {
                st.cv.wait(&mut g);
            }
            if st.quit.load(Ordering::SeqCst) {
                break;
            }
            (g.take().unwrap_or_default(), st.gen.load(Ordering::SeqCst))
        };
        std::thread::sleep(DEBOUNCE);
        if st.gen.load(Ordering::SeqCst) != gen {
            continue; // a newer query is (or will be) pending
        }
        let sql = build_sql(&q);
        let mut res = Vec::new();
        if !sql.is_empty() {
            let cancelled = || st.gen.load(Ordering::SeqCst) != gen || st.quit.load(Ordering::SeqCst);
            if idx.query(&sql, &cancelled, &mut res).is_err() {
                idx = Index::default();
                res.clear();
            }
        }
        if st.gen.load(Ordering::SeqCst) != gen {
            continue;
        }
        for r in res.iter_mut() {
            r.score = super::fuzzy::score(&q, &r.title).max(0.0) + super::frecency::bonus(&format!("file:{}", r.target));
        }
        res.sort_by(|a, b| b.score.total_cmp(&a.score));
        *st.result.lock() = Some((gen, res));
    }
    drop(idx);
    unsafe { CoUninitialize() };
}

/// Escape a word for `LIKE '%…%'` in Windows Search SQL.
pub fn sql_escape_like(w: &str) -> String {
    let mut r = String::new();
    for c in w.chars() {
        match c {
            '\'' => r.push_str("''"),
            '%' => r.push_str("[%]"),
            '_' => r.push_str("[_]"),
            '[' => r.push_str("[[]"),
            _ => r.push(c),
        }
    }
    r
}

/// SQL for the 20 newest files whose name contains every word of `q`.
pub fn build_sql(q: &str) -> String {
    let mut wh = String::new();
    for w in q.split(' ').filter(|w| !w.is_empty()) {
        wh.push_str(&format!(" AND System.FileName LIKE '%{}%'", sql_escape_like(w)));
    }
    if wh.is_empty() {
        return String::new();
    }
    format!(
        "SELECT TOP 20 System.ItemPathDisplay, System.ItemNameDisplay, System.ItemType FROM SystemIndex WHERE SCOPE='file:'{wh} ORDER BY System.DateModified DESC"
    )
}

#[derive(Default)]
struct Index {
    init: Option<IDBInitialize>,
    cmds: Option<IDBCreateCommand>,
}

impl Drop for Index {
    fn drop(&mut self) {
        self.cmds = None;
        if let Some(i) = self.init.take() {
            unsafe {
                let _ = i.Uninitialize();
            }
        }
    }
}

#[repr(C)]
struct Col {
    status: u32,
    len: usize,
    val: [u16; 520],
}

#[repr(C)]
struct Row {
    c: [Col; 3],
}

impl Index {
    fn connect(&mut self) -> windows::core::Result<IDBCreateCommand> {
        if let Some(c) = &self.cmds {
            return Ok(c.clone());
        }
        unsafe {
            let di: IDataInitialize = CoCreateInstance(&MSDAINITIALIZE, None, CLSCTX_INPROC_SERVER)?;
            let conn = kinora_shell_core::util::wide("Provider=Search.CollatorDSO;Extended Properties='Application=Windows';");
            let mut ds: Option<windows::core::IUnknown> = None;
            di.GetDataSource(None, CLSCTX_INPROC_SERVER.0, PCWSTR(conn.as_ptr()), &IDBInitialize::IID, &mut ds)?;
            let init: IDBInitialize = ds.ok_or_else(windows::core::Error::empty)?.cast()?;
            init.Initialize()?;
            self.init = Some(init.clone());
            let cs: IDBCreateSession = init.cast()?;
            let sess = cs.CreateSession(None, &IDBCreateCommand::IID)?;
            let cmds: IDBCreateCommand = sess.cast()?;
            self.cmds = Some(cmds.clone());
            Ok(cmds)
        }
    }

    fn query(&mut self, sql: &str, cancelled: &dyn Fn() -> bool, out: &mut Vec<Hit>) -> windows::core::Result<()> {
        let cmds = self.connect()?;
        unsafe {
            let cmd: ICommandText = cmds.CreateCommand(None, &ICommandText::IID)?.cast()?;
            let sqlw = kinora_shell_core::util::wide(sql);
            cmd.SetCommandText(&DBGUID_DEFAULT, PCWSTR(sqlw.as_ptr()))?;
            let mut rs_unk: Option<windows::core::IUnknown> = None;
            cmd.Execute(None, &IRowset::IID, None, None, Some(&mut rs_unk))?;
            let rs: IRowset = rs_unk.ok_or_else(windows::core::Error::empty)?.cast()?;
            let acc: IAccessor = rs.cast()?;

            let mut b: [DBBINDING; 3] = Default::default();
            for (k, bind) in b.iter_mut().enumerate() {
                let base = std::mem::offset_of!(Row, c) + k * std::mem::size_of::<Col>();
                bind.iOrdinal = k + 1;
                bind.obStatus = base + std::mem::offset_of!(Col, status);
                bind.obLength = base + std::mem::offset_of!(Col, len);
                bind.obValue = base + std::mem::offset_of!(Col, val);
                bind.dwPart = (DBPART_VALUE.0 | DBPART_LENGTH.0 | DBPART_STATUS.0) as u32;
                bind.dwMemOwner = DBMEMOWNER_CLIENTOWNED.0 as u32;
                bind.eParamIO = DBPARAMIO_NOTPARAM.0 as u32;
                bind.cbMaxLen = std::mem::size_of::<[u16; 520]>();
                bind.wType = DBTYPE_WSTR.0 as u16;
            }
            let mut hacc = HACCESSOR::default();
            acc.CreateAccessor(DBACCESSOR_ROWDATA.0 as u32, 3, b.as_ptr(), std::mem::size_of::<Row>(), &mut hacc, None)?;
            let mut row: Box<Row> = Box::new(std::mem::zeroed());
            let mut rows = [0usize; 10];
            loop {
                if cancelled() {
                    break;
                }
                let mut got = 0usize;
                let mut prows = rows.as_mut_ptr();
                let hr = (Interface::vtable(&rs).GetNextRows)(Interface::as_raw(&rs), 0, 0, 10, &mut got, &mut prows);
                if hr.is_err() || got == 0 {
                    break;
                }
                for &h in &rows[..got] {
                    std::ptr::write_bytes(&mut *row as *mut Row, 0, 1);
                    if rs.GetData(h, hacc, &mut *row as *mut Row as *mut _).is_err() {
                        continue;
                    }
                    let s = |k: usize| -> String {
                        let c = &row.c[k];
                        if c.status != DBSTATUS_S_OK.0 as u32 && c.status != DBSTATUS_S_TRUNCATED.0 as u32 {
                            return String::new();
                        }
                        let n = (c.len / 2).min(519);
                        let end = c.val[..n].iter().position(|&x| x == 0).unwrap_or(n);
                        String::from_utf16_lossy(&c.val[..end])
                    };
                    let (path, mut name, ty) = (s(0), s(1), s(2).to_lowercase());
                    if path.is_empty() {
                        continue;
                    }
                    if name.is_empty() {
                        name = path.rsplit('\\').next().unwrap_or(&path).to_owned();
                    }
                    let folder = matches!(ty.as_str(), "directory" | "folder" | "file folder");
                    let parent = path.rfind('\\').map(|i| path[..i].to_owned()).unwrap_or_else(|| path.clone());
                    out.push(Hit {
                        kind: if folder { Kind::Folder } else { Kind::File },
                        title: name,
                        subtitle: parent,
                        icon_path: path.clone(),
                        target: path,
                        ..Hit::default()
                    });
                }
                let _ = rs.ReleaseRows(got, rows.as_ptr(), std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut());
            }
            let _ = acc.ReleaseAccessor(hacc, None);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql() {
        assert_eq!(build_sql("  "), "");
        let s = build_sql("my_file 50% o'k");
        assert!(s.contains("LIKE '%my[_]file%'"));
        assert!(s.contains("LIKE '%50[%]%'"));
        assert!(s.contains("LIKE '%o''k%'"));
        assert!(s.starts_with("SELECT TOP 20"));
    }
}
