//! Volume / mute OSD (`IAudioEndpointVolumeCallback`, event driven) and default output device
//! notices (`IMMNotificationClient`).
//!
//! COM callbacks arrive on audio threads: they only copy their data and `runtime::post` it to
//! the shell thread, guarded by a generation counter so a late callback after `stop()` is
//! ignored. The COM objects themselves live on the shell thread inside [`Volume`].

use std::sync::atomic::{AtomicU32, Ordering};

use kinora_shell_core::gfx::Align;
use kinora_shell_core::runtime::{self, TimerId};
use kinora_shell_core::{settings, tr, util};
use windows::core::{implement, Result, GUID, PCWSTR};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::Endpoints::{IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl};
use windows::Win32::Media::Audio::{
    eMultimedia, eRender, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl,
    MMDeviceEnumerator, AUDIO_VOLUME_NOTIFICATION_DATA, DEVICE_STATE,
};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PROPVARIANT};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};
use windows::Win32::System::Variant::{VT_LPWSTR, VT_UI4};

use crate::island::with;
use crate::view::*;

const PKEY_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };
const PKEY_FORM_FACTOR: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x1da5d803_d492_4edd_8c23_e0c0ffee7f0e), pid: 0 };
/// Event context marking volume changes made by our own slider (no OSD pop for those).
const OUR_CTX: GUID = GUID::from_u128(0x6c1f0a52_4f0e_4d2b_9a61_2e550b7d13a4);

static GEN: AtomicU32 = AtomicU32::new(0);

#[implement(IAudioEndpointVolumeCallback)]
struct VolumeCb {
    gen: u32,
}

impl IAudioEndpointVolumeCallback_Impl for VolumeCb_Impl {
    fn OnNotify(&self, p: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        if p.is_null() {
            return Ok(());
        }
        // SAFETY: valid for the duration of the call (audio service contract).
        let d = unsafe { &*p };
        let (v, m, ours, gen) = (d.fMasterVolume, d.bMuted.as_bool(), d.guidEventContext == OUR_CTX, self.gen);
        runtime::post(move || {
            if GEN.load(Ordering::SeqCst) == gen {
                with(move |n, c| n.acts.volume.on_volume(c, v, m, ours));
            }
        });
        Ok(())
    }
}

#[implement(IMMNotificationClient)]
struct DeviceCb {
    gen: u32,
}

