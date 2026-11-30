//! Shell-thread module: the "Developer tools" settings page.

use kinora_shell_core::settings::{self, button, header, note, text, toggle};
use kinora_shell_core::{services, util, Module};

/// Settings page title (also the page id for `services::open_settings`).
pub const PAGE: &str = "Developer tools";
/// Settings key: also list UDP ports.
pub const KEY_UDP: &str = "devtools.showUdp";
/// Settings key: quick filter chips of the Ports tab (space-separated port numbers).
pub const KEY_QUICK: &str = "devtools.quickPorts";
/// Default quick filters.
pub const QUICK_DEFAULT: &str = "3000 5173 8080 8000 4200 5000";
/// Settings key: flush the DNS cache after the hosts file is saved / restored.
pub const KEY_FLUSH: &str = "devtools.flushDns";
/// Settings key: ask before stopping a program behind a port.
pub const KEY_CONFIRM: &str = "devtools.confirmStop";

/// The module (stateless: everything happens in the view).
pub struct DevModule;

impl Module for DevModule {
    fn id(&self) -> &'static str {
        "devtools"
    }
    fn start(&mut self) {
        settings::page(
            PAGE,
            "\u{E943}",
            74,
            vec![
                button("Open Developer tools", || services::open_tool("devtools")).hint("Ports, dev servers, hosts file and environment variables"),
                header("Ports"),
                toggle(KEY_UDP, "Show UDP ports", false).hint("Most dev servers use TCP; UDP lists many system services"),
                text(KEY_QUICK, "Quick filters", QUICK_DEFAULT).hint("Port numbers shown as one-click filters, separated by spaces"),
                toggle(KEY_CONFIRM, "Ask before stopping a program", true),
                note("Kinora first asks the program to close (or sends Ctrl+C to a dev server) and only ends it by force after you confirm. Windows, anti-cheat and game launcher processes are never stopped."),
                header("Hosts file and environment variables"),
                toggle(KEY_FLUSH, "Flush the DNS cache after saving the hosts file", true),
                button("View change history file", || {
                    let p = crate::changes::journal_path();
                    if p.exists() {
                        util::open(&p.to_string_lossy(), "", false);
                    }
                })
                .hint("Every change Kinora made, with what is needed to undo it"),
                button("Open backup folder", || {
                    let p = crate::changes::backup_dir();
                    let _ = std::fs::create_dir_all(&p);
                    util::open(&p.to_string_lossy(), "", false);
                })
                .hint("A copy is saved before every change"),
            ],
        );
    }
    fn stop(&mut self) {}
}
