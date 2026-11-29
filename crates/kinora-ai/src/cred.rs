//! API keys, one per provider, in **Windows Credential Manager** (generic credential
//! `Kinora/AI/<provider>`, this user, this machine) or the macOS Keychain — never in `shell.json` or the logs.
//!
//! [`SecretStore`] abstracts the vault so the logic is testable with [`MemStore`].

use crate::provider::Provider;
use parking_lot::Mutex;
use std::collections::HashMap;

/// Target used by the PDF reader before multi-provider support (migrated once).
pub const LEGACY_ANTHROPIC_TARGET: &str = "Kinora/AnthropicApiKey";

pub trait SecretStore: Send + Sync {
    fn read(&self, target: &str) -> Option<String>;
    fn write(&self, target: &str, secret: &str) -> Result<(), String>;
    fn delete(&self, target: &str) -> Result<(), String>;
}

/// In-memory store (tests).
#[derive(Default)]
pub struct MemStore(Mutex<HashMap<String, String>>);

impl SecretStore for MemStore {
    fn read(&self, target: &str) -> Option<String> {
        self.0.lock().get(target).cloned()
    }
    fn write(&self, target: &str, secret: &str) -> Result<(), String> {
        self.0.lock().insert(target.to_owned(), secret.to_owned());
        Ok(())
    }
    fn delete(&self, target: &str) -> Result<(), String> {
        self.0.lock().remove(target);
        Ok(())
    }
}

/// Clean up a pasted key: trim, drop surrounding quotes, a leading `Bearer ` and inner
/// whitespace. `Err` with an English message (translated by the caller) when it cannot be a key.
pub fn clean_key(input: &str) -> Result<String, &'static str> {
    let t = input.trim().trim_matches(|c| c == '"' || c == '\'');
    let t = t.strip_prefix("Bearer ").unwrap_or(t);
    let k: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    if k.is_empty() {
        return Err("Paste your API key first.");
    }
    if k.len() < 8 || !k.is_ascii() {
        return Err("That does not look like an API key.");
    }
    Ok(k)
}

/// Masked form for display: `sk-ant-…WXYZ`.
pub fn mask(key: &str) -> String {
    let n = key.chars().count();
    if n <= 10 {
        return "…".into();
    }
    let head: String = key.chars().take(6).collect();
    let tail: String = key.chars().skip(n - 4).collect();
    format!("{head}…{tail}")
}

pub fn save_in(store: &dyn SecretStore, p: Provider, input: &str) -> Result<(), String> {
    let k = clean_key(input).map_err(str::to_owned)?;
    store.write(&p.cred_target(), &k)
}

/// Move the old single Claude key to `Kinora/AI/anthropic` (once; keeps an existing new key).
pub fn migrate_in(store: &dyn SecretStore) {
    if let Some(old) = store.read(LEGACY_ANTHROPIC_TARGET) {
        let t = Provider::Anthropic.cred_target();
        if store.read(&t).is_none() && store.write(&t, &old).is_err() {
            return;
        }
        let _ = store.delete(LEGACY_ANTHROPIC_TARGET);
    }
}

/// The Windows Credential Manager.
pub struct WinCred;

#[cfg(windows)]
impl SecretStore for WinCred {
    fn read(&self, target: &str) -> Option<String> {
        use windows::core::PCWSTR;
        use windows::Win32::Security::Credentials::{CredFree, CredReadW, CREDENTIALW, CRED_TYPE_GENERIC};
        let t = kinora_shell_core::util::wide(target);
        let mut p: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: valid NUL-terminated target; `p` is freed with CredFree below.
        unsafe {
            CredReadW(PCWSTR(t.as_ptr()), CRED_TYPE_GENERIC, None, &mut p).ok()?;
            if p.is_null() {
                return None;
            }
            let c = &*p;
            let bytes = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec();
            CredFree(p as *const _);
            String::from_utf8(bytes).ok().filter(|s| !s.is_empty())
        }
    }

