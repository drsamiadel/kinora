//! Registry layout of the classic "Kinora" cascading menu, generated as data ([`layout`]) and
//! written through a [`Store`] (the real `HKCU\Software\Classes` in [`WinReg`], an in-memory map
//! in [`MemReg`] for tests).
//!
//! ```text
//! HKCU\Software\Classes
//!   *\shell\Kinora                                  files that are neither PDFs, images nor archives
//!       MUIVerb=Kinora  Icon=<exe>,0  MultiSelectModel=Player
//!       AppliesTo=NOT System.FileExtension:=".pdf" AND NOT …(image and archive extensions)
//!       ExtendedSubCommandsKey=Kinora.ExplorerMenu\File
//!   SystemFileAssociations\.pdf\shell\Kinora        → Kinora.ExplorerMenu\Pdf
//!   SystemFileAssociations\.png|.jpg|…\shell\Kinora → Kinora.ExplorerMenu\Image
//!   SystemFileAssociations\.zip|.7z|…\shell\Kinora  → Kinora.ExplorerMenu\Archive
//!   Directory\shell\Kinora                          → Kinora.ExplorerMenu\Folder
//!   Directory\Background\shell\Kinora               → Kinora.ExplorerMenu\Background  (uses %V)
//!   Drive\shell\Kinora                              → Kinora.ExplorerMenu\Drive
//!   Kinora.ExplorerMenu                             (Signature=<hash of the layout>)
//!     <Context>\shell\<NN><action>                  MUIVerb=<translated label>, MultiSelectModel
//!       command (default) = "<exe>" --explorer <action> "%1"
//! ```
//!
//! Every file type gets exactly one "Kinora" item: PDFs, images and archives are excluded from the
//! `*` entry with `AppliesTo`, so their own entries (with their actions) are the only ones.

use std::collections::BTreeMap;

use crate::actions::{Action, Multi};

/// Image extensions that get the image actions.
pub const IMAGE_EXTS: [&str; 11] = ["png", "jpg", "jpeg", "jfif", "bmp", "gif", "webp", "tif", "tiff", "heic", "avif"];
/// Archive extensions that get the archive actions (shared with the Windows 11 menu).
pub use crate::selection::ARCHIVE_EXTS;

/// Root of the submenus (relative to `HKCU\Software\Classes`); also holds the layout signature.
pub const MENU_ROOT: &str = "Kinora.ExplorerMenu";
/// Name of the cascading verb key.
pub const VERB: &str = "Kinora";
/// Value on [`MENU_ROOT`] holding the signature of the installed layout.
pub const SIGNATURE: &str = "Signature";
/// `CommandFlags` bit: separator before the item (`ECF_SEPARATORBEFORE`).
pub const ECF_SEPARATORBEFORE: u32 = 0x20;

/// Where a "Kinora" item is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Context {
    /// Any file except PDFs, images and archives.
    File,
    /// `.pdf` files.
    Pdf,
    /// Image files ([`IMAGE_EXTS`]).
    Image,
    /// Archives ([`ARCHIVE_EXTS`]).
    Archive,
    /// Folders.
    Folder,
    /// Empty space inside a folder window.
    Background,
    /// Drive roots.
    Drive,
}

/// Every context.
pub const CONTEXTS: [Context; 7] = [Context::File, Context::Pdf, Context::Image, Context::Archive, Context::Folder, Context::Background, Context::Drive];

