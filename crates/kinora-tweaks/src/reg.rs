//! Registry access: exact raw values ([`Raw`]), a [`Store`] trait (the real registry in
//! [`WinReg`], an in-memory one for tests in [`MemReg`]) and read-only enumeration helpers
//! ([`Key`]) for the uninstaller.
//!
//! Paths are always seen through the 64-bit registry view; 32-bit keys are addressed with their
//! literal `WOW6432Node` path.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::*;

use kinora_shell_core::util::wide;

/// `REG_SZ`.
pub const SZ: u32 = 1;
/// `REG_EXPAND_SZ`.
pub const EXPAND_SZ: u32 = 2;
/// `REG_BINARY`.
pub const BINARY: u32 = 3;
/// `REG_DWORD`.
pub const DWORD: u32 = 4;
/// `REG_MULTI_SZ`.
pub const MULTI_SZ: u32 = 7;
/// `REG_QWORD`.
pub const QWORD: u32 = 11;

/// A registry root.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Root {
    /// `HKEY_CURRENT_USER` of the calling process.
    Hkcu,
    /// `HKEY_LOCAL_MACHINE`.
    Hklm,
    /// `HKEY_USERS\<sid>`: a user's hive seen from the elevated helper (which may run as another
    /// account when a standard user typed an administrator's password).
    Hku(String),
}

impl Root {
    /// Short name for previews / `reg.exe` (`HKCU`, `HKLM`, `HKU\<sid>`).
    pub fn name(&self) -> String {
        match self {
            Root::Hkcu => "HKCU".into(),
            Root::Hklm => "HKLM".into(),
            Root::Hku(s) => format!("HKU\\{s}"),
        }
    }
    fn open_base(&self) -> (HKEY, String) {
        match self {
            Root::Hkcu => (HKEY_CURRENT_USER, String::new()),
            Root::Hklm => (HKEY_LOCAL_MACHINE, String::new()),
            Root::Hku(s) => (HKEY_USERS, format!("{s}\\")),
        }
    }
}

/// An exact registry value: type + raw bytes (restored byte for byte on undo).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Raw {
    /// `REG_*` type.
    pub ty: u32,
    /// Raw data, stored as hex in JSON.
    #[serde(with = "hex")]
    pub data: Vec<u8>,
}

mod hex {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&v.iter().map(|b| format!("{b:02x}")).collect::<String>())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        if s.len() % 2 != 0 {
            return Err(serde::de::Error::custom("odd hex length"));
        }
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(serde::de::Error::custom)).collect()
    }
}

impl Raw {
    /// A `REG_DWORD`.
    pub fn dword(v: u32) -> Raw {
        Raw { ty: DWORD, data: v.to_le_bytes().to_vec() }
    }
    /// A `REG_SZ` (NUL-terminated UTF-16).
    pub fn sz(s: &str) -> Raw {
        Raw { ty: SZ, data: s.encode_utf16().chain(Some(0)).flat_map(|c| c.to_le_bytes()).collect() }
    }
    /// The value as a number (DWORD / QWORD, or a string holding a number).
    pub fn as_u64(&self) -> Option<u64> {
        match self.ty {
            DWORD if self.data.len() >= 4 => Some(u32::from_le_bytes(self.data[..4].try_into().ok()?) as u64),
            QWORD if self.data.len() >= 8 => Some(u64::from_le_bytes(self.data[..8].try_into().ok()?)),
            SZ | EXPAND_SZ => self.as_str()?.trim().parse().ok(),
            _ => None,
        }
    }
    /// The value as text (`REG_SZ` / `REG_EXPAND_SZ`, without the terminating NULs).
    pub fn as_str(&self) -> Option<String> {
        if self.ty != SZ && self.ty != EXPAND_SZ {
            return None;
        }
        let w: Vec<u16> = self.data.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
        Some(String::from_utf16_lossy(&w[..end]))
    }
    /// Same meaning (strings compared as text, numbers as numbers, anything else byte for byte).
    pub fn same(&self, o: &Raw) -> bool {
        match (self.ty, o.ty) {
            (SZ | EXPAND_SZ, SZ | EXPAND_SZ) => self.as_str() == o.as_str(),
            (DWORD | QWORD, DWORD | QWORD) => self.as_u64() == o.as_u64(),
            _ => self == o,
        }
    }
    /// Short text for previews.
    pub fn display(&self) -> String {
        match self.ty {
            DWORD | QWORD => self.as_u64().map(|v| v.to_string()).unwrap_or_default(),
            SZ | EXPAND_SZ => format!("\"{}\"", self.as_str().unwrap_or_default()),
            _ => format!("({} bytes)", self.data.len()),
        }
    }
    /// Only plain value types are ever written.
    pub fn writable(&self) -> bool {
        matches!(self.ty, SZ | EXPAND_SZ | BINARY | DWORD | MULTI_SZ | QWORD) && self.data.len() <= 64 * 1024
    }
}

