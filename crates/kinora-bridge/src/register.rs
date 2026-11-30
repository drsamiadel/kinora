//! Native messaging host registration for the current user (no administrator rights).
//!
//! "Connect Chrome / Edge" writes the host manifest `%APPDATA%\Kinora\bridge\com.kinora.bridge.json`
//! and points `HKCU\Software\Google\Chrome\NativeMessagingHosts\com.kinora.bridge` and
//! `HKCU\Software\Microsoft\Edge\NativeMessagingHosts\com.kinora.bridge` (default value) at it.
//! The manifest's `path` is `kinora.exe` itself: Chrome starts it with the caller's origin
//! (`chrome-extension://<id>/`) as the first argument, which `crate::cli` recognizes, and
//! `allowed_origins` lists only Kinora's extension (fixed id from the `key` in its manifest).
//! "Disconnect" deletes both keys and the manifest. Kinora never installs the extension itself.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// Native messaging host name.
pub const HOST_NAME: &str = "com.kinora.bridge";

/// Registry keys (under `HKEY_CURRENT_USER`) of the supported browsers: (browser, key).
pub const REG_KEYS: [(&str, &str); 2] = [
    ("Chrome", r"Software\Google\Chrome\NativeMessagingHosts\com.kinora.bridge"),
    ("Edge", r"Software\Microsoft\Edge\NativeMessagingHosts\com.kinora.bridge"),
];

/// `chrome-extension://<id>/`.
pub fn origin() -> String {
    format!("chrome-extension://{}/", crate::EXTENSION_ID)
}

/// Folder of the host manifest in `data` (`<data>\bridge`).
pub fn bridge_dir_in(data: &Path) -> PathBuf {
    data.join("bridge")
}

/// Host manifest path in `data`.
pub fn manifest_path_in(data: &Path) -> PathBuf {
    bridge_dir_in(data).join(format!("{HOST_NAME}.json"))
}

/// `%APPDATA%\Kinora\bridge\com.kinora.bridge.json`.
pub fn manifest_path() -> PathBuf {
    manifest_path_in(&kinora_shell_core::util::data_dir())
}

/// The host manifest for `exe`.
pub fn manifest_json(exe: &Path) -> Value {
    json!({
        "name": HOST_NAME,
        "description": "Kinora",
        "path": exe.display().to_string(),
        "type": "stdio",
        "allowed_origins": [origin()],
    })
}

/// Does `text` (a host manifest) point at `exe` and allow exactly our extension?
pub fn manifest_matches(text: &str, exe: &Path) -> bool {
    let Ok(v) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) else { return false };
    v == manifest_json(exe)
}

fn same_path(a: &str, b: &Path) -> bool {
    a.trim().eq_ignore_ascii_case(&b.display().to_string())
}

