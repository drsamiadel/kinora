# Kinora: design

Kinora is an open-source screen recorder with a fast built-in editor. It runs on Windows and macOS and is written in Rust with a GPUI interface. The license is AGPL-3.0-or-later.

The full audit (features, priorities and UI mockups) is at https://claude.ai/artifact/2WLHoiZfVNbeTw4quPY5N7.

## Intent

You record your screen once. Kinora then produces a polished video automatically:
- it zooms in smoothly on the places you click,
- it smooths the cursor movement with spring physics,
- it frames the recording on a background with padding, rounded corners and a shadow,
- it places the webcam in a bubble that shrinks while zoomed in.

Editing is optional and quick.

## Decisions (user)

- The project is open source and is for personal use for now. It will not be pushed to GitHub yet.
- The UI uses GPUI (crates.io `gpui` 0.2).
- The scope is MVP plus V1 from the audit. Captions, iPhone recording and cloud sharing are out.
- Minimum OS is macOS 13+ and Windows 10 2004+.

## Core principle

The screen is captured **without** the cursor. Cursor positions, clicks and shortcut keys are recorded as a separate timestamped event stream, along with the cursor images. Everything that moves (cursor, zoom, camera scale) is computed by one deterministic motion engine. A single wgpu compositor uses it for both preview and export.

## Architecture

| Crate | Role |
|---|---|
| `kinora-project` | Serde types for `recording.json` (immutable meta) and `project.json` (editable config); load and save. |
| `kinora-motion` | Analytic damped spring, the smoothed cursor timeline, auto-zoom generation from clicks, and a zoom timeline sampled at 240 Hz. Pure code with unit tests. |
| `kinora-capture` | Display, window and area targets; screen capture (Windows.Graphics.Capture with a hardware Media Foundation H.264 encoder); input-event hooks with cursor images; microphone and system loopback audio to WAV; camera via nokhwa piped to ffmpeg; session control (start, pause = auto-cut, restart, discard, stop). |
| `kinora-render` | wgpu compositor. Layers: background, shadow, screen (zoom, crop, rounded SDF, motion blur), click ripple, cursor, camera bubble, keystroke overlay. Output is RGBA. |
| `kinora-media` | ffmpeg and ffprobe wrapper: frame decoder, hardware encoder detection, export pipeline (render, then encode, then mux audio with cuts and speed), GIF. |
| `app` (`kinora`) | GPUI app: launcher, area selector, recording HUD, editor (preview, inspector, timeline) and export panel. |

### Project folder

Recordings are stored under `~/Videos/Kinora/<timestamp>/`:
- `recording.json`
- `project.json`
- `screen.mp4`
- `camera.mp4`
- `mic.wav`
- `system.wav`
- `events.json`
- `cursors/<id>.png`

### Timeline model

Clips are source-time ranges, each with its own speed. Output time is the concatenation of the clips. Zoom segments and cursor events live in source time.

A pause is recorded as a pause interval and becomes a cut by default. Recording never stops, which avoids segment bookkeeping.

## Platform notes

- **Windows (primary, tested):**
  - WGC capture is set to exclude the cursor and the yellow border.
  - `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` keeps Kinora's own windows out of the recording.
  - Clicks and keys are captured with low-level hooks.
  - System audio uses WASAPI loopback, with a silent keep-alive stream.
- **macOS:** the backend is behind `cfg(target_os = "macos")`. It is written but cannot be tested on the development machine (Windows only). The permissions screen covers screen recording, accessibility, camera and microphone.

## External runtime dependency

`ffmpeg` and `ffprobe` are used for decoding, export encoding and audio mixing. They are found on `PATH` or next to the executable.

## Builder's calls

These are my decisions (Claude's), made without the user:
- Window mode captures the monitor and crops to the window's bounds at start. It does not capture the window independently.
- The preview decodes at up to 1920 px wide and runs at 30 fps. Export decodes at full resolution.
- Noise reduction uses ffmpeg `afftdn`.
- GIF export uses ffmpeg `palettegen`/`paletteuse`.
- The spring presets are Smooth (120 / 21 / 1), Medium (200 / 26 / 1) and Rapid (420 / 36 / 1).