    fn write(&self, target: &str, secret: &str) -> Result<(), String> {
        use windows::core::PWSTR;
        use windows::Win32::Security::Credentials::{CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC};
        let mut t = kinora_shell_core::util::wide(target);
        let mut user = kinora_shell_core::util::wide("Kinora");
        let mut blob = secret.as_bytes().to_vec();
        let cred = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(t.as_mut_ptr()),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: PWSTR(user.as_mut_ptr()),
            ..Default::default()
        };
        // SAFETY: every pointer in `cred` outlives the call.
        let r = unsafe { CredWriteW(&cred, 0) };
        blob.iter_mut().for_each(|b| *b = 0);
        r.map_err(|e| format!("Credential Manager: {}", e.message()))
    }

    fn delete(&self, target: &str) -> Result<(), String> {
        use windows::core::PCWSTR;
        use windows::Win32::Security::Credentials::{CredDeleteW, CRED_TYPE_GENERIC};
        let t = kinora_shell_core::util::wide(target);
        // SAFETY: valid NUL-terminated target.
        match unsafe { CredDeleteW(PCWSTR(t.as_ptr()), CRED_TYPE_GENERIC, None) } {
            Ok(()) => Ok(()),
            Err(e) if e.code().0 as u32 == 0x8007_0490 => Ok(()), // ERROR_NOT_FOUND
            Err(e) => Err(format!("Credential Manager: {}", e.message())),
        }
    }
}

/// macOS: the login Keychain (generic password, service = the target, account `Kinora`).
/// Items Kinora creates are readable by Kinora without a prompt.
#[cfg(target_os = "macos")]
mod keychain {
    use std::ffi::c_void;

    type OSStatus = i32;
    const NOT_FOUND: OSStatus = -25300; // errSecItemNotFound
    const ACCOUNT: &str = "Kinora";

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn SecKeychainFindGenericPassword(kc: *const c_void, sl: u32, s: *const u8, al: u32, a: *const u8, pl: *mut u32, pd: *mut *mut c_void, item: *mut *const c_void) -> OSStatus;
        fn SecKeychainAddGenericPassword(kc: *const c_void, sl: u32, s: *const u8, al: u32, a: *const u8, pl: u32, pd: *const c_void, item: *mut *const c_void) -> OSStatus;
        fn SecKeychainItemModifyAttributesAndData(item: *const c_void, attrs: *const c_void, len: u32, data: *const c_void) -> OSStatus;
        fn SecKeychainItemDelete(item: *const c_void) -> OSStatus;
        fn SecKeychainItemFreeContent(attrs: *const c_void, data: *mut c_void) -> OSStatus;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(cf: *const c_void);
    }

    /// (status, item, secret) for `service`.
    fn find(service: &str, want_data: bool) -> (OSStatus, *const c_void, Option<String>) {
        let mut len = 0u32;
        let mut data: *mut c_void = std::ptr::null_mut();
        let mut item: *const c_void = std::ptr::null();
        // SAFETY: lengths match the buffers; data is freed with SecKeychainItemFreeContent.
        let st = unsafe {
            SecKeychainFindGenericPassword(
                std::ptr::null(),
                service.len() as u32,
                service.as_ptr(),
                ACCOUNT.len() as u32,
                ACCOUNT.as_ptr(),
                if want_data { &mut len } else { std::ptr::null_mut() },
                if want_data { &mut data } else { std::ptr::null_mut() },
                &mut item,
            )
        };
        let secret = (st == 0 && want_data && !data.is_null()).then(|| unsafe {
            let bytes = std::slice::from_raw_parts(data as *const u8, len as usize).to_vec();
            SecKeychainItemFreeContent(std::ptr::null(), data);
            String::from_utf8(bytes).unwrap_or_default()
        });
        (st, item, secret)
    }

    pub fn read(service: &str) -> Option<String> {
        let (st, item, secret) = find(service, true);
        if !item.is_null() {
            unsafe { CFRelease(item) };
        }
        (st == 0).then_some(secret).flatten().filter(|s| !s.is_empty())
    }

    pub fn write(service: &str, secret: &str) -> Result<(), String> {
        let (st, item, _) = find(service, false);
        let r = if st == 0 && !item.is_null() {
            let r = unsafe { SecKeychainItemModifyAttributesAndData(item, std::ptr::null(), secret.len() as u32, secret.as_ptr() as *const c_void) };
            unsafe { CFRelease(item) };
            r
        } else {
            unsafe {
                SecKeychainAddGenericPassword(
                    std::ptr::null(),
                    service.len() as u32,
                    service.as_ptr(),
                    ACCOUNT.len() as u32,
                    ACCOUNT.as_ptr(),
                    secret.len() as u32,
                    secret.as_ptr() as *const c_void,
                    std::ptr::null_mut(),
                )
            }
        };
        if r == 0 {
            Ok(())
        } else {
            Err(format!("Keychain error {r}"))
        }
    }

    pub fn delete(service: &str) -> Result<(), String> {
        let (st, item, _) = find(service, false);
        if st == NOT_FOUND || item.is_null() {
            return Ok(());
        }
        let r = unsafe { SecKeychainItemDelete(item) };
        unsafe { CFRelease(item) };
        if r == 0 {
            Ok(())
        } else {
            Err(format!("Keychain error {r}"))
        }
    }
}

