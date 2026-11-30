//! The undocumented `IPolicyConfig` interface of `PolicyConfigClient` — the only way to change
//! the **default** audio endpoint (what the Sound control panel, SoundSwitch, EarTrumpet and
//! AudioDeviceCmdlets use). Only the vtable order matters; parameters we never use are typed
//! as raw pointers.
//!
//! * `CLSID_PolicyConfigClient` `{870AF99C-171D-4F9E-AF0D-E63DF40C2BC9}` (Windows 7 → 11).
//! * `IPolicyConfig` `{F8679F50-850A-41CF-9C72-430F290290C8}` — Windows 7, 8, 10 and 11
//!   (still exported by `AudioSes.dll` on 24H2/25H2).
//! * `IPolicyConfigVista` `{568B9108-44BF-40B4-9006-86AFE5B5A620}` — fallback; its vtable has
//!   no `ResetDeviceFormat`.
#![allow(non_snake_case, clippy::upper_case_acronyms)]

use std::ffi::c_void;

use windows::core::{interface, IUnknown, IUnknown_Vtbl, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{eCommunications, eConsole, eMultimedia};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

use crate::com;

/// `CLSID_PolicyConfigClient`.
pub const CLSID_POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

/// `IPolicyConfig` (Windows 7 … 11).
#[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
pub unsafe trait IPolicyConfig: IUnknown {
    fn GetMixFormat(&self, id: PCWSTR, format: *mut *mut c_void) -> HRESULT;
    fn GetDeviceFormat(&self, id: PCWSTR, default: i32, format: *mut *mut c_void) -> HRESULT;
    fn ResetDeviceFormat(&self, id: PCWSTR) -> HRESULT;
    fn SetDeviceFormat(&self, id: PCWSTR, endpoint: *mut c_void, mix: *mut c_void) -> HRESULT;
    fn GetProcessingPeriod(&self, id: PCWSTR, default: i32, period: *mut i64, min: *mut i64) -> HRESULT;
    fn SetProcessingPeriod(&self, id: PCWSTR, period: *mut i64) -> HRESULT;
    fn GetShareMode(&self, id: PCWSTR, mode: *mut c_void) -> HRESULT;
    fn SetShareMode(&self, id: PCWSTR, mode: *mut c_void) -> HRESULT;
    fn GetPropertyValue(&self, id: PCWSTR, key: *const PROPERTYKEY, value: *mut c_void) -> HRESULT;
    fn SetPropertyValue(&self, id: PCWSTR, key: *const PROPERTYKEY, value: *mut c_void) -> HRESULT;
    fn SetDefaultEndpoint(&self, id: PCWSTR, role: i32) -> HRESULT;
    fn SetEndpointVisibility(&self, id: PCWSTR, visible: i32) -> HRESULT;
}

/// `IPolicyConfigVista` (fallback; same methods minus `ResetDeviceFormat`).
#[interface("568b9108-44bf-40b4-9006-86afe5b5a620")]
pub unsafe trait IPolicyConfigVista: IUnknown {
    fn GetMixFormat(&self, id: PCWSTR, format: *mut *mut c_void) -> HRESULT;
    fn GetDeviceFormat(&self, id: PCWSTR, default: i32, format: *mut *mut c_void) -> HRESULT;
    fn SetDeviceFormat(&self, id: PCWSTR, endpoint: *mut c_void, mix: *mut c_void) -> HRESULT;
    fn GetProcessingPeriod(&self, id: PCWSTR, default: i32, period: *mut i64, min: *mut i64) -> HRESULT;
    fn SetProcessingPeriod(&self, id: PCWSTR, period: *mut i64) -> HRESULT;
    fn GetShareMode(&self, id: PCWSTR, mode: *mut c_void) -> HRESULT;
    fn SetShareMode(&self, id: PCWSTR, mode: *mut c_void) -> HRESULT;
    fn GetPropertyValue(&self, id: PCWSTR, key: *const PROPERTYKEY, value: *mut c_void) -> HRESULT;
    fn SetPropertyValue(&self, id: PCWSTR, key: *const PROPERTYKEY, value: *mut c_void) -> HRESULT;
    fn SetDefaultEndpoint(&self, id: PCWSTR, role: i32) -> HRESULT;
    fn SetEndpointVisibility(&self, id: PCWSTR, visible: i32) -> HRESULT;
}

/// The three roles Windows keeps a default for. Setting all three is what the Sound control
/// panel's "Set as Default Device" + "Set as Default Communication Device" do together.
const ROLES: [i32; 3] = [eConsole.0, eMultimedia.0, eCommunications.0];

/// Make endpoint `id` the default device (playback or recording — the id says which) for every
/// role. Any thread (initialises COM if needed). Returns false if Windows refused.
pub fn set_default_endpoint(id: &str) -> bool {
    set_default_for_roles(id, &ROLES)
}

/// Make endpoint `id` the default **communications** device only (console / multimedia stay).
pub fn set_default_communications(id: &str) -> bool {
    set_default_for_roles(id, &[eCommunications.0])
}

fn set_default_for_roles(id: &str, roles: &[i32]) -> bool {
    com::ensure_com();
    let w = kinora_shell_core::util::wide(id);
    let pid = PCWSTR(w.as_ptr());
    unsafe {
        if let Ok(pc) = CoCreateInstance::<_, IPolicyConfig>(&CLSID_POLICY_CONFIG_CLIENT, None, CLSCTX_ALL) {
            let mut ok = true;
            for &r in roles {
                ok &= pc.SetDefaultEndpoint(pid, r).is_ok();
            }
            return ok;
        }
        if let Ok(pc) = CoCreateInstance::<_, IPolicyConfigVista>(&CLSID_POLICY_CONFIG_CLIENT, None, CLSCTX_ALL) {
            let mut ok = true;
            for &r in roles {
                ok &= pc.SetDefaultEndpoint(pid, r).is_ok();
            }
            return ok;
        }
    }
    kinora_shell_core::util::log("voice: PolicyConfigClient is not available");
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::Interface;

    #[test]
    fn well_known_ids() {
        assert_eq!(format!("{:?}", CLSID_POLICY_CONFIG_CLIENT), "870AF99C-171D-4F9E-AF0D-E63DF40C2BC9");
        assert_eq!(format!("{:?}", IPolicyConfig::IID), "F8679F50-850A-41CF-9C72-430F290290C8");
        assert_eq!(format!("{:?}", IPolicyConfigVista::IID), "568B9108-44BF-40B4-9006-86AFE5B5A620");
        assert_eq!(ROLES, [0, 1, 2]);
    }
}