impl Context {
    /// Submenu key name under [`MENU_ROOT`].
    pub fn name(self) -> &'static str {
        match self {
            Context::File => "File",
            Context::Pdf => "Pdf",
            Context::Image => "Image",
            Context::Archive => "Archive",
            Context::Folder => "Folder",
            Context::Background => "Background",
            Context::Drive => "Drive",
        }
    }

    /// English description for the tool view.
    pub fn label(self) -> &'static str {
        match self {
            Context::File => "Files",
            Context::Pdf => "PDF files",
            Context::Image => "Images",
            Context::Archive => "Archives",
            Context::Folder => "Folders",
            Context::Background => "Folder background",
            Context::Drive => "Drives",
        }
    }

    /// Parent keys of the cascading verb (relative to `HKCU\Software\Classes`).
    pub fn verb_parents(self) -> Vec<String> {
        match self {
            Context::File => vec![r"*\shell".into()],
            Context::Pdf => vec![r"SystemFileAssociations\.pdf\shell".into()],
            Context::Image => IMAGE_EXTS.iter().map(|e| format!(r"SystemFileAssociations\.{e}\shell")).collect(),
            Context::Archive => ARCHIVE_EXTS.iter().map(|e| format!(r"SystemFileAssociations\.{e}\shell")).collect(),
            Context::Folder => vec![r"Directory\shell".into()],
            Context::Background => vec![r"Directory\Background\shell".into()],
            Context::Drive => vec![r"Drive\shell".into()],
        }
    }

    /// Placeholder for the clicked item: `%V` for a folder background (there is no `%1`),
    /// `%1` (full long path) everywhere else.
    pub fn placeholder(self) -> &'static str {
        match self {
            Context::Background => "%V",
            _ => "%1",
        }
    }

    /// Actions offered here, in menu order.
    pub fn actions(self) -> &'static [Action] {
        use Action::*;
        match self {
            Context::File => &[Rename, SendPhone, AddZip, Add7z, Compress, CopyPath, OpenKinora],
            Context::Pdf => &[OpenPdf, MergePdf, Rename, SendPhone, AddZip, Add7z, Compress, CopyPath, OpenKinora],
            Context::Image => &[Images, Ocr, Rename, SendPhone, AddZip, Add7z, Compress, CopyPath, OpenKinora],
            Context::Archive => &[OpenArchive, ExtractHere, ExtractTo, Rename, SendPhone, AddZip, Add7z, Compress, CopyPath, OpenKinora],
            Context::Folder => &[CleanDev, DiskMap, Rename, AddZip, Add7z, Compress, CopyPath, OpenKinora],
            Context::Background => &[CleanDev, DiskMap, CopyPath, OpenKinora],
            Context::Drive => &[DiskMap, CopyPath, OpenKinora],
        }
    }

    /// `AppliesTo` filter (only the `*` entry needs one).
    pub fn applies_to(self) -> Option<String> {
        (self == Context::File).then(|| {
            std::iter::once("pdf")
                .chain(IMAGE_EXTS)
                .chain(ARCHIVE_EXTS)
                .map(|e| format!("NOT System.FileExtension:=\".{e}\""))
                .collect::<Vec<_>>()
                .join(" AND ")
        })
    }
}

/// Contexts where an action shows (for the tool view).
pub fn contexts_of(a: Action) -> Vec<Context> {
    CONTEXTS.into_iter().filter(|c| c.actions().contains(&a)).collect()
}

/// A registry value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Val {
    /// `REG_SZ`.
    Sz(String),
    /// `REG_DWORD`.
    Dword(u32),
}

/// One key with its values (`""` = default value).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeySpec {
    /// Path relative to `HKCU\Software\Classes`.
    pub path: String,
    /// Values.
    pub values: Vec<(String, Val)>,
}

impl KeySpec {
    pub(crate) fn new(path: impl Into<String>) -> KeySpec {
        KeySpec { path: path.into(), values: Vec::new() }
    }
    pub(crate) fn sz(mut self, name: &str, v: impl Into<String>) -> KeySpec {
        self.values.push((name.into(), Val::Sz(v.into())));
        self
    }
    fn dword(mut self, name: &str, v: u32) -> KeySpec {
        self.values.push((name.into(), Val::Dword(v)));
        self
    }
    /// A value by name.
    pub fn get(&self, name: &str) -> Option<&Val> {
        self.values.iter().find(|(n, _)| n == name).map(|(_, v)| v)
    }
}

/// Command line of a submenu item.
pub fn command(exe: &str, a: Action, ctx: Context) -> String {
    format!("\"{exe}\" --explorer {} \"{}\"", a.id(), ctx.placeholder())
}

/// The complete layout for `exe` with the actions for which `enabled` is true; labels through
/// `tr`. A context whose actions are all off gets no entry. Ends with the [`MENU_ROOT`] key
/// carrying the signature of everything before it.
pub fn layout(exe: &str, enabled: &dyn Fn(Action) -> bool, tr: &dyn Fn(&str) -> String) -> Vec<KeySpec> {
    layout_where(exe, enabled, tr, &|_| true)
}