#[cfg(target_os = "macos")]
impl SecretStore for WinCred {
    fn read(&self, target: &str) -> Option<String> {
        keychain::read(target)
    }
    fn write(&self, target: &str, secret: &str) -> Result<(), String> {
        keychain::write(target, secret)
    }
    fn delete(&self, target: &str) -> Result<(), String> {
        keychain::delete(target)
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
impl SecretStore for WinCred {
    fn read(&self, _: &str) -> Option<String> {
        None
    }
    fn write(&self, _: &str, _: &str) -> Result<(), String> {
        Err("not supported".into())
    }
    fn delete(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

/// The stored key of `p` (reads the vault each time; cheap).
pub fn key(p: Provider) -> Option<String> {
    WinCred.read(&p.cred_target())
}

pub fn has_key(p: Provider) -> bool {
    key(p).is_some()
}

pub fn set_key(p: Provider, input: &str) -> Result<(), String> {
    save_in(&WinCred, p, input)
}

pub fn forget_key(p: Provider) -> Result<(), String> {
    WinCred.delete(&p.cred_target())
}

pub fn migrate() {
    migrate_in(&WinCred);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_provider_round_trip() {
        let s = MemStore::default();
        save_in(&s, Provider::Groq, "  \"gsk_ABCDEFGHIJKLMNOPQRSTUV\"\n").unwrap();
        save_in(&s, Provider::OpenAi, "Bearer sk-proj-1234567890").unwrap();
        assert_eq!(s.read("Kinora/AI/groq").as_deref(), Some("gsk_ABCDEFGHIJKLMNOPQRSTUV"));
        assert_eq!(s.read("Kinora/AI/openai").as_deref(), Some("sk-proj-1234567890"));
        assert!(s.read("Kinora/AI/anthropic").is_none());
        assert!(save_in(&s, Provider::Gemini, "  ").is_err());
        assert!(save_in(&s, Provider::Gemini, "short").is_err());
        assert!(save_in(&s, Provider::Gemini, "مفتاح-طويل-جدا-جدا").is_err());
    }

    #[test]
    fn legacy_key_migrates_once() {
        let s = MemStore::default();
        s.write(LEGACY_ANTHROPIC_TARGET, "sk-ant-old-0123456789").unwrap();
        migrate_in(&s);
        assert_eq!(s.read("Kinora/AI/anthropic").as_deref(), Some("sk-ant-old-0123456789"));
        assert!(s.read(LEGACY_ANTHROPIC_TARGET).is_none());
        // An existing new key wins.
        s.write(LEGACY_ANTHROPIC_TARGET, "sk-ant-older-000000000").unwrap();
        migrate_in(&s);
        assert_eq!(s.read("Kinora/AI/anthropic").as_deref(), Some("sk-ant-old-0123456789"));
        let m = mask("sk-ant-api03-ABCDEFGHIJKLMNOPQRSTUVWXYZ");
        assert_eq!(m, "sk-ant…WXYZ");
    }
}
