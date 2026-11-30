//! Microphone mute on the shell thread: hotkey toggle, push-to-talk, external-change tracking,
//! the indicator, cues, the `"voice.micmute"` event and restoring Windows on stop.
//!
//! **Targets** = the endpoints the hotkey acts on: the default recording device (console role)
//! plus the default *communications* recording device when it differs (Discord / Teams use that
//! one), or every active microphone with `voice.muteAll`. The first target is the **primary**:
//! its state is "the mic state" shown everywhere.
//!
//! **Restore**: the first time Kinora changes an endpoint, its previous state is remembered.
//! `stop()` puts every remembered endpoint back (unless `voice.restoreOnExit` is off), and while
//! any differs a watchdog entry (`voice.mic` → `kinora.exe --voice-restore id=1;id=0`) covers a
//! crash. Push-to-talk presses never write the entry (no disk writes per key press).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use kinora_shell_core::hotkeys::{self, Combo, HotkeyId};
use kinora_shell_core::{runtime, services, settings, tr, util, watchdog};
use windows::Win32::Media::Audio::Endpoints::{IAudioEndpointVolume, IAudioEndpointVolumeCallback};
use windows::Win32::Media::Audio::{eCommunications, eConsole, IMMDeviceEnumerator, IMMNotificationClient};

use crate::com::{self, Flow};
use crate::{indicator, keys, notify, sound, MicStatus};

/// Watchdog restore-entry id.
pub(crate) const RESTORE_ID: &str = "voice.mic";

struct Target {
    id: String,
    name: String,
    vol: IAudioEndpointVolume,
    cb: IAudioEndpointVolumeCallback,
}

impl Drop for Target {
    fn drop(&mut self) {
        unsafe {
            let _ = self.vol.UnregisterControlChangeNotify(&self.cb);
        }
    }
}

struct Mic {
    en: IMMDeviceEnumerator,
    dev_cb: IMMNotificationClient,
    targets: Vec<Target>,
    /// Endpoint id → mute state before Kinora first changed it.
    original: BTreeMap<String, bool>,
    /// The state the user asked for last (hotkey, PTT arming, or an external change).
    want: Option<bool>,
    /// Push-to-talk configured: the mic rests muted.
    armed: bool,
    /// Currently unmuted by a held push-to-talk key.
    ptt_unmuted: bool,
    /// Last watchdog args written ("" = no entry).
    restore_args: String,
}

thread_local! {
    static MIC: RefCell<Option<Mic>> = const { RefCell::new(None) };
    static PTT_COMBO: Cell<Combo> = Cell::new(Combo::default());
    static PTT_HELD: Cell<bool> = const { Cell::new(false) };
    static PTT_LISTENER: Cell<Option<HotkeyId>> = const { Cell::new(None) };
    static EMITTED: Cell<Option<bool>> = const { Cell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Mic) -> R) -> Option<R> {
    MIC.with(|m| match m.try_borrow_mut() {
        Ok(mut m) => m.as_mut().map(f),
        Err(_) => {
            util::log("voice: mic state busy (re-entrant call ignored)");
            None
        }
    })
}

impl Mic {
    fn primary(&self) -> Option<&Target> {
        self.targets.first()
    }

    fn primary_muted(&self) -> Option<bool> {
        self.primary().and_then(|t| com::get_mute(&t.vol))
    }

    /// Re-resolve the target endpoints (keeps the callbacks of endpoints that stay).
    fn bind_targets(&mut self) {
        let mut ids: Vec<String> = vec![];
        let def = com::default_device(&self.en, Flow::Input, eConsole).map(|d| com::device_id(&d));
        if let Some(d) = def.filter(|s| !s.is_empty()) {
            ids.push(d);
        }
        if settings::get_bool(keys::MUTE_ALL, false) {
            for d in com::devices_with(&self.en, Flow::Input) {
                if !ids.contains(&d.id) {
                    ids.push(d.id);
                }
            }
        } else if let Some(c) = com::default_device(&self.en, Flow::Input, eCommunications).map(|d| com::device_id(&d)) {
            if !c.is_empty() && !ids.contains(&c) {
                ids.push(c);
            }
        }
        // Noise cancellation's physical microphone: the hotkey mutes it too.
        if let Some(src) = crate::denoise::source_id() {
            if !ids.contains(&src) {
                ids.push(src);
            }
        }
        let mut old = std::mem::take(&mut self.targets);
        for id in ids {
            if let Some(p) = old.iter().position(|t| t.id == id) {
                self.targets.push(old.remove(p));
                continue;
            }
            let Some(dev) = com::device_by_id(&self.en, &id) else { continue };
            let Some(vol) = com::endpoint_volume(&dev) else { continue };
            let cb = notify::volume_sink();
            unsafe {
                let _ = vol.RegisterControlChangeNotify(&cb);
            }
            self.targets.push(Target { name: com::device_name(&dev), id, vol, cb });
        }
        drop(old); // unregisters the callbacks of endpoints no longer targeted
    }

