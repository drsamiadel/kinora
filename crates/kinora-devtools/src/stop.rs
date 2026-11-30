//! Stopping the program behind a port: politely first (close its windows, or Ctrl+C for a
//! console dev server), by force only after the user confirms. Protected processes (Windows,
//! anti-cheat, game launchers, Kinora) are never touched; the identity check (pid + start time)
//! of `kinora_startup::actions` guards against a reused pid.

use kinora_startup::actions::{self, Done, ProcId};
use kinora_startup::protected::lock_for;

/// What the polite request did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    /// `WM_CLOSE` sent to this many windows.
    Windows(usize),
    /// Ctrl+C sent to its console.
    CtrlC,
    /// Nothing could be asked (no window, no console): only a forced stop is left.
    Nothing,
    /// Protected: left alone.
    Locked,
}

/// Ask the process to stop. Worker threads only (may wait up to ~4 s for the Ctrl+C helper).
pub fn ask(name: &str, id: ProcId) -> Asked {
    if lock_for(name, id.0).is_some() {
        return Asked::Locked;
    }
    let n = actions::close_windows(&[id]);
    if n > 0 {
        return Asked::Windows(n);
    }
    if crate::admin::send_ctrl_c(id.0) {
        Asked::CtrlC
    } else {
        Asked::Nothing
    }
}

/// Still running (same identity)?
pub fn alive(id: ProcId) -> bool {
    actions::alive(id)
}

/// End it now (unsaved work is lost; the view confirms first). Locked processes are skipped.
pub fn force(id: ProcId) -> Done {
    actions::terminate(&[id])
}
