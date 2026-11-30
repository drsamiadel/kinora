# Brief for Kinora tool builders (Phase 1)

Read first: `docs/specs/2026-11-26-kinora-shell-design.md` (scope, architecture, rules learned on the
user's machine) and the rustdoc of `crates/kinora-shell-core/src/lib.rs` (+ its modules). Kinora's
GPUI look: `app/src/theme.rs`, examples of GPUI views: `app/src/launcher.rs`, `app/src/audio_editor.rs`.

## Ownership (parallel agents — touch only your files)

| Agent | Owns |
|---|---|
| app | `app/src/main.rs`, `app/src/hub.rs` (new), `app/src/settings_ui.rs` (new), `app/src/tools/mod.rs`, `app/build.rs`, `app/Cargo.toml`, `assets/` (new icons) |
| notch | `crates/kinora-notch/**`, `lang/*.notch.txt` |
| game | `crates/kinora-game/**`, `app/src/tools/game.rs`, `app/src/tools/profiles.rs`, `lang/*.game.txt` |
| clean | `crates/kinora-clean/**`, `app/src/tools/clean.rs`, `app/src/tools/diskmap.rs`, `lang/*.cleaner.txt` |
| productivity | `crates/kinora-productivity/**`, `app/src/tools/clipboard.rs`, `app/src/tools/search.rs`, `lang/*.productivity.txt` |
| voice | `crates/kinora-voice/**`, `app/src/tools/audio.rs`, `lang/*.voice.txt` |

Need a new SVG icon? Put it in `assets/icons/<name>.svg` (24px, stroke `currentColor`, like the
others) and say so in your report; the app agent adds it to the `embed!` list (until then, reuse an
existing icon name). Need a core change? Don't edit `kinora-shell-core`; put it in your report.

## Contracts

- Your crate exposes `pub fn modules() -> Vec<Box<dyn kinora_shell_core::Module>>` (shell thread,
  started with `runtime::spawn_with`). Register settings pages in `Module::start` via
  `kinora_shell_core::settings::page` (keys prefixed by your area: `game.*`, `cleaner.*`, …).
- Your GPUI tool file keeps the contract in `app/src/tools/mod.rs` (`INFO`, `view`). Views talk to
  logic through your crate's public API (thread-safe: `Arc<Mutex<..>>` state + crossbeam/async
  channels; GPUI side polls with `cx.spawn` + `cx.background_executor().timer(..)` only while the
  view is open).
- Strings: English source, `kinora_shell_core::tr("…")` at render time; complete Arabic + Turkish in
  `lang/ar.<area>.txt` / `lang/tr.<area>.txt` (`English = Translation` per line). Arabic is RTL:
  mirror horizontal layouts when `kinora_shell_core::i18n::rtl()`.
- Reference C++ implementation in `I:\FluidWinPlus\src\<area>\` — port the logic (it holds the fixes
  from the user's run), not the glass UI.

## Building (the user may be gaming — never lag the PC)

- Only `cargo check -p <your-crate> -j 2` / `cargo clippy -p <your-crate> -j 2` / `cargo test -p <your-crate> -j 2`,
  started at idle priority **from the PowerShell tool only** (a `cmd start` from Git Bash pops a
  "cannot find '\\'" dialog on the user's screen):
  `$p = Start-Process cargo -ArgumentList 'check','-p','kinora-game','-j','2','--message-format','short' -NoNewWindow -PassThru -RedirectStandardError "$env:TEMP\cargo-game.txt"; $p.PriorityClass='Idle'; $p.WaitForExit(); Get-Content "$env:TEMP\cargo-game.txt" -Tail 60`.
  Other agents share the target dir; waiting on its lock is normal.
- Tool views compile only with the whole app: run `cargo check -p kinora -j 2` (idle) at the end;
  if it fails only because of another agent's file, say so and don't touch it.
- Never run anything on screen; never commit.

## Report (short)

Files, features done / not done, settings keys + default hotkeys, new icons, core changes needed.