/// Registry operations the tweak engine needs (real registry or an in-memory one for tests).
pub trait Store {
    /// The value (`name` "" = the key's default value), `None` when the value or key is missing.
    fn get(&self, root: &Root, path: &str, name: &str) -> Option<Raw>;
    /// Does the key exist?
    fn key_exists(&self, root: &Root, path: &str) -> bool;
    /// Write a value, creating the key (and its parents) when needed.
    fn set(&mut self, root: &Root, path: &str, name: &str, v: &Raw) -> Result<(), String>;
    /// Delete a value (Ok when it is already missing).
    fn delete_value(&mut self, root: &Root, path: &str, name: &str) -> Result<(), String>;
    /// Delete a key only when it has no values and no subkeys. True when it is gone.
    fn delete_key_if_empty(&mut self, root: &Root, path: &str) -> bool;
}

fn err_text(e: WIN32_ERROR) -> String {
    format!("error {}", e.0)
}

/// RAII registry key handle.
pub struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

impl Key {
    /// Open `root\path` for reading (64-bit view).
    pub fn open(root: &Root, path: &str) -> Option<Key> {
        Key::open_sam(root, path, KEY_READ)
    }
    fn open_sam(root: &Root, path: &str, sam: REG_SAM_FLAGS) -> Option<Key> {
        let (base, prefix) = root.open_base();
        let p = wide(&format!("{prefix}{path}"));
        let mut h = HKEY::default();
        let r = unsafe { RegOpenKeyExW(base, PCWSTR(p.as_ptr()), Some(0), sam | KEY_WOW64_64KEY, &mut h) };
        (r == ERROR_SUCCESS).then_some(Key(h))
    }
    /// Names of the subkeys.
    pub fn subkeys(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut buf = [0u16; 512];
        for i in 0.. {
            let mut n = buf.len() as u32;
            let r = unsafe { RegEnumKeyExW(self.0, i, Some(PWSTR(buf.as_mut_ptr())), &mut n, None, None, None, None) };
            if r != ERROR_SUCCESS {
                break;
            }
            out.push(String::from_utf16_lossy(&buf[..n as usize]));
        }
        out
    }
    /// (subkeys, values) counts.
    pub fn counts(&self) -> (u32, u32) {
        let (mut k, mut v) = (0u32, 0u32);
        unsafe {
            let _ = RegQueryInfoKeyW(self.0, None, None, None, Some(&mut k), None, None, Some(&mut v), None, None, None, None);
        }
        (k, v)
    }
    /// A value with its type.
    pub fn raw(&self, name: &str) -> Option<Raw> {
        let n = wide(name);
        let mut ty = REG_VALUE_TYPE(0);
        let mut size = 0u32;
        let r = unsafe { RegQueryValueExW(self.0, PCWSTR(n.as_ptr()), None, Some(&mut ty), None, Some(&mut size)) };
        if r != ERROR_SUCCESS {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        let mut size2 = size;
        let r = unsafe { RegQueryValueExW(self.0, PCWSTR(n.as_ptr()), None, Some(&mut ty), Some(data.as_mut_ptr()), Some(&mut size2)) };
        if r != ERROR_SUCCESS {
            return None;
        }
        data.truncate(size2 as usize);
        Some(Raw { ty: ty.0, data })
    }
    /// A string value (expand strings are returned unexpanded).
    pub fn string(&self, name: &str) -> Option<String> {
        self.raw(name).and_then(|r| r.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }
    /// A number value.
    pub fn number(&self, name: &str) -> Option<u64> {
        self.raw(name).and_then(|r| r.as_u64())
    }
}

/// The real registry.
#[derive(Default)]
pub struct WinReg;

impl WinReg {
    fn create(root: &Root, path: &str) -> Result<Key, String> {
        let (base, prefix) = root.open_base();
        let p = wide(&format!("{prefix}{path}"));
        let mut h = HKEY::default();
        let r = unsafe {
            RegCreateKeyExW(base, PCWSTR(p.as_ptr()), Some(0), PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE | KEY_QUERY_VALUE | KEY_WOW64_64KEY, None, &mut h, None)
        };
        if r == ERROR_SUCCESS {
            Ok(Key(h))
        } else {
            Err(err_text(r))
        }
    }
}

impl Store for WinReg {
    fn get(&self, root: &Root, path: &str, name: &str) -> Option<Raw> {
        Key::open_sam(root, path, KEY_QUERY_VALUE)?.raw(name)
    }
    fn key_exists(&self, root: &Root, path: &str) -> bool {
        Key::open_sam(root, path, KEY_QUERY_VALUE).is_some()
    }
    fn set(&mut self, root: &Root, path: &str, name: &str, v: &Raw) -> Result<(), String> {
        if !v.writable() {
            return Err("unsupported value type".into());
        }
        let k = WinReg::create(root, path)?;
        let n = wide(name);
        let r = unsafe { RegSetValueExW(k.0, PCWSTR(n.as_ptr()), Some(0), REG_VALUE_TYPE(v.ty), Some(&v.data)) };
        if r == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(err_text(r))
        }
    }
    fn delete_value(&mut self, root: &Root, path: &str, name: &str) -> Result<(), String> {
        let Some(k) = Key::open_sam(root, path, KEY_SET_VALUE) else {
            return if self.key_exists(root, path) { Err("access denied".into()) } else { Ok(()) };
        };
        let n = wide(name);
        let r = unsafe { RegDeleteValueW(k.0, PCWSTR(n.as_ptr())) };
        if r == ERROR_SUCCESS || r == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(err_text(r))
        }
    }
    fn delete_key_if_empty(&mut self, root: &Root, path: &str) -> bool {
        let Some(k) = Key::open_sam(root, path, KEY_READ) else { return true };
        if k.counts() != (0, 0) {
            return false;
        }
        drop(k);
        let (base, prefix) = root.open_base();
        let p = wide(&format!("{prefix}{path}"));
        let r = unsafe { RegDeleteKeyExW(base, PCWSTR(p.as_ptr()), KEY_WOW64_64KEY.0, Some(0)) };
        r == ERROR_SUCCESS || r == ERROR_FILE_NOT_FOUND
    }
}

