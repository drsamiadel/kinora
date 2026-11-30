//! Windows **System Media Transport Controls** for "Listen in Kinora" (same approach as
//! `kinora_quran::smtc`): the Play/Pause, Next and Previous media keys control the player and
//! the Windows media flyout shows the title, channel, thumbnail and a seekable timeline.
//!
//! A desktop app gets its controls through `ISystemMediaTransportControlsInterop::GetForWindow`
//! on a hidden, never-shown tool window, owned by a small thread that also pumps its messages.
//! The thread starts the first time something plays. Button presses arrive on a WinRT worker
//! thread and go straight to the thread-safe [`crate::player()`]. When nothing plays the
//! controls are disabled, so the media keys go back to other apps.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::LazyLock;

use crossbeam_channel::{unbounded, Receiver, Sender};
use parking_lot::Mutex;

use crate::player::{Snapshot, State};

/// What the controls show.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    /// Nothing to control: disabled.
    #[default]
    Closed,
    /// Opening / buffering.
    Changing,
    /// Playing.
    Playing,
    /// Paused.
    Paused,
}

/// Plain data for the controls.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Info {
    /// Status.
    pub status: Status,
    /// Title.
    pub title: String,
    /// Channel (artist).
    pub artist: String,
    /// Thumbnail address.
    pub thumbnail: Option<String>,
    /// Length (s, 0 = unknown / live).
    pub duration: u64,
    /// Position (s), in 5 s steps (the flyout runs the clock in between).
    pub position: u64,
    /// Next / Previous do something.
    pub skip: bool,
}

/// Map a player snapshot to what the controls show.
pub fn info_from(s: &Snapshot) -> Info {
    let status = match s.state {
        State::Resolving => Status::Changing,
        State::Playing if s.buffering => Status::Changing,
        State::Playing => Status::Playing,
        State::Paused => Status::Paused,
        _ => Status::Closed,
    };
    if status == Status::Closed {
        return Info::default();
    }
    Info {
        status,
        title: s.title.clone(),
        artist: s.channel.clone(),
        thumbnail: s.thumbnail.clone(),
        duration: if s.live { 0 } else { s.duration.max(0.0) as u64 },
        position: (s.position.max(0.0) as u64) / 5 * 5,
        skip: !s.chapters.is_empty() || s.queue_len > 1 || !s.live,
    }
}

enum Thread {
    NotStarted,
    Running(Sender<Info>),
    Failed,
}

struct St {
    thread: Thread,
    sent: Info,
}

static STATE: LazyLock<Mutex<St>> = LazyLock::new(|| Mutex::new(St { thread: Thread::NotStarted, sent: Info::default() }));
static HWND_RAW: AtomicIsize = AtomicIsize::new(0);
const WM_WAKE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x52;

/// The player's visible state changed (engine thread). Cheap; never blocks.
pub fn update(s: &Snapshot) {
    if !kinora_shell_core::runtime::is_running() {
        return; // unit tests / no shell
    }
    let want = info_from(s);
    let mut st = STATE.lock();
    if want == st.sent {
        return;
    }
    if matches!(st.thread, Thread::NotStarted) {
        if want.status == Status::Closed {
            return;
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
        // SAFETY: posting to our own window (or a stale handle, which fails harmlessly).
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut _)), WM_WAKE, WPARAM(0), LPARAM(0));
        }
    }
}

fn start() -> Thread {
    let (tx, rx) = unbounded::<Info>();
    match std::thread::Builder::new().name("kinora-listen-smtc".into()).spawn(move || run(rx)) {
        Ok(_) => Thread::Running(tx),
        Err(e) => {
            log::warn!("listen: media controls thread: {e}");
            Thread::Failed
        }
    }
}

