//! Shell-thread module: forwards `"listen.cmd"` to the player and keeps the Quran and this
//! player from playing over each other (`"quran.state"` / `"quran.ayah"`).

use std::sync::atomic::Ordering;
use std::time::Duration;

use kinora_shell_core::runtime::{self, ListenerId};
use kinora_shell_core::Module;

use crate::{player, State, CMD_EVENT, QURAN_PLAYING};

/// Is the Quran snapshot JSON "playing"?
pub(crate) fn quran_is_playing(json: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(json).ok().is_some_and(|v| v["playing"].as_bool().unwrap_or(false) || v["state"].as_str() == Some("playing"))
}

#[derive(Default)]
pub struct ListenModule {
    listeners: Vec<ListenerId>,
}

impl Module for ListenModule {
    fn id(&self) -> &'static str {
        "listen"
    }
    fn order(&self) -> i32 {
        125
    }
    fn start(&mut self) {
        if !self.listeners.is_empty() {
            return;
        }
        self.listeners.push(runtime::on(CMD_EVENT, |p| {
            if !player::player().command(p) {
                log::warn!("listen: unknown command {p:?}");
            }
        }));
        for ev in ["quran.state", "quran.ayah"] {
            self.listeners.push(runtime::on(ev, |p| {
                let now = quran_is_playing(p);
                let was = QURAN_PLAYING.swap(now, Ordering::Relaxed);
                // The Quran started: pause the video audio (only if something plays here).
                if now && !was {
                    if let Some(pl) = player::started() {
                        if pl.snapshot().state == State::Playing {
                            pl.pause();
                        }
                    }
                }
            }));
        }
    }
    fn stop(&mut self) {
        for id in self.listeners.drain(..) {
            runtime::off(id);
        }
        if let Some(p) = player::started() {
            p.shutdown(Duration::from_millis(800));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quran_state_parsing() {
        assert!(quran_is_playing(r#"{"state":"playing","playing":true}"#));
        assert!(quran_is_playing(r#"{"state":"playing"}"#));
        assert!(!quran_is_playing(r#"{"state":"paused","playing":false}"#));
        assert!(!quran_is_playing("nope"));
    }
}