    /// Set every target to `muted`, remembering original states. Returns false if any failed.
    fn apply(&mut self, muted: bool) -> bool {
        let mut ok = true;
        for t in &self.targets {
            let cur = com::get_mute(&t.vol);
            if cur == Some(muted) {
                continue;
            }
            if let Some(c) = cur {
                self.original.entry(t.id.clone()).or_insert(c);
            }
            ok &= com::set_mute(&t.vol, muted);
        }
        ok
    }

    fn current_of(&self, id: &str) -> Option<bool> {
        match self.targets.iter().find(|t| t.id == id) {
            Some(t) => com::get_mute(&t.vol),
            None => com::device_by_id(&self.en, id).and_then(|d| com::endpoint_volume(&d)).and_then(|v| com::get_mute(&v)),
        }
    }

    /// Write / clear the watchdog entry so a crash puts changed endpoints back.
    fn update_watchdog(&mut self) {
        let mut diff = vec![];
        if settings::get_bool(keys::RESTORE_ON_EXIT, true) {
            for (id, orig) in &self.original {
                if self.current_of(id).is_some_and(|c| c != *orig) {
                    diff.push((id.clone(), *orig));
                }
            }
        }
        let args = restore_args(&diff);
        if args == self.restore_args {
            return;
        }
        if args.is_empty() {
            watchdog::clear_restore(RESTORE_ID);
        } else if let Ok(exe) = std::env::current_exe() {
            watchdog::set_restore(
                RESTORE_ID,
                watchdog::Restore::Command { exe: exe.display().to_string(), args: format!("{} {args}", crate::RESTORE_ARG) },
            );
        }
        self.restore_args = args;
    }
}

/// `id=1;id=0` (sorted, stable) for the watchdog command line.
pub(crate) fn restore_args(entries: &[(String, bool)]) -> String {
    entries.iter().map(|(id, m)| format!("{id}={}", if *m { 1 } else { 0 })).collect::<Vec<_>>().join(";")
}

/// Parse [`restore_args`] output (ignores junk).
pub(crate) fn parse_restore_args(s: &str) -> Vec<(String, bool)> {
    s.split(';')
        .filter_map(|p| {
            let (id, v) = p.trim().rsplit_once('=')?;
            let m = match v.trim() {
                "1" => true,
                "0" => false,
                _ => return None,
            };
            (!id.trim().is_empty()).then(|| (id.trim().to_owned(), m))
        })
        .collect()
}

// ---- lifecycle --------------------------------------------------------------------------------

pub(crate) fn start() {
    let Some(en) = com::enumerator() else {
        util::log("voice: MMDeviceEnumerator unavailable; mic tools disabled");
        return;
    };
    let dev_cb = notify::device_sink();
    unsafe {
        let _ = en.RegisterEndpointNotificationCallback(&dev_cb);
    }
    let mut m = Mic {
        en,
        dev_cb,
        targets: vec![],
        original: BTreeMap::new(),
        want: None,
        armed: false,
        ptt_unmuted: false,
        restore_args: String::new(),
    };
    m.bind_targets();
    m.want = m.primary_muted();
    MIC.with(|c| *c.borrow_mut() = Some(m));
    EMITTED.with(|e| e.set(None));
    apply_ptt_setting();
    sync();
    // Re-announce once every module (the notch) has started.
    runtime::defer(|| {
        EMITTED.with(|e| e.set(None));
        sync();
    });
}

pub(crate) fn stop() {
    if let Some(id) = PTT_LISTENER.with(|l| l.take()) {
        hotkeys::unlisten(id);
    }
    PTT_HELD.with(|h| h.set(false));
    PTT_COMBO.with(|c| c.set(Combo::default()));
    indicator::destroy();
    let taken = MIC.with(|c| c.try_borrow_mut().ok().and_then(|mut c| c.take()));
    if let Some(mut m) = taken {
        if settings::get_bool(keys::RESTORE_ON_EXIT, true) {
            for (id, orig) in std::mem::take(&mut m.original) {
                let done = match m.targets.iter().find(|t| t.id == id) {
                    Some(t) => com::get_mute(&t.vol) == Some(orig) || com::set_mute(&t.vol, orig),
                    None => com::endpoint_muted(&id) == Some(orig) || com::set_endpoint_muted(&id, orig),
                };
                if !done {
                    util::log(format!("voice: could not restore mute state of {id}"));
                }
            }
        }
        watchdog::clear_restore(RESTORE_ID);
        m.targets.clear();
        unsafe {
            let _ = m.en.UnregisterEndpointNotificationCallback(&m.dev_cb);
        }
    }
    *crate::STATUS.write() = MicStatus::default();
    crate::bump();
}

