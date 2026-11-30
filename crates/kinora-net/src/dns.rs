//! DNS switcher: presets, the adapter's current servers, apply / revert through the elevated
//! helper, a journal of every change (`<data_dir>/net-dns-journal.json`) and the resolver cache
//! flush (`DnsFlushResolverCache`, user mode, no admin).
//!
//! Applying: [`apply`] reads the adapter's current *static* servers (`GetInterfaceDnsSettings`;
//! none = automatic / DHCP), writes a journal entry, then sets the new servers with
//! `SetInterfaceDnsSettings` (falls back to `netsh`) — in-process when Kinora is elevated,
//! otherwise through `kinora.exe --net-admin dns-set <luid> <v4> <v6>` (one UAC prompt).
//! [`revert`] puts back the "before" of the newest change of that adapter.

use std::net::IpAddr;
use std::sync::LazyLock;
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use windows::core::{GUID, PWSTR};
use windows::Win32::Foundation::NO_ERROR;
use windows::Win32::NetworkManagement::IpHelper::*;

use crate::adapters;
use crate::sys::{self, Elevated};
use crate::SIGNAL;

/// A DNS preset.
#[derive(Clone, Copy, Debug)]
pub struct Preset {
    /// Id stored in the journal.
    pub id: &'static str,
    /// Display name (brand names are not translated, "Automatic" is).
    pub name: &'static str,
    /// English hint.
    pub hint: &'static str,
    /// IPv4 servers (empty = automatic).
    pub v4: &'static [&'static str],
    /// IPv6 servers (empty = automatic).
    pub v6: &'static [&'static str],
}

/// Built-in presets ("custom" is handled separately).
pub const PRESETS: &[Preset] = &[
    Preset { id: "auto", name: "Automatic (DHCP)", hint: "The servers your router or provider hands out", v4: &[], v6: &[] },
    Preset { id: "cloudflare", name: "Cloudflare", hint: "Fast, privacy-focused", v4: &["1.1.1.1", "1.0.0.1"], v6: &["2606:4700:4700::1111", "2606:4700:4700::1001"] },
    Preset { id: "google", name: "Google", hint: "Google Public DNS", v4: &["8.8.8.8", "8.8.4.4"], v6: &["2001:4860:4860::8888", "2001:4860:4860::8844"] },
    Preset { id: "quad9", name: "Quad9", hint: "Blocks known malicious domains", v4: &["9.9.9.9", "149.112.112.112"], v6: &["2620:fe::fe", "2620:fe::9"] },
    Preset { id: "adguard", name: "AdGuard", hint: "Blocks ads and trackers", v4: &["94.140.14.14", "94.140.15.15"], v6: &["2a10:50c0::ad1:ff", "2a10:50c0::ad2:ff"] },
];

/// Servers of one family: `None` = automatic (DHCP / router advertisement).
pub type Servers = Option<Vec<String>>;

/// DNS configuration of an adapter.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    /// IPv4 servers.
    pub v4: Servers,
    /// IPv6 servers.
    pub v6: Servers,
}

impl Config {
    /// From a preset.
    pub fn from_preset(p: &Preset) -> Config {
        let list = |v: &[&str]| (!v.is_empty()).then(|| v.iter().map(|s| s.to_string()).collect());
        Config { v4: list(p.v4), v6: list(p.v6) }
    }

    /// Matching preset id ("custom" when static but not a preset).
    pub fn preset_id(&self) -> &'static str {
        PRESETS.iter().find(|p| Config::from_preset(p) == *self || (self.v6.is_none() && Config::from_preset(p).v4 == self.v4 && !p.v4.is_empty())).map(|p| p.id).unwrap_or(if self.v4.is_none() && self.v6.is_none() { "auto" } else { "custom" })
    }

    /// Short human text ("Automatic" / "1.1.1.1, 1.0.0.1"), English.
    pub fn describe(&self) -> String {
        match (&self.v4, &self.v6) {
            (None, None) => "Automatic".into(),
            (v4, v6) => {
                let mut parts = Vec::new();
                parts.push(v4.as_ref().map(|v| v.join(", ")).unwrap_or_else(|| "IPv4 automatic".into()));
                if let Some(v) = v6 {
                    parts.push(v.join(", "));
                }
                parts.join("  ·  ")
            }
        }
    }
}