/// Delete a key with everything under it (leftover cleanup only; the caller has backed it up and
/// checked [`crate::leftovers::reg_key_allowed`]).
pub fn delete_tree(root: &Root, path: &str) -> Result<(), String> {
    let path = path.trim_end_matches('\\');
    let Some((parent, child)) = path.rsplit_once('\\') else { return Err("refusing a top-level key".into()) };
    let Some(k) = Key::open_sam(root, parent, KEY_READ | KEY_SET_VALUE | KEY_CREATE_SUB_KEY | DELETE_ACCESS) else {
        return Err("cannot open parent key".into());
    };
    let c = wide(child);
    let r = unsafe { RegDeleteTreeW(k.0, PCWSTR(c.as_ptr())) };
    if r != ERROR_SUCCESS && r != ERROR_FILE_NOT_FOUND {
        return Err(err_text(r));
    }
    // RegDeleteTree leaves the (now empty) key itself.
    let r = unsafe { RegDeleteKeyExW(k.0, PCWSTR(c.as_ptr()), KEY_WOW64_64KEY.0, Some(0)) };
    if r == ERROR_SUCCESS || r == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(err_text(r))
    }
}

const DELETE_ACCESS: REG_SAM_FLAGS = REG_SAM_FLAGS(0x0001_0000);

/// Current user's SID as a string (`S-1-5-21-…`).
pub fn current_sid() -> Option<String> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut tok = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).ok()?;
        let mut buf = vec![0u8; 256];
        let mut n = 0u32;
        let ok = GetTokenInformation(tok, TokenUser, Some(buf.as_mut_ptr() as *mut _), buf.len() as u32, &mut n).is_ok();
        let _ = CloseHandle(tok);
        if !ok {
            return None;
        }
        let tu = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut s = PWSTR::null();
        ConvertSidToStringSidW(tu.User.Sid, &mut s).ok()?;
        let out = s.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(s.0 as *mut _)));
        out
    }
}

