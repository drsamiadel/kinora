//! System media controls on macOS / other systems: not wired up yet (the Windows version
//! registers with the System Media Transport Controls). Media keys reach the player through the
//! notch and the Quran page instead.

use crate::player::Snapshot;

/// The player's visible state changed (engine thread).
pub fn update(_s: &Snapshot) {}

/// Re-apply after `quran.mediaControls` changed.
pub fn refresh() {}
