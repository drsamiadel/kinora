//! A lazy background thread (below-normal priority, MTA) for UI-originated audio commands, so
//! GPUI never blocks on COM. Volume drags are coalesced: only the newest value per app runs.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use crossbeam_channel::{unbounded, Receiver, Sender};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};

use crate::{com, policy};

pub(crate) enum Cmd {
    Volume(String, f32),
    Mute(String, bool),
    SetDefault(String),
    MicMuted(Option<bool>),
}

static TX: LazyLock<Option<Sender<Cmd>>> = LazyLock::new(|| {
    let (tx, rx) = unbounded();
    std::thread::Builder::new().name("kinora-voice".into()).spawn(move || run(rx)).ok().map(|_| tx)
});

pub(crate) fn send(c: Cmd) {
    if let Some(tx) = TX.as_ref() {
        let _ = tx.send(c);
    }
}

fn run(rx: Receiver<Cmd>) {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    com::ensure_com();
    while let Ok(first) = rx.recv() {
        let mut volumes: BTreeMap<String, f32> = BTreeMap::new();
        let mut rest = vec![];
        for c in std::iter::once(first).chain(rx.try_iter()) {
            match c {
                Cmd::Volume(k, v) => {
                    volumes.insert(k, v);
                }
                other => rest.push(other),
            }
        }
        for (k, v) in volumes {
            com::set_session_volume(&k, v);
        }
        for c in rest {
            match c {
                Cmd::Mute(k, m) => com::set_session_muted(&k, m),
                Cmd::SetDefault(id) => {
                    policy::set_default_endpoint(&id);
                }
                Cmd::MicMuted(m) => {
                    // Only used when the shell module is not running.
                    if let Some(id) = com::default_id(com::Flow::Input) {
                        let cur = com::endpoint_muted(&id).unwrap_or(false);
                        com::set_endpoint_muted(&id, m.unwrap_or(!cur));
                    }
                }
                Cmd::Volume(..) => {}
            }
        }
        crate::bump();
    }
}