// ---- actions ----------------------------------------------------------------------------------

/// Hotkey / UI: toggle (`None`) or set the mute state of the targets.
pub(crate) fn set_muted(target: Option<bool>) {
    let r = with(|m| {
        let cur = m.primary_muted()?;
        let new = target.unwrap_or(!cur);
        m.want = Some(new);
        m.ptt_unmuted = false;
        if !m.apply(new) {
            util::log("voice: SetMute failed on a target");
        }
        m.update_watchdog();
        Some((cur, new))
    });
    match r {
        Some(Some((cur, new))) => {
            if cur != new && settings::get_bool(keys::SOUNDS, true) {
                sound::play(new);
            }
        }
        Some(None) => services::notch_toast("\u{E720}", &tr("Microphone"), &tr("No microphone found"), 0),
        None => {}
    }
    sync();
}

pub(crate) fn toggle() {
    set_muted(None);
}

fn ptt(down: bool) {
    with(|m| {
        if !m.armed {
            return;
        }
        if down {
            if m.primary_muted() == Some(true) {
                m.ptt_unmuted = true;
                m.apply(false);
            }
        } else if m.ptt_unmuted {
            m.ptt_unmuted = false;
            m.apply(true);
        }
    });
    sync();
}

/// Read `voice.pushToTalk`; arm (mute) or disarm (unmute) when it appears / disappears.
fn apply_ptt_setting() {
    let combo = Combo::parse(&settings::get_str(keys::PUSH_TO_TALK, ""));
    let valid = combo.vk != 0;
    PTT_COMBO.with(|c| c.set(if valid { combo } else { Combo::default() }));
    let has_listener = PTT_LISTENER.with(|l| l.get().is_some());
    if valid && !has_listener {
        let id = hotkeys::listen(|vk, down, _| {
            let combo = PTT_COMBO.with(Cell::get);
            let held = PTT_HELD.with(Cell::get);
            let (swallow, action, held2) = ptt_step(combo, held, vk, down, modifiers());
            PTT_HELD.with(|h| h.set(held2));
            if let Some(d) = action {
                runtime::defer(move || ptt(d));
            }
            swallow
        });
        PTT_LISTENER.with(|l| l.set(Some(id)));
    } else if !valid && has_listener {
        if let Some(id) = PTT_LISTENER.with(|l| l.take()) {
            hotkeys::unlisten(id);
        }
        PTT_HELD.with(|h| h.set(false));
    }
    with(|m| {
        if valid && !m.armed {
            m.armed = true;
            m.ptt_unmuted = false;
            m.want = Some(true);
            m.apply(true);
            m.update_watchdog();
        } else if !valid && m.armed {
            m.armed = false;
            m.ptt_unmuted = false;
            m.want = Some(false);
            m.apply(false);
            m.update_watchdog();
        }
    });
}

/// Modifier state as the keyboard hook sees it.
fn modifiers() -> Combo {
    let d = hotkeys::is_down;
    Combo {
        win: d(0x5B) || d(0x5C),
        ctrl: d(0xA2) || d(0xA3) || d(0x11),
        alt: d(0xA4) || d(0xA5) || d(0x12),
        shift: d(0xA0) || d(0xA1) || d(0x10),
        vk: 0,
    }
}

/// One key event for push-to-talk: `(swallow, Some(pressed?) to act, new held)`. Extra
/// modifiers are allowed (Shift while running, Ctrl while crouching…); auto-repeat is swallowed
/// without acting; the release acts even if the modifiers were released first.
pub(crate) fn ptt_step(combo: Combo, held: bool, vk: u32, down: bool, mods: Combo) -> (bool, Option<bool>, bool) {
    if combo.vk == 0 || vk != combo.vk {
        return (false, None, held);
    }
    if down {
        if held {
            return (true, None, true);
        }
        let ok = (!combo.ctrl || mods.ctrl) && (!combo.alt || mods.alt) && (!combo.shift || mods.shift) && (!combo.win || mods.win);
        if ok {
            (true, Some(true), true)
        } else {
            (false, None, false)
        }
    } else if held {
        (true, Some(false), false)
    } else {
        (false, None, false)
    }
}

