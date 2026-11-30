//! The COM objects: class factory, the "Kinora" root command (`ECF_HASSUBCOMMANDS`), one sub
//! command per action, and their enumerator.
//!
//! Rules (this code runs inside Explorer):
//! * every COM method body runs in [`guard`]: a panic becomes `E_UNEXPECTED`, never an unwind
//!   through Explorer;
//! * `GetState` does no file I/O: shell attributes and paths from the item array only, settings
//!   from the cache in [`crate::config`];
//! * objects live on Explorer's STA thread (`ThreadingModel="STA"`), so shared state is
//!   `Rc` / `RefCell` and every borrow is a `try_borrow`.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use windows::core::{implement, Interface, Ref, Result, BOOL, GUID, HRESULT, IUnknown, PWSTR};
use windows::Win32::Foundation::{CLASS_E_NOAGGREGATION, E_FAIL, E_NOINTERFACE, E_NOTIMPL, E_POINTER, E_UNEXPECTED, S_FALSE, S_OK};
use windows::Win32::System::Com::{CoTaskMemAlloc, CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl, IServiceProvider};
use windows::Win32::System::Ole::{IObjectWithSite, IObjectWithSite_Impl};
use windows::Win32::System::SystemServices::{SFGAO_FOLDER, SFGAO_STREAM};
use windows::Win32::UI::Shell::{
    IEnumExplorerCommand, IEnumExplorerCommand_Impl, IExplorerCommand, IExplorerCommand_Impl, IFolderView, IShellItem, IShellItemArray, ECF_DEFAULT,
    ECF_HASSUBCOMMANDS, ECF_SEPARATORBEFORE, ECS_ENABLED, ECS_HIDDEN, SIGDN_FILESYSPATH,
};

use crate::actions::Action;
use crate::selection::{self, Kind, Selection, MENU_ORDER, SAMPLE};
use crate::{config, labels, launch};

/// Live COM objects (for `DllCanUnloadNow`).
pub static OBJECTS: AtomicIsize = AtomicIsize::new(0);
/// `IClassFactory::LockServer` count.
pub static LOCKS: AtomicIsize = AtomicIsize::new(0);

/// Counts one live object while it exists.
struct Counted;
impl Counted {
    fn new() -> Counted {
        OBJECTS.fetch_add(1, Ordering::SeqCst);
        Counted
    }
}
impl Drop for Counted {
    fn drop(&mut self) {
        OBJECTS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Run a COM method body; a panic turns into `E_UNEXPECTED`.
pub fn guard<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err(E_UNEXPECTED.into()))
}

/// A string for the caller to free with `CoTaskMemFree`.
fn co_string(s: &str) -> Result<PWSTR> {
    let w: Vec<u16> = s.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let p = CoTaskMemAlloc(w.len() * 2) as *mut u16;
        if p.is_null() {
            return Err(E_FAIL.into());
        }
        std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
        Ok(PWSTR(p))
    }
}

/// `"<kinora.exe>",0` — the app icon.
fn exe_icon() -> Result<PWSTR> {
    match crate::exe_path() {
        Some(p) => co_string(&format!("{},0", p.display())),
        None => Err(E_NOTIMPL.into()),
    }
}

/// Windows display language (primary + sub language id).
fn ui_lang() -> u16 {
    unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() }
}

// ---- reading the selection ----------------------------------------------------------------------

/// One item: file-system path (none for virtual items) and "is a real folder".
fn item_info(item: &IShellItem) -> (Option<String>, bool) {
    let path = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.ok().map(|p| unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const c_void));
        s
    });
    let attrs = unsafe { item.GetAttributes(SFGAO_FOLDER | SFGAO_STREAM) }.unwrap_or_default();
    // zip files are SFGAO_FOLDER | SFGAO_STREAM: files for us
    let folder = attrs.contains(SFGAO_FOLDER) && !attrs.contains(SFGAO_STREAM);
    (path.filter(|p| !p.is_empty()), folder)
}

