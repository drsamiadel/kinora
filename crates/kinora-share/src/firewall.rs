//! Windows Firewall: will the phone reach the share server? ([`state`] + [`verdict`]), and a
//! one-time **elevated helper** that adds (or removes) one narrowly scoped inbound rule:
//! program = this `kinora.exe`, TCP, remote = local subnet, **Private networks only**, named
//! [`RULE_NAME`].
//!
//! Adding a rule needs administrator rights, so the app runs itself elevated
//! (`kinora.exe --share-firewall add|add-public|remove|private <adapter>`, one UAC prompt)
//! through [`request`] / [`request_public`] / [`request_private`]. Nothing is changed without
//! the user's click; "Remove" deletes exactly the rule Kinora added.
//!
//! * `add` — the rule for **Private** networks only (the normal case).
//! * `add-public` — the same rule, also for **Public** networks: the explicit fallback when the
//!   user keeps the network Public (after a warning in the app). Still program-, TCP- and
//!   local-subnet-scoped.
//! * `private <guid>` — switch the network of that adapter to Private (Network List Manager,
//!   like Settings → Network → "Private network").

use std::path::{Path, PathBuf};

/// Name of the rule Kinora adds.
pub const RULE_NAME: &str = "Kinora - Send to phone";
/// Command-line flag of the elevated helper.
pub const ARG: &str = "--share-firewall";

/// What the firewall says, for the profile (Private or Public) of the network in use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FwState {
    /// Firewall on for this profile.
    pub enabled: bool,
    /// "Block all incoming connections" ticked for this profile.
    pub block_all: bool,
    /// Default inbound action is Block (Windows' default).
    pub default_block: bool,
    /// Kinora's own rule exists and is enabled.
    pub our_rule: bool,
    /// Some enabled inbound Allow rule for this exe covers this profile.
    pub allow_rule: bool,
    /// Some enabled inbound Block rule for this exe covers this profile (e.g. "Cancel" on the
    /// Windows prompt created one).
    pub block_rule: bool,
}

/// Can the phone connect?
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Inbound connections to Kinora are allowed.
    Open,
    /// Default-blocked and no rule: the phone will not get through without a rule.
    NeedsRule,
    /// A block rule (or "block all") stops Kinora.
    Blocked,
    /// Could not read the firewall settings.
    Unknown,
}

/// Decide from a state (pure).
pub fn verdict(s: Option<&FwState>) -> Verdict {
    let Some(s) = s else { return Verdict::Unknown };
    if !s.enabled {
        return Verdict::Open;
    }
    if s.block_all || s.block_rule {
        return Verdict::Blocked;
    }
    if s.allow_rule || s.our_rule || !s.default_block {
        return Verdict::Open;
    }
    Verdict::NeedsRule
}