/// Parse a server list typed by the user ("1.1.1.1, 9.9.9.9" / spaces / semicolons) for one
/// family. `Ok(None)` for an empty text.
pub fn parse_list(text: &str, v6: bool) -> Result<Servers, String> {
    let mut out = Vec::new();
    for s in text.split([',', ';', ' ', '\t']).map(str::trim).filter(|s| !s.is_empty()) {
        match s.parse::<IpAddr>() {
            Ok(IpAddr::V4(a)) if !v6 && !a.is_unspecified() && !a.is_multicast() => out.push(a.to_string()),
            Ok(IpAddr::V6(a)) if v6 && !a.is_unspecified() && !a.is_multicast() => out.push(a.to_string()),
            _ => return Err(s.to_owned()),
        }
    }
    if out.len() > 4 {
        out.truncate(4);
    }
    Ok((!out.is_empty()).then_some(out))
}

/// Command-line form of one family: `auto` or `a,b`.
pub fn to_arg(s: &Servers) -> String {
    match s {
        None => "auto".into(),
        Some(v) => v.join(","),
    }
}

/// Inverse of [`to_arg`] (validated).
pub fn from_arg(a: &str, v6: bool) -> Result<Servers, String> {
    if a == "auto" {
        Ok(None)
    } else {
        parse_list(a, v6).and_then(|s| if s.is_some() { Ok(s) } else { Err("empty".into()) })
    }
}

fn guid_of(luid: u64) -> Option<GUID> {
    let l = adapters::luid(luid);
    let mut g = GUID::zeroed();
    (unsafe { ConvertInterfaceLuidToGuid(&l, &mut g) } == NO_ERROR).then_some(g)
}

/// Static servers of one family of an adapter (`None` = automatic). Needs no admin.
fn read_family(luid: u64, v6: bool) -> Result<Servers, String> {
    let g = guid_of(luid).ok_or("adapter not found")?;
    let mut s = DNS_INTERFACE_SETTINGS { Version: DNS_INTERFACE_SETTINGS_VERSION1, Flags: if v6 { DNS_SETTING_IPV6 as u64 } else { 0 }, ..Default::default() };
    let r = unsafe { GetInterfaceDnsSettings(g, &mut s) };
    if r != NO_ERROR {
        return Err(format!("GetInterfaceDnsSettings {}", r.0));
    }
    let text = unsafe { sys::from_pwstr(s.NameServer.0) };
    unsafe { FreeInterfaceDnsSettings(&mut s) };
    let list: Vec<String> = text.split([',', ' ', ';']).map(str::trim).filter(|x| !x.is_empty()).map(str::to_owned).collect();
    Ok((!list.is_empty()).then_some(list))
}

/// The adapter's configured (static) DNS servers; automatic families are `None`.
pub fn current(luid: u64) -> Result<Config, String> {
    Ok(Config { v4: read_family(luid, false)?, v6: read_family(luid, true).unwrap_or(None) })
}

fn set_family(luid: u64, v6: bool, servers: &Servers) -> Result<(), String> {
    let g = guid_of(luid).ok_or("adapter not found")?;
    let mut text = sys::wide(servers.as_ref().map(|v| v.join(",")).unwrap_or_default());
    let mut flags = DNS_SETTING_NAMESERVER as u64;
    if v6 {
        flags |= DNS_SETTING_IPV6 as u64;
    }
    let s = DNS_INTERFACE_SETTINGS { Version: DNS_INTERFACE_SETTINGS_VERSION1, Flags: flags, NameServer: PWSTR(text.as_mut_ptr()), ..Default::default() };
    let r = unsafe { SetInterfaceDnsSettings(g, &s) };
    if r == NO_ERROR {
        Ok(())
    } else {
        Err(format!("SetInterfaceDnsSettings {}", r.0))
    }
}

