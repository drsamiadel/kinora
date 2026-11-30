# Phase 2 brief (read after docs/AGENT_BRIEF.md)

Parallel agents, each owns ONE new crate + its tool view file(s) + its lang files:

| Agent | Crate | Tool views (`app/src/tools/`) | lang |
|---|---|---|---|
| startup | `crates/kinora-startup` | `startup.rs` (Startup apps), `processes.rs` (What's slowing my PC) | `*.startup.txt` |
| net | `crates/kinora-net` | `network.rs` | `*.net.txt` |
| health | `crates/kinora-health` | `health.rs` (Temperatures & health) | `*.health.txt` |
| tweaks | `crates/kinora-tweaks` | `tweaks.rs` (Windows tweaks), `uninstall.rs` (Uninstaller) | `*.tweaks.txt` |

Shared files you may touch with **minimal line edits only** (re-read right before each Edit, other agents
edit them too): `app/src/tools/mod.rs` (`pub mod x;` + entry in `all()`), `app/Cargo.toml` (your crate dep),
`app/src/main.rs` (`m.extend(kinora_x::modules());` in `spawn_with`, and an icon name in `embed!`),
`assets/icons/<new>.svg`. The Quran agent may be editing the same files.

GPUI text rules (mandatory): GPUI cannot draw Arabic by itself. Use the helpers in `app/src/rtl_text.rs`:
`t("English")` for translated strings, `tf!(...)` for formatted ones, `v(text)` / `v_auto(text)` for
dynamic text (names, paths), `para()`/`tpara()` for wrapping text. Rows: `theme::label_row(...)`,
`theme::toggle_row(...)`, `button`, `primary_button` (they shape text themselves). Never pass raw
`tr()` output to GPUI.

Hard rules for this phase:
- **No kernel drivers** of any kind (WinRing0, inpoutx64, etc.): the user runs Riot Vanguard, which
  blocks/flags them. Use only documented user-mode APIs, WMI, PDH, NVML (`nvml.dll` from the NVIDIA
  driver, loaded dynamically), IOCTLs that need no driver.
- Admin-only actions: run through a one-shot elevated helper (`kinora.exe --<crate>-admin …` via
  ShellExecute "runas", same pattern as `kinora-clean`'s `cli()`), expose `pub fn cli(args: &[String]) -> Option<i32>`
  and tell the coordinator to wire it in main.rs (don't edit the CLI section yourself).
- Every system change must be undoable and recorded (journal file in `data_dir()`), shown with a
  preview, and confirmed by a click. Nothing changes on the user's machine during your tests.
- Sampling only while a view is open; background-mode worker threads; never lag a game.
- Arabic + Turkish translations complete. RTL layouts.
- `cargo check -p kinora`, clippy + tests for your crate, at idle priority, `-j 4`.
