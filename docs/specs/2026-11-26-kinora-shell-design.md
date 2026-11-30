# Kinora: PC toolkit design

Kinora grows from a screen recorder into a **practical PC-enhancement toolkit** for Windows 11,
all in Rust, in this workspace, one `kinora.exe`. It does **not** replace OS UI: no dock, no
taskbar replacement, no glass panels, no window-animation replicas. Every user-facing screen is a
normal GPUI window (Kinora's existing look, `app/src/theme.rs`), plus a tray icon, global hotkeys and
**the Notch** (kept by the user): a pill at the top centre of a monitor that shows live
activities — volume, now playing (seek, controls), timer/stopwatch/Pomodoro, tasks & reminders, file
shelf, mic/camera in use, mic-mute state, Kinora recording status, and notices from other tools
(Game Mode, Cleaner, clipboard). The notch, Game Mode HUD, screenshot selection and the game entrance
edge effect are the only non-GPUI surfaces (shell thread, Direct2D).

A C++ prototype (`I:\FluidWinPlus`) exists. It is a **reference** for logic that carries over
(game detection/boost/overlay, cleaner categories and safety rules, clipboard history, launcher
search, snapping layouts, tasks/timer, system monitor, window tracking, hotkeys, watchdog). Its
UI is not ported.

## Decisions (user)

- Everything Rust, inside the `kinora` repo, one app named **Kinora**.
- Languages: Arabic (RTL, the user's language), English, Turkish. Two monitors.
- Must never hurt games (the user plays Valorant with Vanguard anti-cheat).
- Tool list (chosen by the user, 2026-11-26):

| Area | Tools |
|---|---|
| Media (exists) | Screen recorder + editor, audio studio |
| Games & performance | Game Mode (power plan, priority, DND, optional HUD with CPU/GPU/RAM/FPS, short edge entrance effect), **per-app profiles** (auto power plan/priority/DND per app), startup manager + "what's slowing my PC" (live CPU/RAM/disk hogs, end/suspend), network monitor (per-app usage, speed test, DNS switcher, live game ping), temperatures + disk SMART health + battery wear, Windows tweaks with undo (ads, telemetry, Copilot/Recall, background apps) |
| Cleaning & disk | Cleaner (safe caches/temp/shader/browser/package caches, scheduled or at startup; big items; dev build folders; git worktrees), disk space map (treemap) + large/duplicate finder, uninstaller with leftover cleanup |
| Productivity | Clipboard history (pins, search, Win+V option), quick search (apps, files, calc, Windows Settings pages), screenshot + annotate + OCR (Arabic/English via Windows.Media.Ocr) + color picker, text expander (snippets), Downloads auto-organizer (rules), window tools (snap layouts picker Win+Z, minimize-all, tasks/reminders, timer/Pomodoro, system monitor) |
| Audio | Mic mute hotkey + indicator, output-device switch hotkeys, **mic noise cancellation** (DeepFilterNet/RNNoise in Rust → VB-CABLE virtual device; user installs VB-CABLE once) |
| Developer & files | Port finder/killer, hosts + environment variables editor, git worktree cleanup, image compress/resize/WebP, PDF merge/split |

### Added 2026-11-27 (user)

| Area | Tools |
|---|---|
| Faith | Quran player (alquran.cloud, reciter choice, offline cache, live ayah in the notch), prayer times in the notch (location + calculation method, adhan or soft notice, quiet in games), adhkar (morning/evening/after prayer, tasbeeh counter in the notch), ayah of the day (notch, with tafsir, play with chosen reciter) |
| Productivity | Workspaces (save/restore app sets + positions on both monitors), quick notes in the notch (hotkey, files on disk, list in hub), screen time & activity report (per app/site, daily/weekly, focus vs gaming, goals), eye care & posture breaks (20-20-20, stand-up reminders; paused in games/recording), bulk file renamer (rules, preview, undo), send files to phone (local HTTP + QR, LAN only) |
| Explorer | "Kinora" cascading item in the right-click menu with context-aware actions (rename, send to phone, open in PDF reader, compress/convert images, merge PDFs, OCR, clean build folders, disk map). Classic menu via registry first (shows under "Show more options", top-level with the classic-menu tweak); Windows 11 modern menu needs a signed sparse MSIX package — later, optional |
| Smart PDF reader | Fast viewer (Arabic + English), search, outline; highlights/underline/notes per selection; AI: define a word, explain/translate/summarize a selection, ask questions about the document, summarize chapters (Claude API key stored in Windows Credential Manager; everything else works without it); clip any page region as an image into notes, paste images; sidecar annotation file (original PDF untouched), export notes (Markdown/DOCX) and an annotated PDF copy |

## Architecture

| Thread | Owns |
|---|---|
| main (GPUI) | Kinora hub window (sidebar of tools), every tool's UI, Settings, recorder/editor/audio studio |
| shell (Win32) | low-level keyboard hook + hotkeys, WinEvent window tracking, clipboard listener, tiny overlays, tray icon messages, scheduled jobs |
| workers | scanning, cleaning, PDH/ETW sampling, audio DSP, network probes — always low priority |

Crates (`crates/`): `kinora-shell-core` (runtime, settings, i18n, hotkeys, window tracker, overlay
surface, services, watchdog), then one crate per tool family (`kinora-game`, `kinora-clean`,
`kinora-sys` (startup/processes/temps/tweaks/uninstall/network), `kinora-productivity`
(clipboard/search/snippets/organizer/window tools), `kinora-shot` (screenshot/OCR/picker),
`kinora-voice` (noise cancellation, mic/audio hotkeys), `kinora-devtools` (ports/hosts/env/images/PDF)).
Logic lives in crates; GPUI views live in `app/src/tools/<tool>.rs`.

## Phases

1. Core + hub window + Settings + tray; **Notch** (port of the C++ `src/notch`, which crashed at start
   in the -O2 C++ build — port carefully); Game Mode + per-app profiles; Cleaner + disk map;
   clipboard + quick search; mic mute/audio hotkeys.
2. Startup/slow-PC finder, network + ping, temps/SMART, Windows tweaks, uninstaller.
3. Screenshot/OCR, text expander, Downloads organizer, window tools, dev & file tools, noise
   cancellation.

## Rules learned on the user's machine

1. Never fight Explorer or the taskbar; never call `SPI_SETWORKAREA`.
2. Never put anything top-most over a full-screen game's monitor except an overlay the user turned on.
3. Game Mode does no harm by default: no RAM trim/standby purge by default, ABOVE_NORMAL not HIGH,
   never touch dwm/explorer/anti-cheat/launchers; PDH/ETW only while the HUD is visible, on workers.
4. No idle work: event-driven; no polling loops when nothing is shown.
5. Always restore Windows: `stop()` undoes changes; watchdog process (`kinora.exe --watchdog <pid>`)
   restores power plan and any system setting a tool changed if the app dies.
6. Builds and scans must not lag the PC: `cargo -j 2` at idle priority; workers in background mode.
7. Destructive actions (delete, uninstall, tweaks, end process) always show a preview and need a click;
   never inside VS/toolchain folders or git-tracked folders.