fn netsh_family(luid: u64, v6: bool, servers: &Servers) -> Result<(), String> {
    let mut idx = 0u32;
    if unsafe { ConvertInterfaceLuidToIndex(&adapters::luid(luid), &mut idx) } != NO_ERROR {
        return Err("adapter not found".into());
    }
    let fam = if v6 { "ipv6" } else { "ipv4" };
    let netsh = sys::system32().join("netsh.exe");
    let run = |args: String| sys::run_hidden(&netsh, &args, Duration::from_secs(30)) == Some(0);
    let ok = match servers {
        None => run(format!("interface {fam} set dnsservers name={idx} source=dhcp")),
        Some(list) => {
            let mut ok = run(format!("interface {fam} set dnsservers name={idx} source=static address={} register=primary validate=no", list[0]));
            for (i, a) in list.iter().enumerate().skip(1) {
                ok &= run(format!("interface {fam} add dnsservers name={idx} address={a} index={} validate=no", i + 1));
            }
            ok
        }
    };
    if ok {
        Ok(())
    } else {
        Err("netsh failed".into())
    }
}

/// Set an adapter's DNS (must run elevated). `None` for a family = automatic.
pub fn set_now(luid: u64, cfg: &Config) -> Result<(), String> {
    for (v6, s) in [(false, &cfg.v4), (true, &cfg.v6)] {
        if set_family(luid, v6, s).is_err() {
            netsh_family(luid, v6, s)?;
        }
    }
    flush();
    Ok(())
}

/// Flush the DNS resolver cache (like `ipconfig /flushdns`; no admin needed).
pub fn flush() -> bool {
    use windows::core::{s, w};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    unsafe {
        let Ok(m) = LoadLibraryW(w!("dnsapi.dll")) else { return false };
        let Some(f) = GetProcAddress(m, s!("DnsFlushResolverCache")) else { return false };
        let f: unsafe extern "system" fn() -> i32 = std::mem::transmute(f);
        f() != 0
    }
}

// ---- journal ------------------------------------------------------------------------------------

/// One recorded change.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    /// Unix time (s).
    pub time: i64,
    /// Interface LUID.
    pub luid: u64,
    /// Adapter name at the time.
    pub adapter: String,
    /// Configuration before the change.
    pub before: Config,
    /// Configuration applied.
    pub after: Config,
    /// Undone with [`revert`].
    pub reverted: bool,
}

fn journal_path() -> std::path::PathBuf {
    kinora_shell_core::util::data_dir().join("net-dns-journal.json")
}

