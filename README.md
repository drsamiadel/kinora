<p align="center"><img src="assets/logo-256.png" width="104" alt="Kinora logo"></p>

<h1 align="center">Kinora</h1>

<p align="center">
  <b>One light, fast toolkit for your Windows PC.</b><br>
  A live notch at the top of your screen, a screen recorder with a studio editor, a voice assistant,<br>
  Game Mode, a safe cleaner, a download manager and 40+ everyday tools — in one app, written in Rust.
</p>

<p align="center">
  <a href="LICENSE"><img alt="License: AGPL-3.0" src="https://img.shields.io/badge/license-AGPL--3.0-7c5cff"></a>
  <img alt="Windows 10 / 11" src="https://img.shields.io/badge/Windows-10%20%7C%2011-0078d4">
  <img alt="Written in Rust" src="https://img.shields.io/badge/written%20in-Rust-dea584">
  <img alt="English, Arabic, Turkish" src="https://img.shields.io/badge/UI-English%20%C2%B7%20%D8%A7%D9%84%D8%B9%D8%B1%D8%A8%D9%8A%D8%A9%20%C2%B7%20T%C3%BCrk%C3%A7e-2ea043">
  <a href="https://buymeacoffee.com/samiadel"><img alt="Buy me a coffee" src="https://img.shields.io/badge/support-Buy%20me%20a%20coffee-ffdd00?logo=buymeacoffee&logoColor=black"></a>
</p>

<p align="center">
  <img src="docs/media/notch.gif" width="480" alt="The Kinora notch: hover to expand, start a focus session, watch it count down">
</p>

---

## Contents