/// Is `s` a plausible user SID string (helper argument check)?
pub fn valid_sid(s: &str) -> bool {
    s.starts_with("S-1-5-") && s.len() < 100 && s[6..].split('-').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

// ---- in-memory store (tests) -----------------------------------------------------------------------

/// In-memory registry used by the tests (nothing touches the real registry).
#[derive(Default, Debug)]
pub struct MemReg {
    /// (root, lowercase path) → values (lowercase name → value). A key exists when present.
    pub keys: BTreeMap<(Root, String), BTreeMap<String, Raw>>,
    /// Paths (lowercase) whose writes fail, to test partial failures.
    pub deny: Vec<String>,
}

impl MemReg {
    fn k(root: &Root, path: &str) -> (Root, String) {
        (root.clone(), path.to_lowercase())
    }
}

impl Store for MemReg {
    fn get(&self, root: &Root, path: &str, name: &str) -> Option<Raw> {
        self.keys.get(&MemReg::k(root, path))?.get(&name.to_lowercase()).cloned()
    }
    fn key_exists(&self, root: &Root, path: &str) -> bool {
        self.keys.contains_key(&MemReg::k(root, path))
    }
    fn set(&mut self, root: &Root, path: &str, name: &str, v: &Raw) -> Result<(), String> {
        if self.deny.iter().any(|d| path.to_lowercase() == *d) {
            return Err("access denied".into());
        }
        // create parents too
        let mut acc = String::new();
        for part in path.split('\\') {
            if !acc.is_empty() {
                acc.push('\\');
            }
            acc.push_str(part);
            self.keys.entry(MemReg::k(root, &acc)).or_default();
        }
        self.keys.entry(MemReg::k(root, path)).or_default().insert(name.to_lowercase(), v.clone());
        Ok(())
    }
    fn delete_value(&mut self, root: &Root, path: &str, name: &str) -> Result<(), String> {
        if let Some(k) = self.keys.get_mut(&MemReg::k(root, path)) {
            k.remove(&name.to_lowercase());
        }
        Ok(())
    }
    fn delete_key_if_empty(&mut self, root: &Root, path: &str) -> bool {
        let key = MemReg::k(root, path);
        let Some(vals) = self.keys.get(&key) else { return true };
        let prefix = format!("{}\\", key.1);
        let has_sub = self.keys.keys().any(|(r, p)| *r == key.0 && p.starts_with(&prefix));
        if !vals.is_empty() || has_sub {
            return false;
        }
        self.keys.remove(&key);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_roundtrip_and_compare() {
        let d = Raw::dword(7);
        assert_eq!(d.as_u64(), Some(7));
        let s = Raw::sz("10");
        assert_eq!(s.as_str().as_deref(), Some("10"));
        assert!(Raw::sz("").same(&Raw { ty: SZ, data: vec![] }));
        assert!(!Raw::sz("0").same(&Raw::dword(0)));
        let j = serde_json::to_string(&s).unwrap();
        let back: Raw = serde_json::from_str(&j).unwrap();
        assert_eq!(back, s);
        assert_eq!(Raw::dword(1).display(), "1");
    }

    #[test]
    fn sid_check() {
        assert!(valid_sid("S-1-5-21-1-2-3-1001"));
        assert!(!valid_sid("S-1-5-21-1;del"));
        assert!(!valid_sid("..\\x"));
    }

    #[test]
    fn mem_store_empty_keys() {
        let mut m = MemReg::default();
        m.set(&Root::Hkcu, "A\\B\\C", "", &Raw::sz("")).unwrap();
        assert!(m.key_exists(&Root::Hkcu, "a\\b"));
        assert!(!m.delete_key_if_empty(&Root::Hkcu, "A\\B\\C"));
        m.delete_value(&Root::Hkcu, "A\\B\\C", "").unwrap();
        assert!(!m.delete_key_if_empty(&Root::Hkcu, "A\\B"));
        assert!(m.delete_key_if_empty(&Root::Hkcu, "A\\B\\C"));
        assert!(m.delete_key_if_empty(&Root::Hkcu, "A\\B"));
    }

    #[test]
    fn reads_real_registry_read_only() {
        // reading only: the Windows version key always exists
        let k = Key::open(&Root::Hklm, "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion").expect("open");
        assert!(k.string("ProductName").is_some());
        assert!(current_sid().map(|s| valid_sid(&s)).unwrap_or(false));
    }
}
