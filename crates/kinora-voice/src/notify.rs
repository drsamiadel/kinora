//! COM notification sinks. Core Audio calls them on its own threads, so they only flip an
//! atomic "pending" flag and [`runtime::post`] the real work to the shell thread (coalesced:
//! a volume drag or the three per-role default-device notifications become one post).

#![allow(non_snake_case)]

use std::sync::atomic::{AtomicBool, Ordering};

use kinora_shell_core::runtime;
use windows::core::{implement, Result, PCWSTR};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::Endpoints::{IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl};
use windows::Win32::Media::Audio::{
    eCapture, EDataFlow, ERole, IMMNotificationClient, IMMNotificationClient_Impl, AUDIO_VOLUME_NOTIFICATION_DATA, DEVICE_STATE,
};

use crate::com::EVENT_CONTEXT;

static VOLUME_PENDING: AtomicBool = AtomicBool::new(false);
static DEVICES_PENDING: AtomicBool = AtomicBool::new(false);

/// Called by the shell-thread handler before it reads the new state.
pub(crate) fn volume_handled() {
    VOLUME_PENDING.store(false, Ordering::SeqCst);
}

/// Called by the shell-thread handler before it rebinds.
pub(crate) fn devices_handled() {
    DEVICES_PENDING.store(false, Ordering::SeqCst);
}

/// Mute / volume changes of a watched capture endpoint (ours or another app's).
#[implement(IAudioEndpointVolumeCallback)]
pub(crate) struct VolumeWatch;

impl IAudioEndpointVolumeCallback_Impl for VolumeWatch_Impl {
    fn OnNotify(&self, data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        let ours = !data.is_null() && unsafe { (*data).guidEventContext } == EVENT_CONTEXT;
        crate::bump();
        if !VOLUME_PENDING.swap(true, Ordering::SeqCst) {
            runtime::post(move || crate::mic::on_endpoint_notify(ours));
        }
        Ok(())
    }
}

/// Endpoint added / removed / enabled / default changed.
#[implement(IMMNotificationClient)]
pub(crate) struct DeviceWatch;

fn devices_changed(capture_related: bool) {
    crate::bump();
    if capture_related && !DEVICES_PENDING.swap(true, Ordering::SeqCst) {
        runtime::post(crate::mic::on_devices_changed);
    }
}

impl IMMNotificationClient_Impl for DeviceWatch_Impl {
    fn OnDeviceStateChanged(&self, _id: &PCWSTR, _state: DEVICE_STATE) -> Result<()> {
        devices_changed(true);
        Ok(())
    }
    fn OnDeviceAdded(&self, _id: &PCWSTR) -> Result<()> {
        devices_changed(true);
        Ok(())
    }
    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> Result<()> {
        devices_changed(true);
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, _role: ERole, _id: &PCWSTR) -> Result<()> {
        devices_changed(flow == eCapture);
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _id: &PCWSTR, _key: &PROPERTYKEY) -> Result<()> {
        Ok(()) // fires constantly (levels, formats); names are re-read when the view refreshes
    }
}

/// Fresh sink objects.
pub(crate) fn volume_sink() -> IAudioEndpointVolumeCallback {
    VolumeWatch.into()
}

pub(crate) fn device_sink() -> IMMNotificationClient {
    DeviceWatch.into()
}