/// State shared by the root command and its sub commands.
struct Shared {
    /// Registered for `Directory\Background`.
    background: bool,
    site: RefCell<Option<IUnknown>>,
    /// Last selection read (array pointer, count, when, result): sub commands ask right after
    /// the root, for the same array.
    cache: RefCell<Option<(usize, usize, Instant, Selection)>>,
}

const CACHE_AGE: Duration = Duration::from_secs(2);

impl Shared {
    /// The folder of the window the site belongs to (folder background: Explorer may pass no
    /// item array).
    fn site_folder(&self) -> Option<IShellItem> {
        let site = self.site.try_borrow().ok()?.clone()?;
        let sp: IServiceProvider = site.cast().ok()?;
        // SID_SFolderView == IID_IFolderView
        let fv: IFolderView = unsafe { sp.QueryService(&IFolderView::IID) }.ok()?;
        unsafe { fv.GetFolder::<IShellItem>() }.ok()
    }

    fn items_count(arr: Option<&IShellItemArray>) -> usize {
        arr.and_then(|a| unsafe { a.GetCount() }.ok()).unwrap_or(0) as usize
    }

    /// Kinds of (up to [`SAMPLE`]) selected items.
    fn selection(&self, arr: Option<&IShellItemArray>) -> Selection {
        let key = arr.map(|a| a.as_raw() as usize).unwrap_or(0);
        let count = Self::items_count(arr);
        if let Ok(c) = self.cache.try_borrow() {
            if let Some((k, n, t, s)) = c.as_ref() {
                if *k == key && *n == count && t.elapsed() < CACHE_AGE {
                    return s.clone();
                }
            }
        }
        let sel = self.read_selection(arr, count);
        if let Ok(mut c) = self.cache.try_borrow_mut() {
            *c = Some((key, count, Instant::now(), sel.clone()));
        }
        sel
    }

    fn read_selection(&self, arr: Option<&IShellItemArray>, count: usize) -> Selection {
        // `None` = an item without a file-system path
        let mut infos: Vec<Option<Kind>> = Vec::new();
        let kind = |item: &IShellItem| match item_info(item) {
            (Some(p), folder) => Some(selection::kind_of(&p, folder, self.background)),
            (None, _) => None,
        };
        let total = match arr {
            Some(a) if count > 0 => {
                for i in 0..count.min(SAMPLE) {
                    infos.push(unsafe { a.GetItemAt(i as u32) }.ok().and_then(|item| kind(&item)));
                }
                count
            }
            _ => match self.site_folder() {
                Some(f) => {
                    infos.push(kind(&f));
                    1
                }
                None => 0,
            },
        };
        let mut s = Selection::new(infos.iter().flatten().copied(), total);
        s.virtual_item = infos.iter().any(Option::is_none);
        s
    }

    /// Every selected path (for `Invoke`).
    fn paths(&self, arr: Option<&IShellItemArray>) -> Vec<String> {
        let count = Self::items_count(arr);
        let mut out = Vec::with_capacity(count.min(4096));
        match arr {
            Some(a) if count > 0 => {
                for i in 0..count {
                    if let Ok(item) = unsafe { a.GetItemAt(i as u32) } {
                        if let (Some(p), _) = item_info(&item) {
                            out.push(p);
                        }
                    }
                }
            }
            _ => {
                if let Some(f) = self.site_folder() {
                    if let (Some(p), _) = item_info(&f) {
                        out.push(p);
                    }
                }
            }
        }
        out
    }

    /// The actions to show for this selection (empty = hide the "Kinora" item).
    fn visible(&self, arr: Option<&IShellItemArray>) -> Vec<Action> {
        let cfg = config::current();
        if !cfg.show() {
            return Vec::new();
        }
        let sel = self.selection(arr);
        selection::visible(&sel, &|a| cfg.enabled(a))
    }

    fn recent_selection(&self) -> Option<Selection> {
        let c = self.cache.try_borrow().ok()?;
        c.as_ref().filter(|(_, _, t, _)| t.elapsed() < CACHE_AGE).map(|(_, _, _, s)| s.clone())
    }
}

