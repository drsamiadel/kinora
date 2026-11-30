//! Windows **System Media Transport Controls** for the recitation, so it behaves like any media
//! player: the Play/Pause, Next and Previous media keys (keyboard, mouse buttons, headsets)
//! control it, and the Windows media flyout (volume keys / quick settings) shows the surah and
//! reciter with working buttons.
//!
//! A desktop app gets its controls through `ISystemMediaTransportControlsInterop::GetForWindow`,
//! which needs a top-level window: one hidden, never-shown tool window on a small dedicated thread
//! (it also pumps that window's messages). The thread starts the first time something plays and
//! then lives with the process. [`update`] (engine thread) hands it a plain [`Info`]; button
//! presses arrive on a WinRT worker thread and go straight to the thread-safe [`player()`].
//!
//! When playback stops (or `quran.mediaControls` is off) the controls are disabled, so the media
//! keys go back to other apps.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::LazyLock;

use crossbeam_channel::{unbounded, Receiver, Sender};
use parking_lot::Mutex;

use crate::player::{player, PlayState, Snapshot};

/// What the controls show.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    /// Nothing to control: the controls are disabled.
    #[default]
    Closed,
    /// Loading a surah.
    Changing,
    /// Reciting.
    Playing,
    /// Paused (media Play resumes).
    Paused,
}

/// Plain data for the controls (built from a [`Snapshot`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Info {
    /// Playback status.
    pub status: Status,
    /// Surah name (title).
    pub title: String,
    /// Reciter (artist).
    pub artist: String,
    /// Current ayah (0 = basmala / unknown).
    pub ayah: u16,
    /// Ayahs in the surah.
    pub ayah_count: u16,
}

fn pick(arabic: bool, ar: &str, en: &str) -> String {
    let (first, second) = if arabic { (ar, en) } else { (en, ar) };
    if first.trim().is_empty() { second } else { first }.trim().to_owned()
}

/// Map a player snapshot to what the controls show (`arabic`: prefer Arabic names).
pub fn info_from(s: &Snapshot, arabic: bool) -> Info {
    let status = match s.state {
        PlayState::Stopped => Status::Closed,
        PlayState::Loading => Status::Changing,
        PlayState::Playing => Status::Playing,
        PlayState::Paused => Status::Paused,
    };
    if status == Status::Closed {
        return Info::default();
    }
    Info {
        status,
        title: pick(arabic, &s.surah_name_ar, &s.surah_name_en),
        artist: pick(arabic, &s.reciter_name_ar, &s.reciter_name),
        ayah: if s.basmala { 0 } else { s.ayah },
        ayah_count: s.ayah_count,
    }
}

fn enabled() -> bool {
    kinora_shell_core::settings::get_bool(crate::keys::MEDIA_CONTROLS, true)
}

enum Thread {
    NotStarted,
    Running(Sender<Info>),
    Failed,
}

struct State {
    thread: Thread,
    /// Last info from the player (before the setting is applied).
    last: Info,
    /// Last info handed to the thread.
    sent: Info,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State { thread: Thread::NotStarted, last: Info::default(), sent: Info::default() }));
/// The hidden window (0 until the thread created it); posting to it wakes the thread.
static HWND_RAW: AtomicIsize = AtomicIsize::new(0);
const WM_WAKE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x51;

/// The player's visible state changed (engine thread). Cheap; never blocks on the controls.
pub fn update(s: &Snapshot) {
    if !kinora_shell_core::runtime::is_running() {
        return; // unit tests / no shell: no system integration
    }
    let info = info_from(s, kinora_shell_core::i18n::rtl() || kinora_shell_core::i18n::code() == "ar");
    let mut st = STATE.lock();
    st.last = info;
    push(&mut st);
}

/// Re-apply after `quran.mediaControls` changed (any thread).
pub fn refresh() {
    let mut st = STATE.lock();
    push(&mut st);
}

fn push(st: &mut State) {
    let want = if enabled() { st.last.clone() } else { Info::default() };
    if want == st.sent {
        return;
    }
    if matches!(st.thread, Thread::NotStarted) {
        if want.status == Status::Closed {
            return; // nothing has played yet: don't create anything
        }
        st.thread = start();
    }
    if let Thread::Running(tx) = &st.thread {
        if tx.send(want.clone()).is_ok() {
            st.sent = want;
            wake();
        }
    }
}

fn wake() {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
    let h = HWND_RAW.load(Ordering::Acquire);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut _)), WM_WAKE, WPARAM(0), LPARAM(0));
        }
    }
}

fn start() -> Thread {
    let (tx, rx) = unbounded::<Info>();
    match std::thread::Builder::new().name("kinora-quran-smtc".into()).spawn(move || run(rx)) {
        Ok(_) => Thread::Running(tx),
        Err(e) => {
            log::warn!("quran: media controls thread: {e}");
            Thread::Failed
        }
    }
}

// ---- the controls thread ----------------------------------------------------------------------

