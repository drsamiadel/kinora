//! Shell-thread module: Settings page "Network" and the optional notch ping pill.
//!
//! Settings keys: `net.pingPill` (bool, false) — ping in the notch while a game runs;
//! `net.pillRegion` (int, 0) — index into [`pill_choices`]; `net.pillHost` (text) — host for the
//! "Custom host" choice; `net.pingTargets` / `net.pingCustom` (lists) — Game ping tab selection
//! and custom hosts.
//!
//! The pill pings every 2 s on its own background thread (never on the shell thread) while a
//! Game Mode session runs (`"game.start"` … `"game.stop"`) and emits `"net.ping"` (see the crate
//! docs for the payload).

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use kinora_shell_core::runtime::{self, ListenerId, Module};
use kinora_shell_core::settings::{self, button, choice, header, note, text, toggle};
use kinora_shell_core::{services, tr};

use crate::{dns, ping};

/// Event emitted for the notch.
pub const EVENT: &str = "net.ping";

/// Choices of `net.pillRegion` (English): the regions, Cloudflare, then "Custom host".
pub fn pill_choices() -> Vec<&'static str> {
    let mut v: Vec<&'static str> = ping::REGIONS.iter().map(|(_, l)| *l).collect();
    v.push("Cloudflare (1.1.1.1)");
    v.push("Custom host");
    v
}

/// Host the pill pings, from the settings.
pub fn pill_host() -> String {
    let i = settings::get_int("net.pillRegion", 0).max(0) as usize;
    let n = ping::REGIONS.len();
    if i < n {
        format!("dynamodb.{}.amazonaws.com", ping::REGIONS[i].0)
    } else if i == n {
        "1.1.1.1".into()
    } else {
        let h = settings::get_str("net.pillHost", "").trim().to_owned();
        if ping::valid_host(&h) {
            h
        } else {
            "1.1.1.1".into()
        }
    }
}

fn register_page() {
    let custom = pill_choices().len() as i32 - 1;
    settings::page(
        "Network",
        "\u{E774}",
        75,
        vec![
            header("Network"),
            button("Open Network", || services::open_tool("network")).hint("Adapter, apps using the network, speed test, DNS and game ping"),
            button("Flush DNS cache", || {
                std::thread::spawn(|| {
                    let ok = dns::flush();
                    services::notch_toast("\u{E774}", &tr("Network"), &tr(if ok { "DNS cache flushed" } else { "Could not flush the DNS cache" }), 2500);
                });
            })
            .hint("Forget cached website addresses (like ipconfig /flushdns)"),
            header("Ping in the notch"),
            toggle("net.pingPill", "Show ping in the notch while a game runs", false).hint("Pings the target below every 2 seconds during a Game Mode session"),
            choice("net.pillRegion", "Ping target", &pill_choices(), 0).visible_if(|| settings::get_bool("net.pingPill", false)),
            text("net.pillHost", "Custom host", "").hint("Host name or IP address").visible_if(move || settings::get_bool("net.pingPill", false) && settings::get_int("net.pillRegion", 0) == custom),
            note("Regions are approximate: Riot does not publish its game servers, so Kinora pings Amazon (AWS) data centers in the same cities."),
            header("DNS"),
            note("Change DNS servers, and undo a change, in Network → DNS. Every change is recorded and needs one administrator prompt."),
        ],
    );
}

// ---- pill worker -------------------------------------------------------------------------------

const RUN: u8 = 0;
const STOP_CLEAR: u8 = 1;
const STOP_QUIET: u8 = 2;

static GAME: AtomicBool = AtomicBool::new(false);

struct Pill {
    flag: Arc<AtomicU8>,
    host: String,
}

fn spawn_pill(host: String) -> Pill {
    let flag = Arc::new(AtomicU8::new(RUN));
    let f = flag.clone();
    let h = host.clone();
    let _ = std::thread::Builder::new().name("kinora-net-pill".into()).spawn(move || {
        let _bg = crate::sys::Background::enter();
        let mut p = ping::Pinger::new(&h);
        while f.load(Ordering::SeqCst) == RUN {
            let r = p.once(1500);
            if f.load(Ordering::SeqCst) != RUN {
                break;
            }
            let payload = match r {
                Ok(Some(ms)) => format!("{}", ms.round().max(1.0) as i64),
                _ => "-1".into(),
            };
            runtime::emit(EVENT, &payload);
            for _ in 0..20 {
                if f.load(Ordering::SeqCst) != RUN {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        if f.load(Ordering::SeqCst) == STOP_CLEAR {
            runtime::emit(EVENT, "");
        }
    });
    Pill { flag, host }
}

/// The network tools' shell-thread module.
#[derive(Default)]
pub struct NetModule {
    on_start: ListenerId,
    on_stop: ListenerId,
}

thread_local! {
    static PILL: std::cell::RefCell<Option<Pill>> = const { std::cell::RefCell::new(None) };
}

fn update_pill() {
    let want = GAME.load(Ordering::SeqCst) && settings::get_bool("net.pingPill", false);
    let host = pill_host();
    PILL.with(|p| {
        let mut p = p.borrow_mut();
        match (want, p.as_ref()) {
            (true, Some(cur)) if cur.host == host => {}
            (true, Some(cur)) => {
                cur.flag.store(STOP_QUIET, Ordering::SeqCst);
                *p = Some(spawn_pill(host));
            }
            (true, None) => *p = Some(spawn_pill(host)),
            (false, Some(cur)) => {
                cur.flag.store(STOP_CLEAR, Ordering::SeqCst);
                *p = None;
            }
            (false, None) => {}
        }
    });
}

impl Module for NetModule {
    fn id(&self) -> &'static str {
        "net"
    }
    fn order(&self) -> i32 {
        175
    }
    fn start(&mut self) {
        register_page();
        GAME.store(services::game_active(), Ordering::SeqCst);
        self.on_start = runtime::on("game.start", |_| {
            GAME.store(true, Ordering::SeqCst);
            update_pill();
        });
        self.on_stop = runtime::on("game.stop", |_| {
            GAME.store(false, Ordering::SeqCst);
            update_pill();
        });
        update_pill();
    }
    fn stop(&mut self) {
        runtime::off(std::mem::take(&mut self.on_start));
        runtime::off(std::mem::take(&mut self.on_stop));
        GAME.store(false, Ordering::SeqCst);
        update_pill();
    }
    fn on_setting(&mut self, key: &str) {
        if key.starts_with("net.pi") || key == settings::ALL {
            update_pill();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_cover_regions() {
        let c = pill_choices();
        assert_eq!(c.len(), ping::REGIONS.len() + 2);
        assert_eq!(*c.last().unwrap(), "Custom host");
    }
}