// ---- events -----------------------------------------------------------------------------------

/// A watched endpoint's volume / mute changed (posted from the COM callback).
pub(crate) fn on_endpoint_notify(_ours: bool) {
    notify::volume_handled();
    with(|m| {
        if !m.ptt_unmuted {
            m.want = m.primary_muted();
        }
    });
    sync();
}

/// Capture endpoints added / removed / default changed: follow the new default and carry a
/// wanted "muted" over to it (privacy first).
pub(crate) fn on_devices_changed() {
    notify::devices_handled();
    with(|m| {
        m.bind_targets();
        let keep_muted = (m.want == Some(true) || m.armed) && !m.ptt_unmuted;
        if keep_muted && m.targets.iter().any(|t| com::get_mute(&t.vol) == Some(false)) {
            m.apply(true);
            m.update_watchdog();
        }
    });
    sync();
}

pub(crate) fn on_setting(key: &str) {
    let all = key == settings::ALL;
    if all || key == keys::PUSH_TO_TALK {
        apply_ptt_setting();
    }
    if all || key == keys::MUTE_ALL {
        with(|m| {
            m.bind_targets();
            if let Some(w) = m.want {
                if !m.ptt_unmuted {
                    m.apply(w);
                }
            }
            m.update_watchdog();
        });
    }
    if all || key == keys::RESTORE_ON_EXIT {
        with(|m| m.update_watchdog());
    }
    if all || key == keys::INDICATOR || key == keys::INDICATOR_CORNER || key == keys::INDICATOR_OVER_GAMES {
        indicator::refresh(crate::STATUS.read().muted);
    }
    sync();
}

/// Publish the primary state: shared status, `"voice.micmute"` event (on change), indicator.
fn sync() {
    let st = with(|m| {
        let muted = m.primary_muted();
        MicStatus {
            available: muted.is_some(),
            muted: muted.unwrap_or(false),
            device: m.primary().map(|t| t.name.clone()).unwrap_or_default(),
            push_to_talk: m.armed,
            talking: m.ptt_unmuted,
        }
    })
    .unwrap_or_default();
    let muted = st.available && st.muted;
    {
        let mut s = crate::STATUS.write();
        if *s != st {
            *s = st;
            crate::bump();
        }
    }
    if EMITTED.with(|e| e.get()) != Some(muted) {
        EMITTED.with(|e| e.set(Some(muted)));
        runtime::emit("voice.micmute", if muted { "1" } else { "0" });
    }
    indicator::set_muted(muted);
}

/// Body of `kinora.exe --voice-restore id=1;id=0` (run by the watchdog after a crash).
pub(crate) fn restore_cli(args: &str) -> i32 {
    let mut failed = 0;
    for (id, m) in parse_restore_args(args) {
        if com::endpoint_muted(&id) != Some(m) && !com::set_endpoint_muted(&id, m) {
            failed += 1;
        }
    }
    failed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_args_round_trip() {
        let e = vec![("{0.0.1.00000000}.{aa-bb}".to_owned(), true), ("{0.0.1.00000000}.{cc}".to_owned(), false)];
        let s = restore_args(&e);
        assert_eq!(s, "{0.0.1.00000000}.{aa-bb}=1;{0.0.1.00000000}.{cc}=0");
        assert_eq!(parse_restore_args(&s), e);
        assert!(parse_restore_args("").is_empty());
        assert!(parse_restore_args("x=2; =1;junk").is_empty());
    }

    #[test]
    fn push_to_talk_steps() {
        let combo = Combo::parse("Ctrl+F13");
        let none = Combo::default();
        let ctrl = Combo { ctrl: true, ..Default::default() };
        let ctrl_shift = Combo { ctrl: true, shift: true, ..Default::default() };
        let f13 = combo.vk;
        // Without Ctrl: passes through.
        assert_eq!(ptt_step(combo, false, f13, true, none), (false, None, false));
        // Press with Ctrl (extra Shift allowed): unmute, swallow.
        assert_eq!(ptt_step(combo, false, f13, true, ctrl_shift), (true, Some(true), true));
        // Auto-repeat: swallow, no action.
        assert_eq!(ptt_step(combo, true, f13, true, ctrl), (true, None, true));
        // Release even after Ctrl went up: mute again.
        assert_eq!(ptt_step(combo, true, f13, false, none), (true, Some(false), false));
        // Other keys untouched.
        assert_eq!(ptt_step(combo, true, 0x41, true, ctrl), (false, None, true));
        // Disabled combo.
        assert_eq!(ptt_step(Combo::default(), false, 0, true, none), (false, None, false));
    }
}