#[cfg(windows)]
fn run(rx: Receiver<Info>) {
    use windows::core::{factory, w, HSTRING};
    use windows::Foundation::TypedEventHandler;
    use windows::Media::{SystemMediaTransportControls, SystemMediaTransportControlsButton as Button, SystemMediaTransportControlsButtonPressedEventArgs as Pressed};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW, TranslateMessage, MSG, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
    };

    unsafe extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(h, m, wp, lp) }
    }

    let fail = |what: &str, e: windows::core::Error| {
        log::warn!("quran: media controls unavailable ({what}: {e})");
        let mut st = STATE.lock();
        st.thread = Thread::Failed;
    };

    unsafe {
        // WinRT objects of this thread live in the MTA (like the notch's media worker).
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let inst = GetModuleHandleW(None).ok();
        let class = w!("KinoraQuranMediaControls");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: inst.map(Into::into).unwrap_or_default(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        // A real (top-level, unowned) window is required by GetForWindow; it is never shown.
        let hwnd = match CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class, w!("Kinora Quran"), WS_POPUP, 0, 0, 0, 0, None, None, inst.map(Into::into), None) {
            Ok(h) => h,
            Err(e) => return fail("window", e),
        };
        let controls: SystemMediaTransportControls = match factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>().and_then(|f| f.GetForWindow(hwnd)) {
            Ok(c) => c,
            Err(e) => return fail("GetForWindow", e),
        };
        let handler = TypedEventHandler::<SystemMediaTransportControls, Pressed>::new(|_, args| {
            if let Ok(b) = args.ok().and_then(|a| a.Button()) {
                let p = player();
                match b {
                    Button::Play => p.play(),
                    Button::Pause => p.pause(),
                    Button::Stop => p.stop(),
                    Button::Next => p.next(),
                    Button::Previous => p.prev(),
                    _ => {}
                }
            }
            Ok(())
        });
        if let Err(e) = controls.ButtonPressed(&handler) {
            return fail("ButtonPressed", e);
        }
        HWND_RAW.store(hwnd.0 as isize, Ordering::Release);

        let quran = HSTRING::from(kinora_shell_core::tr("Quran"));
        let apply_pending = |rx: &Receiver<Info>| {
            if let Some(info) = rx.try_iter().last() {
                if let Err(e) = apply(&controls, &info, &quran) {
                    log::warn!("quran: media controls update: {e}");
                }
            }
        };
        // Anything sent before the window existed.
        apply_pending(&rx);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            apply_pending(&rx);
        }
    }
}

#[cfg(windows)]
fn apply(c: &windows::Media::SystemMediaTransportControls, i: &Info, quran: &windows::core::HSTRING) -> windows::core::Result<()> {
    use windows::core::HSTRING;
    use windows::Media::{MediaPlaybackStatus, MediaPlaybackType};
    let d = c.DisplayUpdater()?;
    if i.status == Status::Closed {
        let _ = c.SetPlaybackStatus(MediaPlaybackStatus::Closed);
        let _ = d.ClearAll();
        let _ = d.Update();
        return c.SetIsEnabled(false);
    }
    c.SetIsEnabled(true)?;
    c.SetIsPlayEnabled(true)?;
    c.SetIsPauseEnabled(true)?;
    c.SetIsStopEnabled(true)?;
    c.SetIsNextEnabled(true)?;
    c.SetIsPreviousEnabled(true)?;
    c.SetPlaybackStatus(match i.status {
        Status::Playing => MediaPlaybackStatus::Playing,
        Status::Paused => MediaPlaybackStatus::Paused,
        _ => MediaPlaybackStatus::Changing,
    })?;
    d.SetType(MediaPlaybackType::Music)?;
    let m = d.MusicProperties()?;
    m.SetTitle(&HSTRING::from(i.title.as_str()))?;
    m.SetArtist(&HSTRING::from(i.artist.as_str()))?;
    m.SetAlbumArtist(&HSTRING::from(i.artist.as_str()))?;
    let album = if i.ayah > 0 && i.ayah_count > 0 {
        let ayah = kinora_shell_core::trf!("Ayah %s of %s", i.ayah, i.ayah_count);
        HSTRING::from(format!("{} \u{00B7} {ayah}", quran.to_string_lossy()))
    } else {
        quran.clone()
    };
    m.SetAlbumTitle(&album)?;
    d.Update()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(state: PlayState) -> Snapshot {
        Snapshot {
            state,
            surah: 1,
            surah_name_ar: "سُورَةُ ٱلْفَاتِحَةِ".into(),
            surah_name_en: "Al-Faatiha".into(),
            reciter_name: "Alafasy".into(),
            reciter_name_ar: "مشاري العفاسي".into(),
            ayah: 2,
            ayah_count: 7,
            ..Default::default()
        }
    }

    #[test]
    fn status_mapping() {
        assert_eq!(info_from(&snap(PlayState::Stopped), false), Info::default());
        assert_eq!(info_from(&snap(PlayState::Loading), false).status, Status::Changing);
        assert_eq!(info_from(&snap(PlayState::Playing), false).status, Status::Playing);
        assert_eq!(info_from(&snap(PlayState::Paused), false).status, Status::Paused);
    }

    #[test]
    fn names_follow_language_with_fallback() {
        let en = info_from(&snap(PlayState::Playing), false);
        assert_eq!((en.title.as_str(), en.artist.as_str(), en.ayah, en.ayah_count), ("Al-Faatiha", "Alafasy", 2, 7));
        let ar = info_from(&snap(PlayState::Playing), true);
        assert_eq!((ar.title.as_str(), ar.artist.as_str()), ("سُورَةُ ٱلْفَاتِحَةِ", "مشاري العفاسي"));
        let mut s = snap(PlayState::Playing);
        s.reciter_name_ar.clear();
        s.basmala = true;
        let i = info_from(&s, true);
        assert_eq!(i.artist, "Alafasy", "falls back to the other language");
        assert_eq!(i.ayah, 0, "basmala has no ayah number");
    }

    #[test]
    fn update_is_inert_without_the_shell() {
        // No runtime in unit tests: nothing is started.
        update(&snap(PlayState::Playing));
        assert!(matches!(STATE.lock().thread, Thread::NotStarted));
    }
}