fn set_site(cell: &RefCell<Option<IUnknown>>, site: Ref<IUnknown>) -> Result<()> {
    let mut s = cell.try_borrow_mut().map_err(|_| windows::core::Error::from(E_UNEXPECTED))?;
    *s = site.cloned();
    Ok(())
}

fn get_site(cell: &RefCell<Option<IUnknown>>, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
    if ppv.is_null() || riid.is_null() {
        return Err(E_POINTER.into());
    }
    unsafe { *ppv = std::ptr::null_mut() };
    let s = cell.try_borrow().map_err(|_| windows::core::Error::from(E_UNEXPECTED))?;
    match s.as_ref() {
        Some(site) => unsafe { site.query(riid, ppv).ok() },
        None => Err(E_FAIL.into()),
    }
}

// ---- class factory --------------------------------------------------------------------------------

/// Creates [`Root`] commands.
#[implement(IClassFactory)]
pub struct Factory {
    background: bool,
    _c: Counted,
}

impl Factory {
    /// Factory for the items (`false`) or the folder-background (`true`) CLSID.
    pub fn new(background: bool) -> Factory {
        Factory { background, _c: Counted::new() }
    }
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        guard(|| {
            if ppv.is_null() || riid.is_null() {
                return Err(E_POINTER.into());
            }
            unsafe { *ppv = std::ptr::null_mut() };
            if !outer.is_null() {
                return Err(CLASS_E_NOAGGREGATION.into());
            }
            let root: IExplorerCommand = Root::new(self.background).into();
            unsafe { root.query(riid, ppv).ok() }
        })
    }

    fn LockServer(&self, lock: BOOL) -> Result<()> {
        if lock.as_bool() {
            LOCKS.fetch_add(1, Ordering::SeqCst);
        } else {
            LOCKS.fetch_sub(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

// ---- root command ---------------------------------------------------------------------------------

/// The "Kinora" item with the actions as sub commands.
#[implement(IExplorerCommand, IObjectWithSite)]
pub struct Root {
    shared: Rc<Shared>,
    _c: Counted,
}

impl Root {
    fn new(background: bool) -> Root {
        Root { shared: Rc::new(Shared { background, site: RefCell::new(None), cache: RefCell::new(None) }), _c: Counted::new() }
    }
}

impl IExplorerCommand_Impl for Root_Impl {
    fn GetTitle(&self, _arr: Ref<IShellItemArray>) -> Result<PWSTR> {
        guard(|| co_string(labels::ROOT))
    }
    fn GetIcon(&self, _arr: Ref<IShellItemArray>) -> Result<PWSTR> {
        guard(exe_icon)
    }
    fn GetToolTip(&self, _arr: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(GUID::from_u128(if self.shared.background { crate::ids::CLSID_BACKGROUND } else { crate::ids::CLSID_ITEMS }))
    }
    fn GetState(&self, arr: Ref<IShellItemArray>, _slow: BOOL) -> Result<u32> {
        guard(|| Ok(if self.shared.visible(arr.as_ref()).is_empty() { ECS_HIDDEN.0 as u32 } else { ECS_ENABLED.0 as u32 }))
    }
    fn Invoke(&self, _arr: Ref<IShellItemArray>, _ctx: Ref<IBindCtx>) -> Result<()> {
        Ok(())
    }
    fn GetFlags(&self) -> Result<u32> {
        Ok(ECF_HASSUBCOMMANDS.0 as u32)
    }
    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        guard(|| {
            let cfg = config::current();
            let sel = self.shared.recent_selection();
            let shown: Vec<Action> = match &sel {
                Some(s) => selection::visible(s, &|a| cfg.enabled(a)),
                None => MENU_ORDER.into_iter().filter(|a| cfg.enabled(*a)).collect(),
            };
            let first = shown.first().copied();
            let items: Vec<IExplorerCommand> = shown.into_iter().map(|a| Sub::new(a, Some(a) != first, self.shared.clone()).into()).collect();
            Ok(EnumCommands::new(Rc::new(items), 0).into())
        })
    }
}

impl IObjectWithSite_Impl for Root_Impl {
    fn SetSite(&self, site: Ref<IUnknown>) -> Result<()> {
        guard(|| set_site(&self.shared.site, site))
    }
    fn GetSite(&self, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        guard(|| get_site(&self.shared.site, riid, ppv))
    }
}

// ---- sub commands --------------------------------------------------------------------------------

/// One action.
#[implement(IExplorerCommand, IObjectWithSite)]
pub struct Sub {
    action: Action,
    /// Not the first item shown: "Copy path" gets a separator before it.
    not_first: bool,
    shared: Rc<Shared>,
    site: RefCell<Option<IUnknown>>,
    _c: Counted,
}

impl Sub {
    fn new(action: Action, not_first: bool, shared: Rc<Shared>) -> Sub {
        Sub { action, not_first, shared, site: RefCell::new(None), _c: Counted::new() }
    }

    /// Use the site Explorer gave this sub command, else the root's.
    fn adopt_site(&self) {
        if let (Ok(mine), Ok(mut shared)) = (self.site.try_borrow(), self.shared.site.try_borrow_mut()) {
            if shared.is_none() {
                shared.clone_from(&mine);
            }
        }
    }
}

impl IExplorerCommand_Impl for Sub_Impl {
    fn GetTitle(&self, _arr: Ref<IShellItemArray>) -> Result<PWSTR> {
        guard(|| co_string(labels::label(self.action, config::current().lang(ui_lang()))))
    }
    fn GetIcon(&self, _arr: Ref<IShellItemArray>) -> Result<PWSTR> {
        guard(|| if self.action == Action::OpenKinora { exe_icon() } else { Err(E_NOTIMPL.into()) })
    }
    fn GetToolTip(&self, _arr: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
    fn GetCanonicalName(&self) -> Result<GUID> {
        Err(E_NOTIMPL.into())
    }
    fn GetState(&self, arr: Ref<IShellItemArray>, _slow: BOOL) -> Result<u32> {
        guard(|| {
            self.adopt_site();
            Ok(if self.shared.visible(arr.as_ref()).contains(&self.action) { ECS_ENABLED.0 as u32 } else { ECS_HIDDEN.0 as u32 })
        })
    }
    fn Invoke(&self, arr: Ref<IShellItemArray>, _ctx: Ref<IBindCtx>) -> Result<()> {
        guard(|| {
            self.adopt_site();
            let Some(exe) = crate::exe_path() else { return Err(E_FAIL.into()) };
            let paths = self.shared.paths(arr.as_ref());
            let cmd = launch::command(&exe, self.action.id(), &paths).map_err(|_| windows::core::Error::from(E_FAIL))?;
            launch::spawn(&exe, &cmd)
        })
    }
    fn GetFlags(&self) -> Result<u32> {
        Ok(if self.action == Action::CopyPath && self.not_first { ECF_SEPARATORBEFORE.0 as u32 } else { ECF_DEFAULT.0 as u32 })
    }
    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        Err(E_NOTIMPL.into())
    }
}

impl IObjectWithSite_Impl for Sub_Impl {
    fn SetSite(&self, site: Ref<IUnknown>) -> Result<()> {
        guard(|| set_site(&self.site, site))
    }
    fn GetSite(&self, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        guard(|| get_site(&self.site, riid, ppv))
    }
}

// ---- enumerator ----------------------------------------------------------------------------------

/// `IEnumExplorerCommand` over a fixed list.
#[implement(IEnumExplorerCommand)]
pub struct EnumCommands {
    items: Rc<Vec<IExplorerCommand>>,
    pos: Cell<usize>,
    _c: Counted,
}

impl EnumCommands {
    fn new(items: Rc<Vec<IExplorerCommand>>, pos: usize) -> EnumCommands {
        EnumCommands { items, pos: Cell::new(pos), _c: Counted::new() }
    }
}

impl IEnumExplorerCommand_Impl for EnumCommands_Impl {
    fn Next(&self, celt: u32, out: *mut Option<IExplorerCommand>, fetched: *mut u32) -> HRESULT {
        let r = catch_unwind(AssertUnwindSafe(|| {
            if out.is_null() {
                return E_POINTER;
            }
            let mut n = 0u32;
            while n < celt {
                let i = self.pos.get();
                let Some(cmd) = self.items.get(i) else { break };
                unsafe { out.add(n as usize).write(Some(cmd.clone())) };
                self.pos.set(i + 1);
                n += 1;
            }
            if !fetched.is_null() {
                unsafe { *fetched = n };
            }
            if n == celt {
                S_OK
            } else {
                S_FALSE
            }
        }));
        r.unwrap_or(E_UNEXPECTED)
    }
    fn Skip(&self, celt: u32) -> Result<()> {
        let end = (self.pos.get() + celt as usize).min(self.items.len());
        self.pos.set(end);
        Ok(())
    }
    fn Reset(&self) -> Result<()> {
        self.pos.set(0);
        Ok(())
    }
    fn Clone(&self) -> Result<IEnumExplorerCommand> {
        guard(|| Ok(EnumCommands::new(self.items.clone(), self.pos.get()).into()))
    }
}

/// `DllGetClassObject` body.
///
/// # Safety
/// COM contract: valid pointers or null.
pub unsafe fn get_class_object(clsid: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    if ppv.is_null() || clsid.is_null() || riid.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = std::ptr::null_mut() };
    let c = unsafe { *clsid };
    let background = if c == GUID::from_u128(crate::ids::CLSID_ITEMS) {
        false
    } else if c == GUID::from_u128(crate::ids::CLSID_BACKGROUND) {
        true
    } else {
        return windows::Win32::Foundation::CLASS_E_CLASSNOTAVAILABLE;
    };
    let f: IClassFactory = Factory::new(background).into();
    let hr = unsafe { f.query(riid, ppv) };
    if hr.is_err() && unsafe { (*ppv).is_null() } {
        return if hr == E_NOINTERFACE { E_NOINTERFACE } else { hr };
    }
    hr
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_factory_and_enumeration() {
        unsafe {
            let mut p: *mut c_void = std::ptr::null_mut();
            let bogus = GUID::from_u128(0x1234);
            assert_eq!(get_class_object(&bogus, &IClassFactory::IID, &mut p), windows::Win32::Foundation::CLASS_E_CLASSNOTAVAILABLE);
            assert!(p.is_null());
            let clsid = GUID::from_u128(crate::ids::CLSID_ITEMS);
            assert_eq!(get_class_object(&clsid, &IClassFactory::IID, &mut p), S_OK);
            let f = IClassFactory::from_raw(p);
            let cmd: IExplorerCommand = f.CreateInstance(None).unwrap();
            assert_eq!(cmd.GetFlags().unwrap(), ECF_HASSUBCOMMANDS.0 as u32);
            let t = cmd.GetTitle(None).unwrap();
            assert_eq!(t.to_string().unwrap(), "Kinora");
            CoTaskMemFree(Some(t.0 as *const c_void));
            // no item array and no site: nothing selected → hidden, never a crash
            assert_eq!(cmd.GetState(None, false).unwrap(), ECS_HIDDEN.0 as u32);
            // (how many depends on the user's settings: only the mechanics are checked)
            let e = cmd.EnumSubCommands().unwrap();
            let mut got = [None, None, None];
            let mut n = 0u32;
            let hr = e.Next(&mut got, Some(&mut n));
            assert!(hr == S_OK && n == 3 || hr == S_FALSE && n < 3);
            let mut total = n as usize;
            let mut one = [None];
            while e.Next(&mut one, None) == S_OK {
                total += 1;
            }
            assert!(total <= MENU_ORDER.len());
            e.Reset().unwrap();
            let e2 = e.Clone().unwrap();
            let mut again = 0;
            while e2.Next(&mut one, None) == S_OK {
                again += 1;
            }
            assert_eq!(again, total);
            // sub commands hide without a selection; site in and out
            if let Some(sub) = got[0].take() {
                assert_eq!(sub.GetState(None, false).unwrap(), ECS_HIDDEN.0 as u32);
                assert_eq!(sub.GetCanonicalName().unwrap_err().code(), E_NOTIMPL);
                let site = sub.cast::<IObjectWithSite>().unwrap();
                site.SetSite(None).unwrap();
            }
        }
    }
}