impl IMMNotificationClient_Impl for DeviceCb_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> Result<()> {
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> Result<()> {
        if flow == eRender && role == eMultimedia {
            let gen = self.gen;
            runtime::post(move || {
                if GEN.load(Ordering::SeqCst) == gen {
                    with(|n, _| n.acts.volume.schedule_bind());
                }
            });
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

/// Volume OSD state + audio COM objects (shell thread).
#[derive(Default)]
pub struct Volume {
    started: bool,
    enumerator: Option<IMMDeviceEnumerator>,
    ep: Option<IAudioEndpointVolume>,
    vcb: Option<IAudioEndpointVolumeCallback>,
    dcb: Option<IMMNotificationClient>,
    vol: f32,
    mute: bool,
    dev_name: String,
    dev_id: String,
    headphones: bool,
    until: f64,
    hide_t: TimerId,
    bind_t: TimerId,
}

fn prop_string(pv: &PROPVARIANT) -> Option<String> {
    unsafe {
        let inner = &pv.Anonymous.Anonymous;
        if inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null() {
            return inner.Anonymous.pwszVal.to_string().ok();
        }
    }
    None
}

fn prop_u32(pv: &PROPVARIANT) -> Option<u32> {
    unsafe {
        let inner = &pv.Anonymous.Anonymous;
        (inner.vt == VT_UI4).then(|| inner.Anonymous.ulVal)
    }
}

/// (id, friendly name, headphones?) of a device.
fn describe(dev: &IMMDevice) -> (String, String, bool) {
    let mut id = String::new();
    unsafe {
        if let Ok(p) = dev.GetId() {
            id = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
        }
    }
    let (mut name, mut phones) = (String::new(), false);
    if let Ok(ps) = unsafe { dev.OpenPropertyStore(STGM_READ) } {
        unsafe {
            if let Ok(mut pv) = ps.GetValue(&PKEY_FRIENDLY_NAME) {
                name = prop_string(&pv).unwrap_or_default();
                let _ = PropVariantClear(&mut pv);
            }
            if let Ok(mut pv) = ps.GetValue(&PKEY_FORM_FACTOR) {
                // 3 = Headphones, 5 = Headset
                phones = matches!(prop_u32(&pv), Some(3) | Some(5));
                let _ = PropVariantClear(&mut pv);
            }
        }
    }
    (id, name, phones)
}

impl Volume {
    pub fn start(&mut self) {
        if self.started {
            return;
        }
        let e: IMMDeviceEnumerator = match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
            Ok(e) => e,
            Err(err) => {
                util::log(format!("notch: no MMDeviceEnumerator ({err})"));
                return;
            }
        };
        let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
        self.started = true;
        let vcb: IAudioEndpointVolumeCallback = VolumeCb { gen }.into();
        let dcb: IMMNotificationClient = DeviceCb { gen }.into();
        if let Err(err) = unsafe { e.RegisterEndpointNotificationCallback(&dcb) } {
            util::log(format!("notch: device notifications unavailable ({err})"));
        }
        self.enumerator = Some(e);
        self.vcb = Some(vcb);
        self.dcb = Some(dcb);
        self.bind(None);
    }

    pub fn stop(&mut self) {
        if !self.started {
            return;
        }
        self.started = false;
        GEN.fetch_add(1, Ordering::SeqCst);
        runtime::cancel(std::mem::take(&mut self.hide_t));
        runtime::cancel(std::mem::take(&mut self.bind_t));
        unsafe {
            if let (Some(ep), Some(cb)) = (&self.ep, &self.vcb) {
                let _ = ep.UnregisterControlChangeNotify(cb);
            }
            if let (Some(e), Some(cb)) = (&self.enumerator, &self.dcb) {
                let _ = e.UnregisterEndpointNotificationCallback(cb);
            }
        }
        self.ep = None;
        self.enumerator = None;
        self.vcb = None;
        self.dcb = None;
        self.until = 0.0;
        self.dev_id.clear();
    }

    /// (Re)bind to the default output device. `c` set → announce a change with a toast.
    fn bind(&mut self, c: Option<&mut Ctl>) {
        unsafe {
            if let (Some(ep), Some(cb)) = (&self.ep, &self.vcb) {
                let _ = ep.UnregisterControlChangeNotify(cb);
            }
        }
        self.ep = None;
        let Some(dev) = self.enumerator.as_ref().and_then(|e| unsafe { e.GetDefaultAudioEndpoint(eRender, eMultimedia) }.ok()) else {
            self.dev_name.clear();
            self.dev_id.clear();
            return;
        };
        if let Ok(ep) = unsafe { dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) } {
            unsafe {
                if let Some(cb) = &self.vcb {
                    let _ = ep.RegisterControlChangeNotify(cb);
                }
                if let Ok(v) = ep.GetMasterVolumeLevelScalar() {
                    self.vol = v;
                }
                if let Ok(m) = ep.GetMute() {
                    self.mute = m.as_bool();
                }
            }
            self.ep = Some(ep);
        }
        let (id, name, phones) = describe(&dev);
        let changed = id != self.dev_id;
        self.dev_id = id;
        self.dev_name = name.clone();
        self.headphones = phones;
        if let Some(c) = c {
            if changed && settings::get_bool("notch.devices", true) {
                if phones {
                    c.toast(ToastReq::new("\u{E7F6}", tr("Headphones connected"), name, 2600, false));
                } else {
                    c.toast(ToastReq::new("\u{E7F5}", tr("Audio output changed"), name, 2600, false));
                }
            }
            c.redraw();
        }
    }

    /// Windows fires several default-device notifications in a row: coalesce them.
    fn schedule_bind(&mut self) {
        runtime::cancel(self.bind_t);
        self.bind_t = runtime::after(250, || {
            with(|n, c| {
                n.acts.volume.bind_t = TimerId(0);
                if n.acts.volume.started {
                    n.acts.volume.bind(Some(c));
                }
            })
        });
    }

    fn on_volume(&mut self, c: &mut Ctl, v: f32, m: bool, ours: bool) {
        self.vol = v;
        self.mute = m;
        if !settings::get_bool("notch.volume", true) {
            return;
        }
        if ours {
            c.redraw();
            return;
        }
        self.pop(c, 1.6);
    }

    fn pop(&mut self, c: &mut Ctl, secs: f64) {
        self.until = self.until.max(util::now() + secs);
        runtime::cancel(self.hide_t);
        self.hide_t = runtime::after((secs * 1000.0) as u32 + 30, || {
            with(|n, c| {
                n.acts.volume.hide_t = TimerId(0);
                n.acts.volume.expire(c);
            })
        });
        c.update();
        c.redraw();
    }

    fn expire(&mut self, c: &mut Ctl) {
        // Stay while the user is interacting with the expanded OSD.
        if c.is_showing(Act::Volume) && c.expanded {
            self.pop(c, 1.2);
            return;
        }
        self.until = 0.0;
        c.update();
    }

    fn glyph(&self) -> &'static str {
        if self.mute || self.vol <= 0.001 {
            "\u{E74F}"
        } else if self.vol < 0.34 {
            "\u{E993}"
        } else if self.vol < 0.67 {
            "\u{E994}"
        } else {
            "\u{E995}"
        }
    }

