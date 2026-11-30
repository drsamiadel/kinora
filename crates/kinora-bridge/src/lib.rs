//! # kinora-bridge
//!
//! Kinora ↔ browser: the companion extension in `browser-extension/` (Chrome / Edge, MV3) talks
//! to Kinora through Chrome's native messaging.
//!
//! ```text
//! extension ──stdin/stdout (4-byte LE length + JSON)──► kinora.exe chrome-extension://<id>/   (host, short-lived)
//!                                                          │ validates, starts Kinora if needed
//!                                                          ▼
//!                                   \\.\pipe\Kinora.Bridge (current user only) ──► running Kinora (handlers)
//! ```
//!
//! | Module | What |
//! |---|---|
//! | [`frame`] | native messaging framing, 1 MB host → browser limit |
//! | [`message`] | protocol v1, strict validation, answers |
//! | [`host`] | the native host loop (`--native-host`) |
//! | [`pipe`] | the per-user pipe: server in Kinora, client in the host |
//! | [`handlers`] | what Kinora does: downloads, OCR, screenshots, AI, notes, tasks, send to phone, config |
//! | [`config`] | the extension's settings (`browser.*`), config JSON, revision + long poll, focus state |
//! | [`usage`] | the extension's permission state and per-site time reports, weekly totals |
//! | [`register`] | host manifest + `HKCU\…\NativeMessagingHosts` (Connect / Disconnect) |
//! | [`extension`] | the extension's files, embedded, written for "Load unpacked" |
//! | [`module`] | Settings → Browser, pipe lifetime |
#![cfg(windows)]
#![warn(missing_docs)]

pub mod b64;
pub mod clipboard;
pub mod config;
pub mod extension;
pub mod frame;
pub mod handlers;
pub mod host;
pub mod message;
pub mod module;
pub mod pipe;
pub mod register;
pub mod usage;

use kinora_shell_core::Module;

/// Fixed id of the Kinora extension (from the public `key` in `browser-extension/manifest.json`).
pub const EXTENSION_ID: &str = "kdomdihjklacfklbjfhpjcbpgegdcbhf";
/// `kinora.exe --native-host [origin]`: run as the native messaging host.
pub const NATIVE_HOST_ARG: &str = "--native-host";

/// The native host command lines (`full` = every argument including the exe):
/// `kinora.exe --native-host [origin]` and `kinora.exe chrome-extension://<id>/ [--parent-window=…]`
/// (how Chrome / Edge start the host named in the manifest). `None` for any other command line.
pub fn cli(full: &[String]) -> Option<i32> {
    let first = full.get(1)?;
    if first == NATIVE_HOST_ARG {
        return Some(host::run(full.get(2).map(String::as_str).filter(|a| a.starts_with("chrome-extension://"))));
    }
    if first.starts_with("chrome-extension://") {
        return Some(host::run(Some(first)));
    }
    None
}

/// Shell-thread modules of this crate (started by the app inside `runtime::spawn_with`).
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(module::BridgeModule::default())]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_ignores_foreign_args() {
        assert_eq!(cli(&["kinora.exe".into()]), None);
        assert_eq!(cli(&["kinora.exe".into(), "--startup".into()]), None);
        assert_eq!(cli(&["kinora.exe".into(), r"C:\Videos\rec".into()]), None);
        // a foreign extension is refused before stdin is touched
        assert_eq!(cli(&["kinora.exe".into(), "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/".into(), "--parent-window=0".into()]), Some(3));
    }
}
