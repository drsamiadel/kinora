# Phase 3 brief (read after docs/AGENT_BRIEF.md and docs/PHASE2_BRIEF.md — same rules)

| Agent | Owns |
|---|---|
| pdf | `crates/kinora-pdf/**`, `app/src/tools/pdf.rs` (+ `app/src/pdf/**` for the reader window), `lang/*.pdf.txt` |
| explorer | `crates/kinora-explorer/**`, `app/src/tools/explorer_menu.rs`, `lang/*.explorer.txt` |
| faith+notes | `crates/kinora-faith/**`, `crates/kinora-notes/**`, `crates/kinora-notch/**` (the only agent allowed in the notch now), `app/src/tools/prayer.rs`, `app/src/tools/notes.rs`, `lang/*.faith.txt`, `lang/*.notes.txt`, `lang/*.notch.txt` |
| workspaces | `crates/kinora-workspaces/**`, `app/src/tools/workspaces.rs`, `lang/*.workspaces.txt` |

Shared files, minimal line edits only, re-read right before each Edit: `app/src/tools/mod.rs`,
`app/Cargo.toml`, `app/src/main.rs` (`m.extend(..modules())`, `embed!` icons, and — only if you add one —
a `cli()` line in the CLI block next to the others), `assets/icons/*.svg`.
`services::open_tool(id)` routing lives in `main.rs` `handle()`; if you need a new id, add one match arm.

GPUI text: always via `app/src/rtl_text.rs` helpers (`t`, `tf!`, `v`, `v_auto`, `para`). Arabic in the
notch / overlays is drawn by DirectWrite (correct already). Quran / long Arabic in GPUI: render with
DirectWrite to an image like `crates/kinora-quran/src/render.rs`.

No kernel drivers; no downloading prebuilt third-party binaries/DLLs without asking the coordinator
first (crates.io source deps are fine); `-j 4`, idle priority, never run on screen, never commit.
