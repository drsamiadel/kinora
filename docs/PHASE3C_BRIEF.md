# Phase 3c brief (read after AGENT_BRIEF, PHASE2_BRIEF, PHASE3_BRIEF — same rules)

| Agent | Owns |
|---|---|
| wellbeing | `crates/kinora-wellbeing/**`, `app/src/tools/screentime.rs`, `app/src/tools/eyecare.rs`, `lang/*.wellbeing.txt` |
| files | `crates/kinora-files/**`, `app/src/tools/rename.rs`, `app/src/tools/organizer.rs`, `app/src/tools/images.rs`, `app/src/tools/pdftools.rs`, `lang/*.files.txt` |
| shot+share | `crates/kinora-shot/**`, `crates/kinora-share/**`, `app/src/tools/shot.rs`, `app/src/tools/share.rs`, `lang/*.shot.txt`, `lang/*.share.txt` |
| dev+input | `crates/kinora-devtools/**`, `crates/kinora-snippets/**`, `crates/kinora-wintools/**`, `app/src/tools/devtools.rs`, `app/src/tools/snippets.rs`, `app/src/tools/wintools.rs`, `lang/*.devtools.txt`, `lang/*.snippets.txt`, `lang/*.wintools.txt` |
| denoise | `crates/kinora-voice/src/denoise*` (+ its Cargo.toml deps), `app/src/tools/audio.rs` (noise-cancellation section only), `lang/*.voice.txt` (append) |

Explorer menu routes already exist in `app/src/tools/explorer_menu.rs` (`ROUTED` prefixes) and fall back to
"coming soon". When your tool implements one, add your own `handle()` arm in `main.rs` **above** the
explorer arm (`x if tools::explorer_menu::handles(x) …`): ids `rename:<p1|p2…>`, `images:<…>`,
`pdfmerge:<…>` (files agent), `send:<…>`, `ocr:<path>` (shot+share agent). Paths are `|`-joined.

Notch: no agent may edit `crates/kinora-notch` in this phase; use `services::notch_toast` and
`services::notify` only.
