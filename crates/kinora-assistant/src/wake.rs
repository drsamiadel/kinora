//! Optional wake word: say "Kinora" and the assistant starts listening, no key needed.
//!
//! Uses Windows' own speech recognizer (WinRT `Windows.Media.SpeechRecognition`) with a list
//! grammar that contains only the wake phrases, so it is cheap, runs offline and recognises
//! nothing else. Off by default (`assistant.wake`): while it is on the microphone stays open.
//!
//! The recognizer lives on its own thread; results arrive on Windows thread-pool threads and
//! hand over to the shell thread with [`runtime::post`].

use kinora_shell_core::runtime;
use parking_lot::Mutex;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Phrases that wake the assistant (English recognizer: "Kinora" is spelled the way it sounds).
const PHRASES: [&str; 3] = ["Kinora", "Hey Kinora", "OK Kinora"];
/// Ignore a second wake within this time (an echo, the same word said twice).
const COOLDOWN: Duration = Duration::from_secs(3);

/// Why the wake word is not running (shown in Settings); empty when it runs or is off.
static STATUS: Mutex<String> = Mutex::new(String::new());

/// The last start error, for the settings page.
pub fn status() -> String {
    STATUS.lock().clone()
}

/// A running wake-word listener. Drop to stop.
pub struct Wake {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Wake {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Start listening for the wake word; `on_wake` runs on the shell thread.
pub fn start(on_wake: fn()) -> Wake {
    let (tx, rx) = mpsc::channel::<()>();
    let thread = std::thread::Builder::new()
        .name("kinora-assistant-wake".into())
        .spawn(move || {
            #[cfg(windows)]
            match imp::run(on_wake, rx) {
                Ok(()) => STATUS.lock().clear(),
                Err(e) => {
                    log::warn!("assistant: wake word unavailable: {e}");
                    *STATUS.lock() = e;
                }
            }
            #[cfg(not(windows))]
            {
                let _ = (on_wake, rx);
            }
        })
        .ok();
    Wake { stop: Some(tx), thread }
}

/// Shared by the result handler: when the last wake fired.
type Last = Arc<Mutex<Option<Instant>>>;

fn fire(last: &Last, on_wake: fn()) {
    let mut l = last.lock();
    if l.is_some_and(|t| t.elapsed() < COOLDOWN) {
        return;
    }
    *l = Some(Instant::now());
    runtime::post(on_wake);
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows::core::HSTRING;
    use windows::Foundation::TypedEventHandler;
    use windows::Globalization::Language;
    use windows::Media::SpeechRecognition::{
        SpeechContinuousRecognitionCompletedEventArgs, SpeechContinuousRecognitionResultGeneratedEventArgs, SpeechContinuousRecognitionSession, SpeechRecognitionConfidence,
        SpeechRecognitionListConstraint, SpeechRecognitionResultStatus, SpeechRecognizer,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    use windows_collections::IIterable;

    fn err(what: &str, e: windows::core::Error) -> String {
        format!("{what}: {}", e.message())
    }

    /// The system speech language when a recognizer for it exists, else English (US).
    fn recognizer() -> Result<SpeechRecognizer, String> {
        if let Ok(r) = SpeechRecognizer::new() {
            return Ok(r);
        }
        let en = Language::CreateLanguage(&HSTRING::from("en-US")).map_err(|e| err("language", e))?;
        SpeechRecognizer::Create(&en).map_err(|e| err("Windows speech recognition is not available", e))
    }

    pub fn run(on_wake: fn(), stop: mpsc::Receiver<()>) -> Result<(), String> {
        // SAFETY: balanced by CoUninitialize below; this thread owns its apartment.
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        let r = listen(on_wake, &stop);
        if com {
            // SAFETY: matches the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
        r
    }

    fn listen(on_wake: fn(), stop: &mpsc::Receiver<()>) -> Result<(), String> {
        let rec = recognizer()?;
        let phrases: Vec<HSTRING> = PHRASES.iter().map(|p| HSTRING::from(*p)).collect();
        let list = SpeechRecognitionListConstraint::Create(&IIterable::<HSTRING>::from(phrases)).map_err(|e| err("grammar", e))?;
        rec.Constraints().and_then(|c| c.Append(&list)).map_err(|e| err("grammar", e))?;
        let compiled = rec.CompileConstraintsAsync().and_then(|op| op.join()).map_err(|e| err("grammar", e))?;
        let st = compiled.Status().map_err(|e| err("grammar", e))?;
        if st != SpeechRecognitionResultStatus::Success {
            return Err(format!("Windows could not prepare speech recognition (status {})", st.0));
        }
        let session = rec.ContinuousRecognitionSession().map_err(|e| err("session", e))?;
        // Keep the session open through long silences (it restarts itself if it still ends).
        let _ = session.SetAutoStopSilenceTimeout(windows::Foundation::TimeSpan { Duration: 24 * 3600 * 10_000_000 });
        let last: Last = Arc::new(Mutex::new(None));
        let l2 = last.clone();
        let tok_r = session
            .ResultGenerated(&TypedEventHandler::<SpeechContinuousRecognitionSession, SpeechContinuousRecognitionResultGeneratedEventArgs>::new(move |_, args| {
                if let Some(a) = args.as_ref() {
                    if let Ok(res) = a.Result() {
                        let ok = res.Status().is_ok_and(|s| s == SpeechRecognitionResultStatus::Success);
                        let conf = res.Confidence().unwrap_or(SpeechRecognitionConfidence::Rejected);
                        if ok && (conf == SpeechRecognitionConfidence::High || conf == SpeechRecognitionConfidence::Medium) {
                            log::info!("assistant: wake word ({:?}, raw {:.2})", conf.0, res.RawConfidence().unwrap_or(0.0));
                            fire(&l2, on_wake);
                        }
                    }
                }
                Ok(())
            }))
            .map_err(|e| err("session", e))?;
        // The session ends by itself on errors / audio changes: start it again.
        let stopping = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let st2 = stopping.clone();
        let tok_c = session
            .Completed(&TypedEventHandler::<SpeechContinuousRecognitionSession, SpeechContinuousRecognitionCompletedEventArgs>::new(move |s, args| {
                if st2.load(std::sync::atomic::Ordering::SeqCst) {
                    return Ok(());
                }
                let why = args.as_ref().and_then(|a| a.Status().ok()).map(|s| s.0).unwrap_or(-1);
                log::info!("assistant: wake session ended ({why}), restarting");
                if let Some(s) = s.as_ref() {
                    std::thread::sleep(Duration::from_millis(500));
                    let _ = s.StartAsync();
                }
                Ok(())
            }))
            .map_err(|e| err("session", e))?;
        session.StartAsync().and_then(|op| op.join()).map_err(|e| err("Could not start listening for “Kinora”", e))?;
        STATUS.lock().clear();
        log::info!("assistant: listening for the wake word");
        // Wait until the owner drops the sender.
        let _ = stop.recv();
        stopping.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = session.CancelAsync().and_then(|op| op.join());
        let _ = session.RemoveResultGenerated(tok_r);
        let _ = session.RemoveCompleted(tok_c);
        let _ = rec.Close();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    /// Starts the real Windows recognizer with the wake grammar for a few seconds:
    /// `cargo test -p kinora-assistant -- --ignored wake_starts --nocapture`
    #[test]
    #[ignore]
    fn wake_starts() {
        let w = super::start(|| {});
        std::thread::sleep(std::time::Duration::from_secs(4));
        let st = super::status();
        drop(w);
        println!("wake status: {st:?}");
        assert!(st.is_empty(), "{st}");
    }
}