/// All recorded changes, oldest first.
pub fn journal() -> Vec<Change> {
    std::fs::read_to_string(journal_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save_journal(j: &[Change]) {
    if let Ok(t) = serde_json::to_string_pretty(j) {
        let _ = kinora_shell_core::util::write_atomic(&journal_path(), t.as_bytes());
    }
}

/// The newest change of this adapter that can still be reverted.
pub fn last_change(luid: u64) -> Option<Change> {
    journal().into_iter().rev().find(|c| c.luid == luid && !c.reverted)
}

// ---- view state -------------------------------------------------------------------------------

/// DNS tab state.
#[derive(Clone, Debug, Default)]
pub struct DnsState {
    /// An apply / revert is running.
    pub busy: bool,
    /// English status of the last action.
    pub status: String,
    /// The last action failed.
    pub failed: bool,
    /// (luid, configured servers) read for the selected adapter.
    pub current: Option<(u64, Config)>,
}

static STATE: LazyLock<Mutex<DnsState>> = LazyLock::new(|| Mutex::new(DnsState::default()));

/// Snapshot.
pub fn snapshot() -> DnsState {
    STATE.lock().clone()
}

/// Read the configured servers of an adapter in the background.
pub fn load(luid: u64) {
    sys::worker("kinora-net-dns-read", move || {
        let c = current(luid).unwrap_or_default();
        STATE.lock().current = Some((luid, c));
        SIGNAL.bump();
    });
}

fn run_set(luid: u64, cfg: &Config) -> Elevated {
    if sys::elevated() {
        return if set_now(luid, cfg).is_ok() { Elevated::Exit(0) } else { Elevated::Exit(1) };
    }
    let args = format!("--net-admin dns-set {luid} {} {}", to_arg(&cfg.v4), to_arg(&cfg.v6));
    sys::run_elevated_self(&args, Duration::from_secs(90))
}

fn finish(r: Elevated, ok_msg: &str) {
    let mut s = STATE.lock();
    s.busy = false;
    s.failed = !r.ok();
    s.status = match r {
        Elevated::Exit(0) => ok_msg.into(),
        Elevated::Declined => "Cancelled".into(),
        _ => "Could not change the DNS servers".into(),
    };
}

/// Apply `cfg` to adapter `luid` (journal first, then the elevated helper). Any thread.
pub fn apply(luid: u64, adapter: String, cfg: Config) {
    {
        let mut s = STATE.lock();
        if s.busy {
            return;
        }
        s.busy = true;
        s.status.clear();
    }
    SIGNAL.bump();
    sys::worker("kinora-net-dns-apply", move || {
        let before = current(luid).unwrap_or_default();
        let mut j = journal();
        j.push(Change { time: sys::unix_now(), luid, adapter, before, after: cfg.clone(), reverted: false });
        let at = j.len() - 1;
        save_journal(&j);
        let r = run_set(luid, &cfg);
        if !r.ok() {
            // nothing changed: drop the entry again
            let mut j = journal();
            if j.len() > at && j[at].luid == luid && j[at].after == cfg {
                j.remove(at);
                save_journal(&j);
            }
        }
        finish(r, "DNS servers changed");
        let c = current(luid).unwrap_or_default();
        STATE.lock().current = Some((luid, c));
        SIGNAL.bump();
    });
}

/// Undo the newest change of adapter `luid`. Any thread.
pub fn revert(luid: u64) {
    let Some(change) = last_change(luid) else { return };
    {
        let mut s = STATE.lock();
        if s.busy {
            return;
        }
        s.busy = true;
        s.status.clear();
    }
    SIGNAL.bump();
    sys::worker("kinora-net-dns-revert", move || {
        let r = run_set(luid, &change.before);
        if r.ok() {
            let mut j = journal();
            if let Some(e) = j.iter_mut().rev().find(|c| **c == change) {
                e.reverted = true;
            }
            save_journal(&j);
        }
        finish(r, "Previous DNS servers restored");
        let c = current(luid).unwrap_or_default();
        STATE.lock().current = Some((luid, c));
        SIGNAL.bump();
    });
}

/// Flush the cache from the UI (reports in the status line). Any thread.
pub fn flush_ui() {
    sys::worker("kinora-net-dns-flush", || {
        let ok = flush();
        let mut s = STATE.lock();
        s.failed = !ok;
        s.status = if ok { "DNS cache flushed".into() } else { "Could not flush the DNS cache".into() };
        drop(s);
        SIGNAL.bump();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_args() {
        assert_eq!(parse_list("1.1.1.1, 9.9.9.9", false).unwrap(), Some(vec!["1.1.1.1".to_string(), "9.9.9.9".to_string()]));
        assert_eq!(parse_list("  ", false).unwrap(), None);
        assert!(parse_list("1.1.1.1 nope", false).is_err());
        assert!(parse_list("2606:4700:4700::1111", false).is_err());
        assert!(parse_list("2606:4700:4700::1111", true).is_ok());
        assert!(parse_list("0.0.0.0", false).is_err());
        let c = Config::from_preset(&PRESETS[1]);
        assert_eq!(to_arg(&c.v4), "1.1.1.1,1.0.0.1");
        assert_eq!(from_arg(&to_arg(&c.v4), false).unwrap(), c.v4);
        assert_eq!(from_arg("auto", true).unwrap(), None);
        assert!(from_arg("1.1.1.1;rm -rf", false).is_err());
    }

    #[test]
    fn preset_detection() {
        assert_eq!(Config::default().preset_id(), "auto");
        assert_eq!(Config::from_preset(&PRESETS[2]).preset_id(), "google");
        let v4only = Config { v4: Some(vec!["9.9.9.9".into(), "149.112.112.112".into()]), v6: None };
        assert_eq!(v4only.preset_id(), "quad9");
        let custom = Config { v4: Some(vec!["10.0.0.53".into()]), v6: None };
        assert_eq!(custom.preset_id(), "custom");
        assert_eq!(Config::default().describe(), "Automatic");
    }

    #[test]
    fn reads_current_without_changing() {
        let l = adapters::list();
        if let Some(i) = adapters::active(&l) {
            assert!(current(l[i].luid).is_ok());
        }
    }
}