    fn set_volume(&mut self, c: &mut Ctl, f: f32) {
        let f = f.clamp(0.0, 1.0);
        self.vol = f;
        if let Some(ep) = &self.ep {
            unsafe {
                let _ = ep.SetMasterVolumeLevelScalar(f, &OUR_CTX);
                if self.mute && f > 0.0 {
                    let _ = ep.SetMute(false, &OUR_CTX);
                    self.mute = false;
                }
            }
        }
        self.pop(c, 1.5);
    }

    fn pct(&self) -> i32 {
        (self.vol * 100.0).round() as i32
    }
}

impl Activity for Volume {
    fn active(&self) -> bool {
        self.started && settings::get_bool("notch.volume", true) && util::now() < self.until
    }
    fn urgency(&self) -> i32 {
        URG_OSD
    }
    fn cyclable(&self) -> bool {
        false
    }
    fn compact_width(&self) -> f32 {
        236.0
    }
    fn paint_compact(&mut self, v: &mut View, r: Rect, a: f32) {
        let fg = v.fg(a);
        v.icon(self.glyph(), v.mir(rc(r.left, r.top, r.left + 22.0, r.bottom), r), fg, 14.0);
        let cy = (r.top + r.bottom) / 2.0;
        let bar = rc(r.right - 110.0, cy - 2.5, r.right - 34.0, cy + 2.5);
        let track = v.fill(a * 1.5);
        v.fill_round(v.mir(bar, r), 2.5, track);
        let w = (bar.right - bar.left) * if self.mute { 0.0 } else { self.vol };
        if w > 0.5 {
            v.fill_round(v.mir(rc(bar.left, bar.top, bar.left + w, bar.bottom), r), 2.5, fg);
        }
        let col = if self.mute { v.faint(a) } else { v.dim(a) };
        v.label_ex(&self.pct().to_string(), v.mir(rc(r.right - 30.0, r.top, r.right, r.bottom), r), col, 12.0, false, Align::Trailing, false);
    }
    fn expanded_size(&self) -> (f32, f32) {
        (352.0, 94.0)
    }
    fn paint_expanded(&mut self, v: &mut View, r: Rect, a: f32) {
        let y = r.top + 2.0;
        v.button(2, v.mir(rc(r.left, y, r.left + 34.0, y + 34.0), r), self.glyph(), 15.0, a, true);
        let white = v.fg(1.0);
        v.slider(1, v.mir(rc(r.left + 46.0, y + 4.0, r.right - 48.0, y + 30.0), r), if self.mute { 0.0 } else { self.vol }, a, white);
        let dc = v.dim(a);
        v.label_ex(&format!("{}%", self.pct()), v.mir(rc(r.right - 44.0, y, r.right, y + 34.0), r), dc, 13.0, true, Align::Trailing, false);
        let y2 = y + 42.0;
        let fc = v.faint(a);
        v.icon(if self.headphones { "\u{E7F6}" } else { "\u{E7F5}" }, v.mir(rc(r.left + 8.0, y2, r.left + 26.0, y2 + 20.0), r), fc, 11.0);
        let name = if self.dev_name.is_empty() { tr("No output device") } else { self.dev_name.clone() };
        v.label(&name, v.mir(rc(r.left + 32.0, y2, r.right, y2 + 20.0), r), fc, 11.0);
    }
    fn on_slider(&mut self, c: &mut Ctl, id: i32, frac: f32, _done: bool) {
        if id == 1 {
            self.set_volume(c, frac);
        }
    }
    fn on_action(&mut self, c: &mut Ctl, id: i32) {
        if id == 2 {
            if let Some(ep) = &self.ep {
                self.mute = !self.mute;
                unsafe {
                    let _ = ep.SetMute(self.mute, &OUR_CTX);
                }
                self.pop(c, 1.5);
            }
        }
    }
    fn on_wheel(&mut self, c: &mut Ctl, _id: i32, d: f32) -> bool {
        self.set_volume(c, self.vol + d * 0.02);
        true
    }
}
