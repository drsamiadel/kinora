//! # kinora-net
//!
//! Kinora's network tools (logic; the GPUI view is `app/src/tools/network.rs`).
//!
//! | Module | What |
//! |---|---|
//! | [`adapters`] | adapters (`GetAdaptersAddresses`), the active one, interface byte counters (`GetIfTable2`) |
//! | [`overview`] | Overview tab: adapter info, public IP (on demand), live throughput graph |
//! | [`conns`] | TCP / UDP tables with owner pid, process names, reverse DNS (lazy, cached) |
//! | [`apps`] | Apps tab: connections per program, per-app traffic ([`traffic`]) |
//! | [`traffic`] | per-connection byte counters (`GetPerTcpConnectionEStats`, needs admin) |
//! | [`speedtest`] | Cloudflare speed test (latency / jitter / download / upload) + history |
//! | [`dns`] | DNS presets, apply through the admin helper, journal + revert, cache flush |
//! | [`ping`] | ICMP (`IcmpSendEcho2`) / TCP ping, targets (Riot ≈ AWS regions), live series + stats |
//! | [`admin`] | the elevated helper's command line ([`cli`]) |
//! | [`module`] | shell-thread module: Settings page "Network", notch ping pill (`"net.ping"` event) |
//!
//! ## Never lag a game
//!
//! Every sampler is a *lease*: the view renews it while it is drawn ([`overview::keep`],
//! [`apps::keep`], [`ping::keep`]); a background-mode worker runs only while the lease is fresh
//! (3 s) and exits by itself afterwards. Nothing samples while the Network view is closed. The
//! only shell-side work is the optional notch ping pill (off by default): one ping every 2 s while
//! a game session runs.
//!
//! ## `"net.ping"` (notch)
//!
//! `runtime::emit("net.ping", payload)` — payload `"<ms>"` (round trip, integer milliseconds,
//! e.g. `"23"`) every 2 s while a game runs and the pill is on; `"-1"` when that ping was lost;
//! `""` (empty) when the pill should hide (game ended, setting switched off).
#![cfg(windows)]
#![warn(missing_docs)]

pub mod adapters;
pub mod admin;
pub mod apps;
pub mod conns;
pub mod dns;
pub mod fmt;
pub mod module;
pub mod overview;
pub mod ping;
pub mod signal;
pub mod speedtest;
pub mod sys;
pub mod traffic;

pub use admin::cli;
pub use signal::SIGNAL;

use kinora_shell_core::Module;

/// Shell-thread modules of this crate, started by the app inside `runtime::spawn_with`.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(module::NetModule::default())]
}