fn run(rx: Receiver<Info>) {
    use windows::core::{factory, w};
    use windows::Foundation::TypedEventHandler;
    use windows::Media::{
        PlaybackPositionChangeRequestedEventArgs as PosArgs, SystemMediaTransportControls, SystemMediaTransportControlsButton as Button,
        SystemMediaTransportControlsButtonPressedEventArgs as Pressed,
    };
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
        log::warn!("listen: media controls unavailable ({what}: {e})");
        STATE.lock().thread = Thread::Failed;
    };

    // SAFETY: Win32 / WinRT calls on this thread with valid arguments; the window lives as long
    // as the thread.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let inst = GetModuleHandleW(None).ok();
        let class = w!("KinoraListenMediaControls");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: inst.map(Into::into).unwrap_or_default(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        let hwnd = match CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class, w!("Kinora Listen"), WS_POPUP, 0, 0, 0, 0, None, None, inst.map(Into::into), None) {
            Ok(h) => h,
            Err(e) => return fail("window", e),
        };
        let controls: SystemMediaTransportControls = match factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>().and_then(|f| f.GetForWindow(hwnd)) {
            Ok(c) => c,
            Err(e) => return fail("GetForWindow", e),
        };
        let handler = TypedEventHandler::<SystemMediaTransportControls, Pressed>::new(|_, args| {
            if let Ok(b) = args.ok().and_then(|a| a.Button()) {
                let p = crate::player();
                match b {
                    Button::Play => p.resume(),
                    Button::Pause => p.pause(),
                    Button::Stop => p.close(),
                    Button::Next => p.next(),
                    Button::Previous => p.prev(),
                    Button::FastForward => p.skip(10.0),
                    Button::Rewind => p.skip(-10.0),
                    _ => {}
                }
            }
            Ok(())
        });
        if let Err(e) = controls.ButtonPressed(&handler) {
            return fail("ButtonPressed", e);
        }
        let seek = TypedEventHandler::<SystemMediaTransportControls, PosArgs>::new(|_, args| {
            if let Ok(t) = args.ok().and_then(|a| a.RequestedPlaybackPosition()) {
                crate::player().seek(t.Duration as f64 / 10_000_000.0);
            }
            Ok(())
        });
        let _ = controls.PlaybackPositionChangeRequested(&seek);
        HWND_RAW.store(hwnd.0 as isize, Ordering::Release);

        let mut last_thumb: Option<String> = None;
        let mut apply_pending = |rx: &Receiver<Info>| {
            if let Some(info) = rx.try_iter().last() {
                if let Err(e) = apply(&controls, &info, &mut last_thumb) {
                    log::warn!("listen: media controls update: {e}");
                }
            }
        };
        apply_pending(&rx);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            apply_pending(&rx);
        }
    }
}

fn span(secs: u64) -> windows::Foundation::TimeSpan {
    windows::Foundation::TimeSpan { Duration: secs as i64 * 10_000_000 }
}

fn apply(c: &windows::Media::SystemMediaTransportControls, i: &Info, last_thumb: &mut Option<String>) -> windows::core::Result<()> {
    use windows::core::HSTRING;
    use windows::Media::{MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControlsTimelineProperties};
    let d = c.DisplayUpdater()?;
    if i.status == Status::Closed {
        let _ = c.SetPlaybackStatus(MediaPlaybackStatus::Closed);
        let _ = d.ClearAll();
        let _ = d.Update();
        *last_thumb = None;
        return c.SetIsEnabled(false);
    }
    c.SetIsEnabled(true)?;
    c.SetIsPlayEnabled(true)?;
    c.SetIsPauseEnabled(true)?;
    c.SetIsStopEnabled(true)?;
    c.SetIsNextEnabled(i.skip)?;
    c.SetIsPreviousEnabled(i.skip)?;
    let _ = c.SetIsFastForwardEnabled(i.duration > 0);
    let _ = c.SetIsRewindEnabled(i.duration > 0);
    c.SetPlaybackStatus(match i.status {
        Status::Playing => MediaPlaybackStatus::Playing,
        Status::Paused => MediaPlaybackStatus::Paused,
        _ => MediaPlaybackStatus::Changing,
    })?;
    d.SetType(MediaPlaybackType::Music)?;
    let m = d.MusicProperties()?;
    m.SetTitle(&HSTRING::from(i.title.as_str()))?;
    m.SetArtist(&HSTRING::from(i.artist.as_str()))?;
    m.SetAlbumTitle(&HSTRING::from(kinora_shell_core::tr("Listen in Kinora")))?;
    if *last_thumb != i.thumbnail {
        *last_thumb = i.thumbnail.clone();
        if let Some(u) = &i.thumbnail {
            let r = windows::Foundation::Uri::CreateUri(&HSTRING::from(u.as_str())).and_then(|uri| windows::Storage::Streams::RandomAccessStreamReference::CreateFromUri(&uri));
            if let Ok(r) = r {
                let _ = d.SetThumbnail(&r);
            }
        }
    }
    d.Update()?;
    let tl = SystemMediaTransportControlsTimelineProperties::new()?;
    tl.SetStartTime(span(0))?;
    tl.SetMinSeekTime(span(0))?;
    tl.SetEndTime(span(i.duration))?;
    tl.SetMaxSeekTime(span(i.duration))?;
    tl.SetPosition(span(i.position.min(i.duration.max(i.position))))?;
    c.UpdateTimelineProperties(&tl)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_mapping() {
        let mut s = Snapshot { title: "T".into(), channel: "C".into(), duration: 125.0, position: 63.0, ..Default::default() };
        assert_eq!(info_from(&s), Info::default());
        s.state = State::Playing;
        let i = info_from(&s);
        assert_eq!((i.status, i.title.as_str(), i.artist.as_str(), i.duration, i.position), (Status::Playing, "T", "C", 125, 60));
        s.buffering = true;
        assert_eq!(info_from(&s).status, Status::Changing);
        s.state = State::Paused;
        assert_eq!(info_from(&s).status, Status::Paused);
        s.state = State::Ended;
        assert_eq!(info_from(&s).status, Status::Closed);
        // No shell in unit tests: nothing starts.
        s.state = State::Playing;
        update(&s);
        assert!(matches!(STATE.lock().thread, Thread::NotStarted));
    }
}