- [Why Kinora](#why-kinora)
- [The notch](#the-notch)
- [Record, edit and export](#record-edit-and-export)
- [Audio studio](#audio-studio)
- [Voice and text assistant](#voice-and-text-assistant)
- [Games and performance](#games-and-performance)
- [Cleaning and disk](#cleaning-and-disk)
- [Productivity](#productivity)
- [Wellbeing and faith](#wellbeing-and-faith)
- [Browser extension](#browser-extension)
- [All features at a glance](#all-features-at-a-glance)
- [Install](#install)
- [Default shortcuts](#default-shortcuts)
- [Privacy](#privacy)
- [Build from source](#build-from-source)
- [Project layout](#project-layout)
- [Contributing](#contributing)
- [Support the project](#support-the-project)
- [License](#license)

## Why Kinora

- **One app instead of twenty.** Recording, screenshots, cleanup, downloads, game boost, clipboard history, timers, notes and more share one hub, one search box and one settings window.
- **Light.** Native Rust (GPUI for windows, Direct2D for the notch), about 90 MB of RAM while idle. Heavy parts such as the speech model load only while you use them and unload a minute later.
- **Private by default.** Everything runs on your PC and speech recognition is offline. Nothing is sent anywhere unless *you* connect an AI provider for the assistant or smart PDF help.
- **Safe.** Every Windows change Kinora makes is journaled and can be undone. The cleaner never touches your documents. Risky assistant actions always ask you first.
- **Arabic and English first-class.** Right-to-left layout, Arabic speech recognition and OCR, Hijri dates, prayer times and a Quran player — plus a Turkish translation.

## The notch

A small black pill at the top of your screen that comes alive when something happens. Hover to expand it; it gets out of the way of full-screen apps and games.

<p align="center"><img src="docs/media/notch-home.png" width="450" alt="The notch: time, date, next prayer and quick actions"></p>

- **Live activities:** now playing (any app, with seek and controls), timers, stopwatch, alarms, Pomodoro focus sessions, recordings, downloads with a progress ring, Quran recitation, YouTube audio.
- **Quick actions:** record, screenshot, quick note, tasks, clipboard, search, assistant, mic mute, Game Mode, tasbeeh, prayer times — pick and order your own.
- **Focus tools** one click away, together with the browser extension's site blocking and feed hiding.
- **"Kinora can help"**: gentle, rate-limited suggestions with a soft edge wave — for example, offering to download a video you are watching.
- Attached or floating style, three sizes, opacity, per-monitor placement; drag it along the top edge while it is open.

<p align="center"><img src="docs/media/notch-recorder.png" width="480" alt="Start a recording from the notch"></p>

## Record, edit and export

<p align="center"><img src="docs/media/auto-zoom.gif" width="640" alt="Auto zoom follows the clicks in the studio editor"></p>

1. **Record** a display, a window or an area, with webcam, microphone and system audio. Hardware encoding (NVENC, Quick Sync, AMF) with an x264 fallback. The cursor, clicks and shortcut keys are recorded separately, so they stay editable.
2. **Edit** in the studio editor. It opens with everything already applied:
   - automatic zooms on your clicks with smooth spring animation, plus manual zoom blocks;
   - a smoothed cursor, click ripples or a cursor icon, shortcut and mouse-button overlays;
   - gradient or solid backgrounds, padding, rounded corners and a shadow;
   - a webcam bubble that shrinks while zoomed;
   - text overlays, blur / pixelate / highlight regions, cuts and splits;
   - **offline auto captions** in Arabic and English (opt-in; the open-source speech model downloads only when you ask).
3. **Export** MP4 from 720p up to 4K at 30 or 60 fps with the bitrate you choose, or a GIF, then copy the result straight to the clipboard.

<p align="center"><img src="docs/media/editor.png" width="820" alt="The studio editor with background, padding, shadow and an auto zoom block"></p>

<table>
<tr>
<td width="40%"><img src="docs/media/recorder.png" alt="Recorder window"></td>
<td>

**Also in Media**

- **Screenshots** (Win+Shift+A): frozen multi-monitor capture, annotations, blur, **OCR** (Arabic + English), and a colour picker with a magnifier.
- **Compress videos**: lower the bitrate of videos you already have.
- **Quran player** with ayah-by-ayah audio, translations, offline download and media keys.

</td>
</tr>
</table>

## Audio studio

Record your voice and/or computer sound, or open any audio or video file, then clean it up.

<p align="center"><img src="docs/media/audio-studio.png" width="820" alt="Audio studio with waveform, one-click presets, clean-up and EQ"></p>

- Waveform editing: select, delete, keep, split, speed, markers.
- One-click **silence removal** and **trim silent start & end**.
- Voice clean-up: noise removal, enhancement, compressor, de-esser, rumble filter; Natural, Studio, Podcast and Broadcast presets.
- EQ presets and a 10-band EQ, loudness targets (-14, -16, -23 LUFS), effects, stereo width and fades.
- Export MP3, M4A, WAV, FLAC, OGG or Opus.

## Voice and text assistant

Ask Kinora to do things by voice or by typing in the notch: *"Start a 25-minute timer"*, *"Mute my microphone"*, *"شغّل مؤقت ربع ساعة"*.

- **Speech recognition runs offline** on your PC (Arabic and English), and listening stops by itself when you pause.
- Optional **wake word**: say *"Kinora"* and start talking, no key needed (off by default).
- It uses Kinora's own tools: timers, recording, screenshots, downloads, notes, tasks, settings, cleanup and more. **Risky actions always wait for your Yes** in the notch.
- Bring your own AI: Anthropic Claude, OpenAI, Gemini, OpenRouter, Groq, Mistral, DeepSeek, xAI, Ollama or any OpenAI-compatible server — or your Claude Code subscription. Keys are stored in Windows Credential Manager.
- A built-in **MCP server** (`kinora.exe --mcp`) lets desktop AI agents use Kinora's tools too.
- **Automations** run Kinora actions on a schedule or trigger.

<p align="center"><img src="docs/media/automations.png" width="760" alt="Automations"></p>

## Games and performance

<p align="center"><img src="docs/media/game-mode.png" width="760" alt="Game Mode"></p>

- **Game Mode** detects games automatically (Steam, Epic, Xbox, GOG, Ubisoft, EA), raises their priority, switches to a high-performance power plan, turns on Do Not Disturb, hides the notch, tightens timer resolution and can free RAM — then puts everything back. It never touches anti-cheat.
- **App profiles**: per-app settings that apply while an app runs.
- **Startup apps** with their real impact, and **What's slowing my PC**.
- **Network**: adapters and throughput, per-app connections and traffic, speed test, DNS switcher, game ping.
- **Temperatures & health**: GPU, CPU, memory (with an XMP hint), disk SMART health and battery wear — without installing a driver.
- **Windows tweaks** for privacy, ads, AI features, background apps and Explorer, each one journaled and undoable, with an optional restore point.

<table>
<tr>
<td><img src="docs/media/health.png" alt="Temperatures and health"></td>
<td><img src="docs/media/tweaks.png" alt="Windows tweaks"></td>
</tr>
</table>

## Cleaning and disk

<p align="center"><img src="docs/media/cleaner.png" width="760" alt="Cleaner"></p>

- **Cleaner**: Recycle Bin, temp files, browser and shader caches, package-manager caches, crash dumps, app caches, old app versions, updater leftovers and game logs, with sizes shown before you clean. It never touches your documents, history or passwords.
- **Big items**, **developer build folders** (node_modules, target, build output) and git worktrees.
- **Disk space** map with select-and-delete (to the Recycle Bin).
- **Uninstaller** that checks the app is really gone and removes its leftovers.

## Productivity

<table>
<tr>
<td><img src="docs/media/downloads.png" alt="Download manager"></td>
<td><img src="docs/media/archives.png" alt="Archives"></td>
</tr>
<tr>
<td><img src="docs/media/text-expander.png" alt="Text expander"></td>
<td><img src="docs/media/window-tools.png" alt="Window tools"></td>
</tr>
</table>

- **Download manager**: several connections per file; resume after pauses, restarts and network loss; queue, speed limit and checksums. Video and audio downloads (playlists too, in any quality) through yt-dlp, and silent downloads with a progress ring in the notch.
- **Archives**: open and extract ZIP, 7z, RAR, TAR, GZ, XZ, BZ2 and ZST; create ZIP (AES-256), 7z (encrypted names), TAR.GZ and TAR.ZST. Protected against zip-slip, links and zip bombs.
- **Clipboard history**, and **quick search** (Alt+Space) across tools, settings and files.
- **Text expander**: type `;sig` and get your signature, with placeholders, Arabic and multi-line text.
- **Window tools**: snap-layout picker, move to the other monitor, always on top, minimise all / bring back, compact system monitor.
- **Workspaces**: save and restore sets of apps with their window positions on every monitor.
- **Notes** (Markdown, pinned, searchable) and **tasks** in the notch.
- **PDF reader and tools**: a smart reader with annotations and optional AI help; merge, split, rotate, images to PDF.
- **Image tools**, **bulk renamer**, **downloads organizer**, and an **Explorer menu** in the first-level Windows 11 context menu.
- **Send to phone**: share files over your Wi-Fi with a QR code, with no app or cable.
- **Developer tools**: listening ports with their programs, dev servers, and hosts file and environment variable editors.

<p align="center"><img src="docs/media/images.png" width="760" alt="Image tools"></p>

## Wellbeing and faith

<table>
<tr>
<td><img src="docs/media/eye-care.png" alt="Eye care and breaks"></td>
<td><img src="docs/media/prayer.png" alt="Prayer times"></td>
</tr>
</table>

- **Screen time** per app and site, with categories and goals, stored only on your PC.
- **Eye care & posture breaks** that respect calls, games and full-screen video.
- **Prayer times** (offline calculation, many methods), Hijri date, adhan, adhkar, tasbeeh, ayah of the day, and the **Quran** player.

<p align="center"><img src="docs/media/quran.png" width="760" alt="Quran player"></p>

## Browser extension

A companion extension for Chrome and Edge (`browser-extension/`), controlled from Kinora's settings:

- **Download with Kinora** for files, videos and YouTube (including audio only).
- Save all the images on a page, and copy text from images (OCR).
- **Focus tools**: block distracting sites, hide feeds, shorts and recommendations, and set limits — switched on from the app or the notch.

## All features at a glance

| Area | Tools |
|---|---|
| **Notch** | Live activities (now playing, timers, stopwatch, alarms, Pomodoro focus, recording, downloads, Quran, YouTube audio) · quick actions you choose · tasks · quick note · focus tools · "Kinora can help" suggestions · attached or floating style, sizes, opacity, per-monitor |
| **Media** | Screen recorder (display, window, area, webcam, mic, system audio) · studio editor (auto zoom, cursor smoothing, click and key overlays, backgrounds, webcam bubble, text, blur / pixelate / highlight, cuts) · offline auto captions (Arabic, English) · MP4 / GIF export with bitrate control · audio studio · screenshots with annotations, OCR and colour picker · compress videos · Quran player |
| **Assistant** | Offline speech-to-text (Arabic, English) · "Kinora" wake word · typed requests in the notch · confirmation for risky actions · 10+ AI providers or your Claude Code subscription · MCP server · automations |
| **Games & performance** | Game Mode (auto-detect, priority, power plan, Do Not Disturb, timer resolution, free RAM, overlay) · app profiles · startup apps · what's slowing my PC · network (throughput, per-app traffic, speed test, DNS switcher, game ping) · temperatures & health (GPU, CPU, RAM, disk SMART, battery) · undoable Windows tweaks |
| **Cleaning & disk** | Cleaner (caches, temp, crash dumps, old app versions, updaters, game logs) · big items · developer build folders and git worktrees · disk space map · uninstaller with leftover cleanup |
| **Productivity** | Download manager (multi-connection, resume, queue, speed limit, video and playlist downloads) · archives (ZIP, 7z, RAR, TAR, GZ, XZ, BZ2, ZST) · clipboard history · quick search · text expander · automations · window tools and snap layouts · workspaces · notes · PDF reader and tools · image tools · send to phone |
| **Developer & files** | Bulk renamer · downloads organizer · Explorer context-menu entry · developer tools (ports and their programs, dev servers, hosts file, environment variables) |
| **Wellbeing & faith** | Screen time per app and site · eye care and posture breaks · prayer times, Hijri date, adhan, adhkar, tasbeeh, ayah of the day |
| **Audio** | Mic mute hotkey and indicator · push-to-talk · audio device hotkeys · per-app volume · YouTube audio-only listening |
| **Browser extension** | Download with Kinora (files, videos, YouTube, audio only) · save page images · OCR · focus tools (block sites, hide feeds and shorts, limits) |
| **Everywhere** | One hub with deep search across tools, settings and notes · collapsible groups · English, Arabic (RTL) and Turkish · runs as administrator on request · everything Kinora changes in Windows can be undone |

## Install

1. Download `Kinora.zip` from the [latest release](https://github.com/drsamiadel/kinora/releases/latest).
2. Extract it anywhere (for example `C:\Kinora`) and run `kinora.exe`.
3. FFmpeg is included in the `bin` folder; recording, editing, compression and captions use it automatically.
4. Updates install from inside Kinora: when a new version is out, the notch asks you, then Kinora downloads a small update package (without FFmpeg) and restarts.

Requirements: Windows 10 2004 or newer (Windows 11 recommended), x64.

Kinora can start with Windows, run as administrator through a Task Scheduler task (for Game Mode and the admin cleaner), and add itself to the Explorer menu — each only when you turn it on in Settings.

## Default shortcuts

Every shortcut can be changed in Settings.

| Action | Keys |
|---|---|
| Start / stop recording | Ctrl+Shift+R |
| Screenshot | Win+Shift+A |
| Talk to Kinora (hold, or tap to start and stop) | Win+Alt+Space |
| Quick note | Win+Alt+Q |
| Quick add a task | Win+Alt+J |
| Expand / collapse the notch | Win+Alt+N |
| Quick search | Alt+Space |
| Game Mode on / off | Ctrl+Alt+G |
| Game overlay | Ctrl+Shift+O |
| Mute microphone | Ctrl+Alt+M |

## Privacy

- No telemetry, no account, no ads.
- Once a day Kinora asks GitHub whether a new version is out (Settings → General → Check for updates). It installs nothing until you press **Update now**.
- Settings, screen time and history live in `%APPDATA%\Kinora`, and notes in `Documents\Kinora Notes`.
- Speech-to-text, OCR, captions and prayer times run locally.
- The assistant and smart PDF help talk to an AI provider **only** if you add one, and you can choose to send only "done / failed" instead of tool results.
- The browser extension talks only to Kinora on your own PC (native messaging), with strict message validation.

## Build from source

Requirements:

- [Rust](https://rustup.rs) (stable, MSVC toolchain).
- Visual Studio 2022 Build Tools with **Desktop development with C++**. It includes CMake, which builds whisper.cpp for speech recognition.
- FFmpeg next to the built `kinora.exe`, in a `bin\` folder beside it, or on `PATH` (`winget install Gyan.FFmpeg`).

```powershell
git clone https://github.com/drsamiadel/kinora
cd kinora
cargo run --release -p kinora
```

If CMake is not on `PATH`, copy `.cargo/config.example.toml` to `.cargo/config.toml` and point `CMAKE` at it.

### macOS

Requirements: macOS 14.4 or newer, Rust, `ffmpeg` and `cmake` (`brew install ffmpeg cmake`).

```bash
scripts/bundle-macos.sh --install
```

This builds `Kinora.app`, signs it with your Apple Development identity when you have one (so the
Screen Recording / Microphone permissions survive rebuilds) and copies it to `/Applications`. On a
Mac, Kinora is the recorder, the video editor and the audio studio, plus a notch that grows out of
the MacBook's own notch: invisible when idle, small "wings" beside the camera while something is
live (recording, timer, music), and a card when you rest the pointer on it (Home with clock,
now playing and recording controls; Timer; Tasks). *Record → Open the Notch* (Ctrl+Option+N)
opens it from the keyboard. The hub opens with the tools that work on both systems; Windows-only tools (cleaner, tweaks, Game Mode…) stay on Windows.
Settings and logs are in `~/Library/Application Support/Kinora/`.

Useful switches: `kinora.exe --mcp` (MCP server on stdio), `kinora.exe --ask "start a 25 minute timer"`, `kinora.exe --quit`.

Run the tests with `cargo test --workspace`.

## Project layout

A Cargo workspace: `app/` is the executable (hub, settings, editors and tool windows in GPUI), and each feature is its own crate in `crates/`.

| Crates | What they do |
|---|---|
| `kinora-shell-core` | shell-thread runtime, modules, settings, i18n, hotkeys, overlays |
| `kinora-notch` | the notch and its live activities |
| `kinora-capture`, `kinora-render`, `kinora-motion`, `kinora-media`, `kinora-project` | recording, compositor, cursor and zoom motion, encoding, projects |
| `kinora-captions` | offline speech recognition (whisper.cpp) and model download |
| `kinora-assistant`, `kinora-agent`, `kinora-ai`, `kinora-automations` | voice/text assistant, tool registry and MCP server, AI providers, automations |
| `kinora-game`, `kinora-health`, `kinora-net`, `kinora-startup`, `kinora-tweaks` | Game Mode, hardware health, network, startup apps, tweaks and uninstaller |
| `kinora-clean` | cleaner, big items, disk map |
| `kinora-downloads`, `kinora-archive`, `kinora-files`, `kinora-pdf`, `kinora-share` | downloads, archives, file and image tools, PDF, send to phone |
| `kinora-productivity`, `kinora-snippets`, `kinora-notes`, `kinora-wintools`, `kinora-workspaces`, `kinora-devtools` | clipboard and search, text expander, notes, window tools, workspaces, developer tools |
| `kinora-wellbeing`, `kinora-faith`, `kinora-quran`, `kinora-listen`, `kinora-voice` | screen time and breaks, prayer times, Quran, YouTube audio, mic and audio tools |
| `kinora-bridge`, `kinora-explorer`, `kinora-shellext`, `kinora-hints`, `kinora-shot` | browser bridge, Explorer integration, context-menu DLL, suggestions, screenshots |

Translations live in `lang/` as plain text (`English = translation`), one file per area and language.

## Contributing

Issues and pull requests are welcome.

- Keep changes focused, and run `cargo test --workspace` before opening a pull request.
- New user-facing text goes through `tr("…")` and gets Arabic and Turkish lines in `lang/`.
- Anything that changes Windows must be journaled and undoable, and must never run unless the user asks for it.

## Support the project

Kinora is free and open source. If it saves you time, you can support its development:

<a href="https://buymeacoffee.com/samiadel"><img alt="Buy me a coffee" src="https://img.shields.io/badge/Buy%20me%20a%20coffee-samiadel-ffdd00?logo=buymeacoffee&logoColor=black&style=for-the-badge"></a>

## License

Kinora is licensed under the **GNU Affero General Public License v3.0 or later**; see [LICENSE](LICENSE) and [COPYRIGHT](COPYRIGHT).

[COPYRIGHT](COPYRIGHT) also grants an additional permission (AGPL section 7) to combine Kinora with the UnRAR library used for RAR extraction. Third-party code keeps its own license: whisper.cpp / ggml (MIT) in `third_party/`, and FFmpeg (GPL), which release builds ship as separate programs.