/// Same program path? (case-insensitive, `\\?\` prefix and slashes normalised; Windows rules may
/// use environment variables like `%ProgramFiles%`, expanded by the caller.)
pub fn same_program(a: &str, b: &Path) -> bool {
    let norm = |s: &str| s.trim().trim_start_matches(r"\\?\").replace('/', "\\").to_ascii_lowercase();
    !a.trim().is_empty() && norm(a) == norm(&b.to_string_lossy())
}

/// This executable.
pub fn self_exe() -> PathBuf {
    std::env::current_exe().map(|p| PathBuf::from(p.to_string_lossy().trim_start_matches(r"\\?\"))).unwrap_or_default()
}

/// Elevated helper entry: `kinora.exe --share-firewall add|remove`. Exit 0 = done, 1 = failed,
/// 2 = bad arguments. `None` for other command lines.
pub fn cli(args: &[String]) -> Option<i32> {
    if args.get(1).map(String::as_str) != Some(ARG) {
        return None;
    }
    #[cfg(windows)]
    {
        let r = match (args.get(2).map(String::as_str), args.get(3)) {
            (Some("add"), _) => win::add_rule(&self_exe(), false),
            (Some("add-public"), _) => win::add_rule(&self_exe(), true),
            (Some("remove"), _) => win::remove_rule(),
            (Some("private"), Some(guid)) if valid_guid(guid) => crate::net::set_private(guid),
            _ => return Some(2),
        };
        if let Err(e) = &r {
            kinora_shell_core::util::log(format!("share: firewall helper: {e}"));
        }
        Some(if r.is_ok() { 0 } else { 1 })
    }
    #[cfg(not(windows))]
    Some(2)
}

/// An adapter GUID as passed on the helper's command line (hex digits and dashes, optional
/// braces): nothing else is accepted.
pub fn valid_guid(s: &str) -> bool {
    let g = s.trim_matches(|c| c == '{' || c == '}');
    g.len() == 36 && g.chars().all(|c| c.is_ascii_hexdigit() || c == '-') && g.matches('-').count() == 4
}

#[cfg(windows)]
pub use win::{has_our_rule, request, request_private, request_public, state};
#[cfg(not(windows))]
pub use other::{has_our_rule, request, request_private, request_public, state};

/// macOS / other systems: there is no rule to add. macOS's own firewall (when it is on) asks the
/// user once, the first time Kinora listens for connections.
#[cfg(not(windows))]
mod other {
    use super::FwState;
    const MSG: &str = "Not needed on this system: if the Mac's firewall is on, macOS asks once whether Kinora may accept connections.";
    pub fn state(_public: bool) -> Option<FwState> {
        None
    }
    pub fn has_our_rule() -> bool {
        false
    }
    pub fn request(_add: bool) -> Result<(), String> {
        Err(MSG.into())
    }
    pub fn request_public() -> Result<(), String> {
        Err(MSG.into())
    }
    pub fn request_private(_guid: &str) -> Result<(), String> {
        Err(MSG.into())
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::time::{Duration, Instant};
    use windows::core::{Interface, BSTR, PCWSTR};
    use windows::Win32::Foundation::{CloseHandle, VARIANT_TRUE, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::NetworkManagement::WindowsFirewall::*;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, IDispatch, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
    use windows::Win32::System::Ole::IEnumVARIANT;
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::System::Variant::{VariantClear, VARIANT, VT_DISPATCH};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    fn with_com<R>(f: impl FnOnce() -> R) -> R {
        // SAFETY: balanced when this call initialised COM.
        let ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        let r = f();
        if ok {
            unsafe { CoUninitialize() };
        }
        r
    }

    fn policy() -> Option<INetFwPolicy2> {
        // SAFETY: plain COM activation.
        unsafe { CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER).ok() }
    }

    fn expand(s: &str) -> String {
        // %ProgramFiles% etc. in rule paths.
        let mut out = s.to_owned();
        while let Some(a) = out.find('%') {
            let Some(b) = out[a + 1..].find('%') else { break };
            let var = &out[a + 1..a + 1 + b];
            let val = std::env::var(var).unwrap_or_default();
            if val.is_empty() {
                break;
            }
            out = format!("{}{}{}", &out[..a], val, &out[a + 2 + b..]);
        }
        out
    }

    /// Every rule (enumerated through `IEnumVARIANT`).
    fn rules(p: &INetFwPolicy2) -> Vec<INetFwRule> {
        let mut out = Vec::new();
        // SAFETY: COM calls; each fetched VARIANT is cleared after taking a reference.
        unsafe {
            let Ok(rules) = p.Rules() else { return out };
            let Ok(unk) = rules._NewEnum() else { return out };
            let Ok(en) = unk.cast::<IEnumVARIANT>() else { return out };
            loop {
                let mut v = [VARIANT::default()];
                let mut fetched = 0u32;
                let hr = en.Next(&mut v, &mut fetched);
                if hr.is_err() || fetched == 0 {
                    break;
                }
                if v[0].Anonymous.Anonymous.vt == VT_DISPATCH {
                    let d: Option<IDispatch> = (*v[0].Anonymous.Anonymous.Anonymous.pdispVal).clone();
                    if let Some(r) = d.and_then(|d| d.cast::<INetFwRule>().ok()) {
                        out.push(r);
                    }
                }
                let _ = VariantClear(&mut v[0]);
            }
        }
        out
    }

    /// Firewall state for Kinora on a Private (`public == false`) or Public network.
    pub fn state(public: bool) -> Option<FwState> {
        let exe = self_exe();
        let prof = if public { NET_FW_PROFILE2_PUBLIC } else { NET_FW_PROFILE2_PRIVATE };
        with_com(|| {
            let p = policy()?;
            // SAFETY: read-only COM queries.
            unsafe {
                let mut s = FwState {
                    enabled: p.get_FirewallEnabled(prof).ok()? == VARIANT_TRUE,
                    block_all: p.get_BlockAllInboundTraffic(prof).map(|b| b == VARIANT_TRUE).unwrap_or(false),
                    default_block: p.get_DefaultInboundAction(prof).map(|a| a == NET_FW_ACTION_BLOCK).unwrap_or(true),
                    ..Default::default()
                };
                for r in rules(&p) {
                    let app = r.ApplicationName().map(|b| b.to_string()).unwrap_or_default();
                    if !same_program(&expand(&app), &exe) {
                        continue;
                    }
                    let enabled = r.Enabled().map(|b| b == VARIANT_TRUE).unwrap_or(false);
                    let inbound = r.Direction().map(|d| d == NET_FW_RULE_DIR_IN).unwrap_or(false);
                    let profiles = r.Profiles().unwrap_or(0);
                    if !enabled || !inbound || profiles & prof.0 == 0 {
                        continue;
                    }
                    let proto = r.Protocol().unwrap_or(256);
                    if proto != 6 && proto != 256 {
                        continue; // UDP-only rules do not matter for HTTP
                    }
                    match r.Action() {
                        Ok(a) if a == NET_FW_ACTION_ALLOW => {
                            s.allow_rule = true;
                            if r.Name().map(|n| n.to_string()).unwrap_or_default() == RULE_NAME {
                                s.our_rule = true;
                            }
                        }
                        Ok(_) => s.block_rule = true,
                        Err(_) => {}
                    }
                }
                Some(s)
            }
        })
    }

    /// Does Kinora's own rule exist (any profile, enabled or not)? Cached for 5 s (Settings asks
    /// on every frame).
    pub fn has_our_rule() -> bool {
        use parking_lot::Mutex;
        static CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
        if let Some((t, v)) = *CACHE.lock() {
            if t.elapsed() < Duration::from_secs(5) {
                return v;
            }
        }
        let v = has_our_rule_now();
        *CACHE.lock() = Some((Instant::now(), v));
        v
    }

    fn has_our_rule_now() -> bool {
        with_com(|| {
            let Some(p) = policy() else { return false };
            // SAFETY: read-only COM query.
            unsafe { p.Rules().and_then(|r| r.Item(&BSTR::from(RULE_NAME))).is_ok() }
        })
    }

    /// Add the scoped rule (needs administrator rights): Private networks, plus Public ones
    /// when `public` (the explicit fallback).
    pub fn add_rule(exe: &Path, public: bool) -> Result<(), String> {
        let _ = remove_rule();
        with_com(|| {
            let p = policy().ok_or("firewall unavailable")?;
            // SAFETY: COM calls on a new rule object, then added to the policy.
            unsafe {
                let r: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER).map_err(|e| e.message())?;
                r.SetName(&BSTR::from(RULE_NAME)).map_err(|e| e.message())?;
                let _ = r.SetDescription(&BSTR::from("Lets phones on your private network download files Kinora shares (Send to phone). Added and removed by Kinora."));
                let _ = r.SetGrouping(&BSTR::from("Kinora"));
                r.SetApplicationName(&BSTR::from(exe.to_string_lossy().as_ref())).map_err(|e| e.message())?;
                r.SetProtocol(6).map_err(|e| e.message())?;
                // Only devices on the same subnet (the phone on the home Wi-Fi).
                let _ = r.SetRemoteAddresses(&BSTR::from("LocalSubnet"));
                r.SetDirection(NET_FW_RULE_DIR_IN).map_err(|e| e.message())?;
                r.SetAction(NET_FW_ACTION_ALLOW).map_err(|e| e.message())?;
                let profiles = if public { NET_FW_PROFILE2_PRIVATE.0 | NET_FW_PROFILE2_PUBLIC.0 } else { NET_FW_PROFILE2_PRIVATE.0 };
                r.SetProfiles(profiles).map_err(|e| e.message())?;
                r.SetEnabled(VARIANT_TRUE).map_err(|e| e.message())?;
                p.Rules().map_err(|e| e.message())?.Add(&r).map_err(|e| e.message())?;
            }
            Ok(())
        })
    }

    /// Remove every rule named [`RULE_NAME`] (needs administrator rights).
    pub fn remove_rule() -> Result<(), String> {
        with_com(|| {
            let p = policy().ok_or("firewall unavailable")?;
            // SAFETY: COM calls.
            unsafe {
                let rules = p.Rules().map_err(|e| e.message())?;
                let name = BSTR::from(RULE_NAME);
                for _ in 0..16 {
                    if rules.Item(&name).is_err() {
                        break;
                    }
                    rules.Remove(&name).map_err(|e| e.message())?;
                }
            }
            Ok(())
        })
    }

    /// Run the elevated helper (`add` or `remove`) and wait for it (worker thread: shows one UAC
    /// prompt). `Err` with an English message when declined or failed.
    pub fn request(add: bool) -> Result<(), String> {
        run_elevated(if add { "add" } else { "remove" })
    }

    /// Like [`request`] with `add`, the rule also covering **Public** networks (fallback after
    /// the app's warning).
    pub fn request_public() -> Result<(), String> {
        run_elevated("add-public")
    }

    /// Switch the network of adapter `guid` to Private (one UAC prompt; worker thread).
    pub fn request_private(guid: &str) -> Result<(), String> {
        if !valid_guid(guid) {
            return Err("This network was not found.".into());
        }
        run_elevated(&format!("private {guid}")).map_err(|e| {
            if e.starts_with("Windows Firewall") {
                "Windows could not change the network type.".into()
            } else {
                e
            }
        })
    }

    fn run_elevated(cmd: &str) -> Result<(), String> {
        let exe: Vec<u16> = self_exe().to_string_lossy().encode_utf16().chain([0]).collect();
        let args: Vec<u16> = format!("{ARG} {cmd}").encode_utf16().chain([0]).collect();
        let verb: Vec<u16> = "runas".encode_utf16().chain([0]).collect();
        let mut sei = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(exe.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        // SAFETY: strings outlive the call; the process handle is closed below.
        unsafe {
            if ShellExecuteExW(&mut sei).is_err() || sei.hProcess.is_invalid() {
                return Err("Administrator permission was not given.".into());
            }
            let t0 = Instant::now();
            let mut code = u32::MAX;
            loop {
                let w = WaitForSingleObject(sei.hProcess, 500);
                if w == WAIT_OBJECT_0 {
                    let _ = GetExitCodeProcess(sei.hProcess, &mut code);
                    break;
                }
                if w != WAIT_TIMEOUT || t0.elapsed() > Duration::from_secs(60) {
                    break;
                }
            }
            let _ = CloseHandle(sei.hProcess);
            if code == 0 {
                Ok(())
            } else {
                Err("Windows Firewall could not be changed.".into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdicts() {
        let base = FwState { enabled: true, default_block: true, ..Default::default() };
        assert_eq!(verdict(None), Verdict::Unknown);
        assert_eq!(verdict(Some(&FwState { enabled: false, ..base })), Verdict::Open);
        assert_eq!(verdict(Some(&base)), Verdict::NeedsRule);
        assert_eq!(verdict(Some(&FwState { allow_rule: true, ..base })), Verdict::Open);
        assert_eq!(verdict(Some(&FwState { our_rule: true, allow_rule: true, ..base })), Verdict::Open);
        // A block rule wins over an allow rule, like in Windows.
        assert_eq!(verdict(Some(&FwState { allow_rule: true, block_rule: true, ..base })), Verdict::Blocked);
        assert_eq!(verdict(Some(&FwState { allow_rule: true, block_all: true, ..base })), Verdict::Blocked);
        assert_eq!(verdict(Some(&FwState { default_block: false, ..base })), Verdict::Open);
    }

    #[test]
    fn program_match() {
        let exe = Path::new(r"C:\Apps\Kinora\kinora.exe");
        assert!(same_program(r"c:\apps\kinora\KINORA.EXE", exe));
        assert!(same_program(r"\\?\C:\Apps\Kinora\kinora.exe", exe));
        assert!(!same_program("", exe));
        assert!(!same_program(r"C:\Other\kinora.exe", exe));
    }

    /// Read-only queries against the real system must not fail hard.
    #[cfg(windows)]
    #[test]
    fn live_queries_are_harmless() {
        let s = state(false);
        let _ = verdict(s.as_ref());
        let _ = has_our_rule();
        for l in crate::net::adapters() {
            assert!(!l.ip.is_loopback());
        }
    }

    #[test]
    fn cli_ignores_other_args() {
        assert_eq!(cli(&["kinora.exe".into(), "--quit".into()]), None);
        assert_eq!(cli(&["kinora.exe".into(), ARG.into(), "bogus".into()]), Some(2));
        // "private" needs a well-formed adapter GUID (never runs anything else)
        assert_eq!(cli(&["kinora.exe".into(), ARG.into(), "private".into()]), Some(2));
        assert_eq!(cli(&["kinora.exe".into(), ARG.into(), "private".into(), "x; del *".into()]), Some(2));
    }

    #[test]
    fn guids() {
        assert!(valid_guid("4d36e972-e325-11ce-bfc1-08002be10318"));
        assert!(valid_guid("{4D36E972-E325-11CE-BFC1-08002BE10318}"));
        assert!(!valid_guid(""));
        assert!(!valid_guid("4d36e972-e325-11ce-bfc1-08002be1031"));
        assert!(!valid_guid("4d36e972-e325-11ce-bfc1-08002be1031g"));
        assert!(!valid_guid("4d36e972e32511cebfc108002be10318abcd"));
    }
}