/// Contexts the Windows 11 menu entry ([`crate::modern`]) covers: their classic entries are left
/// out while it is active (Explorer would list both under "Show more options"). Drives are not
/// covered (the package schema has no drive item type).
pub fn covered_by_modern(c: Context) -> bool {
    !matches!(c, Context::Drive)
}

/// [`layout`] for the contexts where `ctx_on` is true only.
pub fn layout_where(exe: &str, enabled: &dyn Fn(Action) -> bool, tr: &dyn Fn(&str) -> String, ctx_on: &dyn Fn(Context) -> bool) -> Vec<KeySpec> {
    let mut out = Vec::new();
    for ctx in CONTEXTS.into_iter().filter(|c| ctx_on(*c)) {
        let acts: Vec<Action> = ctx.actions().iter().copied().filter(|a| enabled(*a)).collect();
        // "Open Kinora" / "Copy path" alone are not worth a menu everywhere: need a real action,
        // except on drives and folder backgrounds where those are the useful ones anyway.
        if acts.iter().all(|a| matches!(a, Action::OpenKinora | Action::CopyPath)) && !matches!(ctx, Context::Drive | Context::Background) {
            continue;
        }
        if acts.is_empty() {
            continue;
        }
        let sub = format!(r"{MENU_ROOT}\{}", ctx.name());
        for parent in ctx.verb_parents() {
            let mut k = KeySpec::new(format!(r"{parent}\{VERB}"))
                .sz("MUIVerb", "Kinora")
                .sz("Icon", format!("{exe},0"))
                .sz("ExtendedSubCommandsKey", sub.clone())
                // Explorer only shows a cascading verb when `SubCommands` exists (empty = take the
                // submenu from ExtendedSubCommandsKey). Without it the whole Kinora item is hidden.
                .sz("SubCommands", "")
                .sz("MultiSelectModel", Multi::Player.as_str());
            if let Some(f) = ctx.applies_to() {
                k = k.sz("AppliesTo", f);
            }
            out.push(k);
        }
        for (i, a) in acts.iter().enumerate() {
            let verb = format!(r"{sub}\shell\{:02}{}", i + 1, a.id());
            let mut k = KeySpec::new(verb.clone()).sz("MUIVerb", tr(a.label())).sz("MultiSelectModel", a.multi().as_str());
            if *a == Action::OpenKinora {
                k = k.sz("Icon", format!("{exe},0"));
            }
            if *a == Action::CopyPath && i > 0 {
                k = k.dword("CommandFlags", ECF_SEPARATORBEFORE);
            }
            out.push(k);
            out.push(KeySpec::new(format!(r"{verb}\command")).sz("", command(exe, *a, ctx)));
        }
    }
    let sig = signature(&out);
    out.push(KeySpec::new(MENU_ROOT).sz(SIGNATURE, sig));
    out
}