#[cfg(windows)]
mod win {
    use super::*;
    use kinora_shell_core::util;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ};

    fn exe() -> Result<PathBuf, String> {
        let p = std::env::current_exe().map_err(|e| e.to_string())?;
        let s = p.display().to_string();
        Ok(s.strip_prefix(r"\\?\").map(PathBuf::from).unwrap_or(p))
    }

    fn write_manifest(exe: &Path) -> Result<PathBuf, String> {
        let path = manifest_path();
        std::fs::create_dir_all(path.parent().unwrap_or(Path::new("."))).map_err(|e| e.to_string())?;
        let text = serde_json::to_string_pretty(&manifest_json(exe)).map_err(|e| e.to_string())?;
        util::write_atomic(&path, text.as_bytes()).map_err(|e| e.to_string())?;
        Ok(path)
    }

    fn set_default(key: &str, value: &str) -> Result<(), String> {
        let k = util::wide(key);
        let mut h = HKEY::default();
        let r = unsafe { RegCreateKeyExW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut h, None) };
        if r != ERROR_SUCCESS {
            return Err(format!("{key}: {r:?}"));
        }
        let w = util::wide(value);
        let bytes = unsafe { std::slice::from_raw_parts(w.as_ptr() as *const u8, w.len() * 2) };
        let r = unsafe { RegSetValueExW(h, PCWSTR::null(), None, REG_SZ, Some(bytes)) };
        unsafe {
            let _ = RegCloseKey(h);
        }
        if r != ERROR_SUCCESS {
            return Err(format!("{key}: {r:?}"));
        }
        Ok(())
    }

    /// Register the host for Chrome and Edge (current user).
    pub fn connect() -> Result<(), String> {
        let exe = exe()?;
        let path = write_manifest(&exe)?;
        let path = path.display().to_string();
        for (_, key) in REG_KEYS {
            set_default(key, &path)?;
        }
        Ok(())
    }

    /// Remove the registration (keys and manifest). Missing pieces are fine.
    pub fn disconnect() {
        for (_, key) in REG_KEYS {
            let k = util::wide(key);
            unsafe {
                let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()));
            }
        }
        let _ = std::fs::remove_file(manifest_path());
    }

    /// Browsers whose key points at our manifest.
    pub fn connected_browsers() -> Vec<&'static str> {
        let m = manifest_path();
        REG_KEYS.iter().filter(|(_, key)| util::reg_string(HKEY_CURRENT_USER, key, "").is_some_and(|v| same_path(&v, &m))).map(|(b, _)| *b).collect()
    }

    /// Registered for at least one browser.
    pub fn is_connected() -> bool {
        !connected_browsers().is_empty()
    }

    /// Kinora moved / was updated: rewrite the manifest when the registration exists but points
    /// at another exe. Never creates a registration.
    pub fn maintain() {
        if !is_connected() {
            return;
        }
        let Ok(exe) = exe() else { return };
        let current = util::read_text(&manifest_path()).unwrap_or_default();
        if !manifest_matches(&current, &exe) {
            if let Err(e) = write_manifest(&exe) {
                util::log(format!("bridge: could not refresh the host manifest: {e}"));
            }
        }
    }
}

#[cfg(windows)]
pub use win::{connect, connected_browsers, disconnect, is_connected, maintain};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_shape() {
        let exe = Path::new(r"C:\Program Files\Kinora\kinora.exe");
        let v = manifest_json(exe);
        assert_eq!(v["name"], HOST_NAME);
        assert_eq!(v["type"], "stdio");
        assert_eq!(v["path"], r"C:\Program Files\Kinora\kinora.exe");
        let origins = v["allowed_origins"].as_array().unwrap();
        assert_eq!(origins.len(), 1);
        let o = origins[0].as_str().unwrap();
        // Chrome requires the exact "chrome-extension://<32 a-p>/" form (no wildcards).
        let id = o.strip_prefix("chrome-extension://").and_then(|r| r.strip_suffix('/')).unwrap();
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|b| (b'a'..=b'p').contains(&b)));
        // Chrome's host name rules: lower-case letters, digits, dots, underscores.
        assert!(HOST_NAME.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'_'));
        let text = serde_json::to_string_pretty(&v).unwrap();
        assert!(manifest_matches(&text, exe));
        assert!(manifest_matches(&format!("\u{feff}{text}"), exe));
        assert!(!manifest_matches(&text, Path::new(r"D:\old\kinora.exe")));
        assert!(!manifest_matches("{", exe));
    }

    #[test]
    fn paths_and_keys() {
        let data = Path::new(r"C:\Users\u\AppData\Roaming\Kinora");
        assert_eq!(manifest_path_in(data), PathBuf::from(r"C:\Users\u\AppData\Roaming\Kinora\bridge\com.kinora.bridge.json"));
        assert_eq!(REG_KEYS[0].1, r"Software\Google\Chrome\NativeMessagingHosts\com.kinora.bridge");
        assert_eq!(REG_KEYS[1].1, r"Software\Microsoft\Edge\NativeMessagingHosts\com.kinora.bridge");
        for (_, k) in REG_KEYS {
            assert!(k.ends_with(&format!(r"\NativeMessagingHosts\{HOST_NAME}")));
        }
        assert!(same_path(r" c:\users\u\appdata\roaming\kinora\bridge\com.kinora.bridge.json ", &manifest_path_in(data)));
    }
}
