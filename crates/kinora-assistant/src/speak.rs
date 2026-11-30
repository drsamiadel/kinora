//! "Read answers aloud" (off by default): Windows SAPI (`SpVoice`) on its own thread, an Arabic
//! voice for Arabic answers when one is installed. A new answer or [`stop`] interrupts the last.

use parking_lot::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;

static GEN: AtomicU64 = AtomicU64::new(0);
static TX: Mutex<Option<mpsc::Sender<(u64, String, bool)>>> = Mutex::new(None);

/// Speak `text` (any thread); `arabic` picks an Arabic voice when there is one.
pub fn say(text: &str, arabic: bool) {
    let g = GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let mut tx = TX.lock();
    if tx.is_none() {
        let (t, rx) = mpsc::channel::<(u64, String, bool)>();
        if std::thread::Builder::new().name("kinora-assistant-tts".into()).spawn(move || worker(rx)).is_err() {
            return;
        }
        *tx = Some(t);
    }
    if let Some(t) = tx.as_ref() {
        let _ = t.send((g, text.to_owned(), arabic));
    }
}

/// Stop speaking (any thread).
pub fn stop() {
    GEN.fetch_add(1, Ordering::SeqCst);
}

#[cfg(windows)]
fn worker(rx: mpsc::Receiver<(u64, String, bool)>) {
    use windows::core::PCWSTR;
    use windows::Win32::Media::Speech::{ISpObjectToken, ISpObjectTokenCategory, ISpVoice, SpObjectTokenCategory, SpVoice, SPCAT_VOICES, SPF_ASYNC, SPF_IS_NOT_XML, SPF_PURGEBEFORESPEAK};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};

    // SAFETY: COM is initialised for this thread, which owns every object below.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(voice) = CoCreateInstance::<_, ISpVoice>(&SpVoice, None, CLSCTX_ALL) else {
            log::warn!("assistant: no SAPI voice");
            return;
        };
        let default_token = voice.GetVoice().ok();
        let arabic_token: Option<ISpObjectToken> = (|| {
            let cat: ISpObjectTokenCategory = CoCreateInstance(&SpObjectTokenCategory, None, CLSCTX_ALL).ok()?;
            cat.SetId(SPCAT_VOICES, false).ok()?;
            for lcid in ["Language=401", "Language=c01", "Language=1401", "Language=801", "Language=3801", "Language=2001"] {
                let w: Vec<u16> = lcid.encode_utf16().chain(Some(0)).collect();
                if let Ok(en) = cat.EnumTokens(PCWSTR(w.as_ptr()), PCWSTR::null()) {
                    let mut t: [Option<ISpObjectToken>; 1] = [None];
                    if en.Next(1, t.as_mut_ptr(), None).is_ok() {
                        if let Some(t) = t[0].take() {
                            return Some(t);
                        }
                    }
                }
            }
            None
        })();
        while let Ok((g, text, arabic)) = rx.recv() {
            if g != GEN.load(Ordering::SeqCst) {
                continue;
            }
            let token = if arabic { arabic_token.as_ref().or(default_token.as_ref()) } else { default_token.as_ref() };
            if let Some(t) = token {
                let _ = voice.SetVoice(t);
            }
            let w: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
            let flags = (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0 | SPF_IS_NOT_XML.0) as u32;
            if voice.Speak(PCWSTR(w.as_ptr()), flags, None).is_err() {
                continue;
            }
            // Wait, interrupting when a newer answer or stop() arrives.
            loop {
                let _ = voice.WaitUntilDone(100);
                if g != GEN.load(Ordering::SeqCst) {
                    let _ = voice.Speak(PCWSTR::null(), SPF_PURGEBEFORESPEAK.0 as u32 | SPF_ASYNC.0 as u32, None);
                    break;
                }
                let mut st = windows::Win32::Media::Speech::SPVOICESTATUS::default();
                if voice.GetStatus(&mut st, std::ptr::null_mut()).is_err() || st.dwRunningState == windows::Win32::Media::Speech::SPRS_DONE.0 as u32 {
                    break;
                }
            }
        }
    }
}

#[cfg(not(windows))]
fn worker(rx: mpsc::Receiver<(u64, String, bool)>) {
    while rx.recv().is_ok() {}
}