/// Stable hash of a layout (FNV-1a over paths and values), hex.
pub fn signature(keys: &[KeySpec]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |s: &str| {
        for b in s.bytes().chain(std::iter::once(0)) {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    for k in keys {
        feed(&k.path);
        for (n, v) in &k.values {
            feed(n);
            match v {
                Val::Sz(s) => feed(s),
                Val::Dword(d) => feed(&d.to_string()),
            }
        }
    }
    format!("{h:016x}")
}

/// Every key Kinora may own (deleted on uninstall), whatever was enabled.
pub fn owned_keys() -> Vec<String> {
    let mut v: Vec<String> = CONTEXTS.iter().flat_map(|c| c.verb_parents()).map(|p| format!(r"{p}\{VERB}")).collect();
    v.push(MENU_ROOT.into());
    v
}

/// Parents we may have created (`SystemFileAssociations\.ext\shell` and `.ext`): removed again
/// when empty, deepest first. Never `*`, `Directory` or `Drive` themselves.
pub fn created_parents() -> Vec<String> {
    let mut v = Vec::new();
    for e in std::iter::once("pdf").chain(IMAGE_EXTS).chain(ARCHIVE_EXTS) {
        v.push(format!(r"SystemFileAssociations\.{e}\shell"));
        v.push(format!(r"SystemFileAssociations\.{e}"));
    }
    v
}

// ---- stores --------------------------------------------------------------------------------------

/// Registry access below a fixed base key (`HKCU\Software\Classes` in production).
pub trait Store {
    /// Create the key (and parents) and set a value.
    fn set(&mut self, path: &str, name: &str, v: &Val) -> Result<(), String>;
    /// Read a value.
    fn get(&self, path: &str, name: &str) -> Option<Val>;
    /// Does the key exist?
    fn exists(&self, path: &str) -> bool;
    /// Delete the key and everything below it (no error when missing).
    fn delete_tree(&mut self, path: &str) -> Result<(), String>;
    /// Delete the key only if it has no subkeys and no values.
    fn delete_if_empty(&mut self, path: &str);
    /// Delete one value (no error when the key or value is missing).
    fn delete_value(&mut self, path: &str, name: &str) -> Result<(), String>;
}

/// In-memory registry: key path (case-insensitive) → values.
#[derive(Default, Debug, Clone)]
pub struct MemReg {
    /// Lowercased path → (original path, values).
    pub keys: BTreeMap<String, (String, BTreeMap<String, Val>)>,
}

impl MemReg {
    fn norm(p: &str) -> String {
        p.trim_matches('\\').to_lowercase()
    }
    fn ensure(&mut self, path: &str) {
        let mut cur = String::new();
        for part in path.trim_matches('\\').split('\\') {
            if !cur.is_empty() {
                cur.push('\\');
            }
            cur.push_str(part);
            self.keys.entry(Self::norm(&cur)).or_insert_with(|| (cur.clone(), BTreeMap::new()));
        }
    }
    /// Pre-existing key (to check we never delete other software's keys).
    pub fn add_key(&mut self, path: &str) {
        self.ensure(path);
    }
    /// Values of a key.
    pub fn values(&self, path: &str) -> Option<&BTreeMap<String, Val>> {
        self.keys.get(&Self::norm(path)).map(|(_, v)| v)
    }
}

impl Store for MemReg {
    fn set(&mut self, path: &str, name: &str, v: &Val) -> Result<(), String> {
        self.ensure(path);
        self.keys.get_mut(&Self::norm(path)).expect("ensured").1.insert(name.to_owned(), v.clone());
        Ok(())
    }
    fn get(&self, path: &str, name: &str) -> Option<Val> {
        self.values(path)?.get(name).cloned()
    }
    fn exists(&self, path: &str) -> bool {
        self.keys.contains_key(&Self::norm(path))
    }
    fn delete_tree(&mut self, path: &str) -> Result<(), String> {
        let n = Self::norm(path);
        let pre = format!("{n}\\");
        self.keys.retain(|k, _| *k != n && !k.starts_with(&pre));
        Ok(())
    }
    fn delete_if_empty(&mut self, path: &str) {
        let n = Self::norm(path);
        let pre = format!("{n}\\");
        let has_sub = self.keys.keys().any(|k| k.starts_with(&pre));
        if !has_sub && self.values(path).is_some_and(|v| v.is_empty()) {
            self.keys.remove(&n);
        }
    }
    fn delete_value(&mut self, path: &str, name: &str) -> Result<(), String> {
        if let Some((_, v)) = self.keys.get_mut(&Self::norm(path)) {
            v.remove(name);
        }
        Ok(())
    }
}

/// Write `keys` after removing every owned key (so turned-off actions disappear).
pub fn install(store: &mut dyn Store, keys: &[KeySpec]) -> Result<(), String> {
    uninstall(store)?;
    for k in keys {
        for (n, v) in &k.values {
            store.set(&k.path, n, v).map_err(|e| format!("{}: {e}", k.path))?;
        }
    }
    Ok(())
}

/// Remove every owned key and the empty parents we created.
pub fn uninstall(store: &mut dyn Store) -> Result<(), String> {
    let mut err = None;
    for k in owned_keys() {
        if store.exists(&k) {
            if let Err(e) = store.delete_tree(&k) {
                err.get_or_insert(format!("{k}: {e}"));
            }
        }
    }
    for p in created_parents() {
        store.delete_if_empty(&p);
    }
    err.map_or(Ok(()), Err)
}

/// Signature of the installed layout (`None` = not installed).
pub fn installed_signature(store: &dyn Store) -> Option<String> {
    match store.get(MENU_ROOT, SIGNATURE)? {
        Val::Sz(s) => Some(s),
        Val::Dword(_) => None,
    }
}

/// Install unless the same layout is already there. `Ok(true)` = written.
pub fn sync(store: &mut dyn Store, keys: &[KeySpec]) -> Result<bool, String> {
    let want = keys.last().and_then(|k| k.get(SIGNATURE)).cloned();
    let have = installed_signature(store).map(Val::Sz);
    // Also rewrite when a top-level key was removed by hand / another tool.
    let complete = keys.iter().filter(|k| k.path.ends_with(&format!(r"\{VERB}"))).all(|k| store.exists(&k.path));
    if want.is_some() && want == have && complete {
        return Ok(false);
    }
    install(store, keys)?;
    Ok(true)
}

// ---- real registry ------------------------------------------------------------------------------

/// `HKEY_CURRENT_USER\<base>` (`Software\Classes` for the menu, `Software\KinoraTest` in the
/// integration test).
pub struct WinReg {
    base: String,
}

/// The per-user classes key (no administrator rights needed).
pub const CLASSES: &str = r"Software\Classes";

impl WinReg {
    /// Store rooted at `HKCU\<base>`.
    pub fn new(base: &str) -> WinReg {
        WinReg { base: base.trim_matches('\\').to_owned() }
    }
    /// `HKCU\Software\Classes`.
    pub fn classes() -> WinReg {
        WinReg::new(CLASSES)
    }
    fn full(&self, path: &str) -> String {
        let path = path.trim_matches('\\');
        if self.base.is_empty() {
            path.to_owned()
        } else {
            format!(r"{}\{path}", self.base)
        }
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use kinora_shell_core::util::wide;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
    use windows::Win32::System::Registry::*;

    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    fn err(r: WIN32_ERROR) -> String {
        format!("error {}", r.0)
    }

    fn open(path: &str, sam: REG_SAM_FLAGS) -> Option<Key> {
        let p = wide(path);
        let mut h = HKEY::default();
        let r = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(p.as_ptr()), Some(0), sam, &mut h) };
        (r == ERROR_SUCCESS).then_some(Key(h))
    }

    const DELETE_ACCESS: REG_SAM_FLAGS = REG_SAM_FLAGS(0x0001_0000);

    impl Store for WinReg {
        fn set(&mut self, path: &str, name: &str, v: &Val) -> Result<(), String> {
            let p = wide(&self.full(path));
            let mut h = HKEY::default();
            let r = unsafe { RegCreateKeyExW(HKEY_CURRENT_USER, PCWSTR(p.as_ptr()), Some(0), PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut h, None) };
            if r != ERROR_SUCCESS {
                return Err(err(r));
            }
            let k = Key(h);
            let n = wide(name);
            let (ty, data): (REG_VALUE_TYPE, Vec<u8>) = match v {
                Val::Sz(s) => (REG_SZ, s.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect()),
                Val::Dword(d) => (REG_DWORD, d.to_le_bytes().to_vec()),
            };
            let r = unsafe { RegSetValueExW(k.0, PCWSTR(n.as_ptr()), Some(0), ty, Some(&data)) };
            if r == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(err(r))
            }
        }

        fn get(&self, path: &str, name: &str) -> Option<Val> {
            let k = open(&self.full(path), KEY_QUERY_VALUE)?;
            let n = wide(name);
            let mut ty = REG_VALUE_TYPE(0);
            let mut size = 0u32;
            if unsafe { RegQueryValueExW(k.0, PCWSTR(n.as_ptr()), None, Some(&mut ty), None, Some(&mut size)) } != ERROR_SUCCESS {
                return None;
            }
            let mut data = vec![0u8; size as usize];
            if unsafe { RegQueryValueExW(k.0, PCWSTR(n.as_ptr()), None, Some(&mut ty), Some(data.as_mut_ptr()), Some(&mut size)) } != ERROR_SUCCESS {
                return None;
            }
            data.truncate(size as usize);
            match ty {
                REG_SZ | REG_EXPAND_SZ => {
                    let w: Vec<u16> = data.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
                    let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
                    Some(Val::Sz(String::from_utf16_lossy(&w[..end])))
                }
                REG_DWORD if data.len() >= 4 => Some(Val::Dword(u32::from_le_bytes([data[0], data[1], data[2], data[3]]))),
                _ => None,
            }
        }

        fn exists(&self, path: &str) -> bool {
            open(&self.full(path), KEY_QUERY_VALUE).is_some()
        }

        fn delete_tree(&mut self, path: &str) -> Result<(), String> {
            let full = self.full(path);
            let Some((parent, child)) = full.rsplit_once('\\') else { return Err("refusing a top-level key".into()) };
            let Some(k) = open(parent, KEY_READ | KEY_SET_VALUE | KEY_CREATE_SUB_KEY | DELETE_ACCESS) else {
                return Ok(()); // parent missing → nothing to delete
            };
            let c = wide(child);
            let r = unsafe { RegDeleteTreeW(k.0, PCWSTR(c.as_ptr())) };
            if r != ERROR_SUCCESS && r != ERROR_FILE_NOT_FOUND {
                return Err(err(r));
            }
            // RegDeleteTree leaves the (now empty) key itself.
            let r = unsafe { RegDeleteKeyW(k.0, PCWSTR(c.as_ptr())) };
            if r == ERROR_SUCCESS || r == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(err(r))
            }
        }

        fn delete_if_empty(&mut self, path: &str) {
            let full = self.full(path);
            let Some(k) = open(&full, KEY_READ) else { return };
            let (mut subs, mut vals) = (0u32, 0u32);
            let r = unsafe { RegQueryInfoKeyW(k.0, None, None, None, Some(&mut subs), None, None, Some(&mut vals), None, None, None, None) };
            drop(k);
            if r != ERROR_SUCCESS || subs != 0 || vals != 0 {
                return;
            }
            let p = wide(&full);
            unsafe {
                let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(p.as_ptr()));
            }
        }

        fn delete_value(&mut self, path: &str, name: &str) -> Result<(), String> {
            let Some(k) = open(&self.full(path), KEY_SET_VALUE) else { return Ok(()) };
            let n = wide(name);
            let r = unsafe { RegDeleteValueW(k.0, PCWSTR(n.as_ptr())) };
            if r == ERROR_SUCCESS || r == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(err(r))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = r"C:\Users\سامي\Apps\Kinora Beta\kinora.exe";

    fn all_on() -> Vec<KeySpec> {
        layout(EXE, &|_| true, &|s| s.to_owned())
    }

    fn find<'a>(keys: &'a [KeySpec], path: &str) -> &'a KeySpec {
        keys.iter().find(|k| k.path.eq_ignore_ascii_case(path)).unwrap_or_else(|| panic!("missing {path}"))
    }

    fn sz(k: &KeySpec, n: &str) -> String {
        match k.get(n) {
            Some(Val::Sz(s)) => s.clone(),
            other => panic!("{}: {n} = {other:?}", k.path),
        }
    }

    #[test]
    fn top_level_entries() {
        let keys = all_on();
        let star = find(&keys, r"*\shell\Kinora");
        assert_eq!(sz(star, "MUIVerb"), "Kinora");
        assert_eq!(sz(star, "SubCommands"), "");
        assert_eq!(sz(star, "Icon"), format!("{EXE},0"));
        assert_eq!(sz(star, "MultiSelectModel"), "Player");
        assert_eq!(sz(star, "ExtendedSubCommandsKey"), r"Kinora.ExplorerMenu\File");
        let at = sz(star, "AppliesTo");
        assert!(at.starts_with("NOT System.FileExtension:=\".pdf\" AND NOT "));
        for e in IMAGE_EXTS.iter().chain(ARCHIVE_EXTS.iter()) {
            assert!(at.contains(&format!("\".{e}\"")));
        }
        for e in ARCHIVE_EXTS {
            assert_eq!(sz(find(&keys, &format!(r"SystemFileAssociations\.{e}\shell\Kinora")), "ExtendedSubCommandsKey"), r"Kinora.ExplorerMenu\Archive");
        }
        assert_eq!(sz(find(&keys, r"SystemFileAssociations\.pdf\shell\Kinora"), "ExtendedSubCommandsKey"), r"Kinora.ExplorerMenu\Pdf");
        for e in IMAGE_EXTS {
            let k = find(&keys, &format!(r"SystemFileAssociations\.{e}\shell\Kinora"));
            assert_eq!(sz(k, "ExtendedSubCommandsKey"), r"Kinora.ExplorerMenu\Image");
            assert!(k.get("AppliesTo").is_none());
        }
        assert_eq!(sz(find(&keys, r"Directory\shell\Kinora"), "ExtendedSubCommandsKey"), r"Kinora.ExplorerMenu\Folder");
        assert_eq!(sz(find(&keys, r"Directory\Background\shell\Kinora"), "ExtendedSubCommandsKey"), r"Kinora.ExplorerMenu\Background");
        assert_eq!(sz(find(&keys, r"Drive\shell\Kinora"), "ExtendedSubCommandsKey"), r"Kinora.ExplorerMenu\Drive");
    }

    #[test]
    fn submenus_and_commands() {
        let keys = all_on();
        let k = find(&keys, r"Kinora.ExplorerMenu\Pdf\shell\01pdf\command");
        assert_eq!(sz(k, ""), format!("\"{EXE}\" --explorer pdf \"%1\""));
        let k = find(&keys, r"Kinora.ExplorerMenu\Background\shell\02diskmap\command");
        assert_eq!(sz(k, ""), format!("\"{EXE}\" --explorer diskmap \"%V\""));
        let ocr = find(&keys, r"Kinora.ExplorerMenu\Image\shell\02ocr");
        assert_eq!(sz(ocr, "MultiSelectModel"), "Single");
        assert_eq!(sz(find(&keys, r"Kinora.ExplorerMenu\Image\shell\03rename"), "MultiSelectModel"), "Player");
        let k = find(&keys, r"Kinora.ExplorerMenu\Archive\shell\02archive-here\command");
        assert_eq!(sz(k, ""), format!("\"{EXE}\" --explorer archive-here \"%1\""));
        assert_eq!(sz(find(&keys, r"Kinora.ExplorerMenu\Archive\shell\01archive-open"), "MultiSelectModel"), "Single");
        assert_eq!(sz(find(&keys, r"Kinora.ExplorerMenu\Folder\shell\04archive-zip"), "MUIVerb"), "Add to ZIP archive");
        assert_eq!(find(&keys, r"Kinora.ExplorerMenu\Drive\shell\02copy-path").get("CommandFlags"), Some(&Val::Dword(ECF_SEPARATORBEFORE)));
        // menus never offer folder-only actions on files and vice versa
        assert!(!keys.iter().any(|k| k.path.starts_with(r"Kinora.ExplorerMenu\File\") && (k.path.contains("diskmap") || k.path.contains("pdf"))));
        assert!(!keys.iter().any(|k| k.path.starts_with(r"Kinora.ExplorerMenu\Drive\") && k.path.contains("rename")));
        // every submenu item has a command
        for k in keys.iter().filter(|k| k.path.contains(r"\shell\") && k.path.starts_with(MENU_ROOT) && !k.path.ends_with(r"\command")) {
            find(&keys, &format!(r"{}\command", k.path));
        }
        // signature last
        assert_eq!(keys.last().unwrap().path, MENU_ROOT);
    }

    #[test]
    fn disabled_actions_and_translation() {
        let keys = layout(EXE, &|a| !matches!(a, Action::OpenPdf | Action::MergePdf | Action::Rename | Action::SendPhone | Action::AddZip | Action::Add7z | Action::Compress), &|s| format!("ت:{s}"));
        // PDFs keep only Copy path / Open Kinora → no PDF entry at all
        assert!(!keys.iter().any(|k| k.path.contains(".pdf")));
        assert!(!keys.iter().any(|k| k.path.starts_with(r"Kinora.ExplorerMenu\Pdf")));
        // generic files: nothing left either
        assert!(!keys.iter().any(|k| k.path == r"*\shell\Kinora"));
        // drives keep Copy path / Open Kinora, renumbered from 01
        let k = find(&keys, r"Kinora.ExplorerMenu\Drive\shell\01diskmap");
        assert_eq!(sz(k, "MUIVerb"), "ت:Disk map of this folder");
        assert_ne!(signature(&keys[..keys.len() - 1]), signature(&all_on()[..all_on().len() - 1]));
    }

    #[test]
    fn install_sync_uninstall_in_memory() {
        let mut m = MemReg::default();
        // other software's keys must survive
        m.set(r"*\shell\OtherApp", "MUIVerb", &Val::Sz("x".into())).unwrap();
        m.set(r"SystemFileAssociations\.png\shell\edit", "", &Val::Sz("x".into())).unwrap();
        m.add_key(r"Directory\Background\shell");
        let keys = all_on();
        assert!(sync(&mut m, &keys).unwrap());
        assert!(!sync(&mut m, &keys).unwrap(), "same layout is not rewritten");
        assert_eq!(installed_signature(&m), Some(signature(&keys[..keys.len() - 1])));
        assert_eq!(m.get(r"*\shell\Kinora", "MUIVerb"), Some(Val::Sz("Kinora".into())));
        // a key removed by hand is restored
        m.delete_tree(r"Drive\shell\Kinora").unwrap();
        assert!(sync(&mut m, &keys).unwrap());
        assert!(m.exists(r"Drive\shell\Kinora"));
        // changed layout replaces the old one completely
        let fewer = layout(EXE, &|a| a != Action::DiskMap, &|s| s.to_owned());
        assert!(sync(&mut m, &fewer).unwrap());
        assert!(!m.keys.keys().any(|k| k.contains("diskmap")));
        uninstall(&mut m).unwrap();
        for k in owned_keys() {
            assert!(!m.exists(&k), "{k} left behind");
        }
        assert!(!m.exists(r"SystemFileAssociations\.jpg"), "created empty parents removed");
        assert!(m.exists(r"SystemFileAssociations\.png\shell\edit"));
        assert!(m.exists(r"*\shell\OtherApp"));
        assert!(m.exists(r"Directory\Background\shell"));
        assert_eq!(installed_signature(&m), None);
    }

    #[test]
    fn windows11_menu_matches_the_classic_contexts() {
        use crate::selection::Kind;
        let pairs = [
            (Kind::File, Context::File),
            (Kind::Pdf, Context::Pdf),
            (Kind::Image, Context::Image),
            (Kind::Archive, Context::Archive),
            (Kind::Folder, Context::Folder),
            (Kind::Background, Context::Background),
            (Kind::Drive, Context::Drive),
        ];
        for (k, c) in pairs {
            assert_eq!(k.actions(), c.actions(), "{k:?}");
        }
        assert_eq!(crate::selection::IMAGE_EXTS, IMAGE_EXTS);
        assert_eq!(crate::selection::KINDS.len(), CONTEXTS.len());
    }

    #[test]
    fn modern_menu_leaves_out_covered_contexts() {
        let keys = layout_where(EXE, &|_| true, &|s| s.to_owned(), &|c| !covered_by_modern(c));
        assert!(keys.iter().any(|k| k.path == r"Drive\shell\Kinora"));
        for p in [r"*\shell\Kinora", r"Directory\shell\Kinora", r"Directory\Background\shell\Kinora", r"SystemFileAssociations\.pdf\shell\Kinora"] {
            assert!(!keys.iter().any(|k| k.path == p), "{p}");
        }
        assert_eq!(keys.last().unwrap().path, MENU_ROOT);
        assert_eq!(layout_where(EXE, &|_| true, &|s| s.to_owned(), &|_| true), all_on());
    }

    #[test]
    fn contexts_of_actions() {
        assert_eq!(contexts_of(Action::OpenPdf), vec![Context::Pdf]);
        assert_eq!(contexts_of(Action::DiskMap), vec![Context::Folder, Context::Background, Context::Drive]);
        assert_eq!(contexts_of(Action::OpenKinora).len(), CONTEXTS.len());
    }

    /// Writes the layout to `HKCU\Software\KinoraTest` (never `Software\Classes`) and removes it.
    #[test]
    #[ignore = "writes HKCU\\Software\\KinoraTest"]
    fn real_registry_roundtrip() {
        let mut r = WinReg::new(r"Software\KinoraTest");
        let keys = all_on();
        assert!(sync(&mut r, &keys).unwrap());
        assert!(!sync(&mut r, &keys).unwrap());
        assert_eq!(r.get(r"*\shell\Kinora", "MUIVerb"), Some(Val::Sz("Kinora".into())));
        assert_eq!(r.get(r"Kinora.ExplorerMenu\Drive\shell\02copy-path", "CommandFlags"), Some(Val::Dword(ECF_SEPARATORBEFORE)));
        uninstall(&mut r).unwrap();
        for k in owned_keys() {
            assert!(!r.exists(&k));
        }
        // remove the whole test key
        let mut root = WinReg::new("Software");
        root.delete_tree("KinoraTest").unwrap();
        assert!(!root.exists("KinoraTest"));
    }
}
