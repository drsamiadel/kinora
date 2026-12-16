//! What each tool does. Arguments arrive already validated against the schema; everything that
//! touches the system is re-checked here (paths, URLs, protected processes, the settings
//! allowlist). Runs on a worker thread ([`crate::run`]).

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use kinora_shell_core::{runtime, services, settings, tr, util};
use serde_json::{json, Value};

use crate::specs::{self, SetKind, CLEANER_CATEGORIES, FOCUS_FEATURES, TOOL_PAGES};
use crate::sysinfo;

type Res = Result<Value, String>;

fn s<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(Value::as_str)
}

fn u(a: &Value, k: &str) -> Option<u64> {
    a.get(k).and_then(|v| v.as_u64().or_else(|| v.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64)))
}

fn b(a: &Value, k: &str) -> Option<bool> {
    a.get(k).and_then(Value::as_bool)
}

fn ok() -> Res {
    Ok(json!({"ok": true}))
}

/// The tool by name; `confirmed` = the user allowed this exact call.
pub fn run(name: &str, a: &Value, confirmed: bool) -> Res {
    match name {
        // ---- Computer use ----
        "look" => crate::screen::look(s(a, "window"), s(a, "query")),
        "act" => crate::screen::act(a, confirmed),
        // ---- Read ----
        "automation_schema" => match crate::automation_hooks() {
            Some(h) => Ok((h.schema)()),
            None => Err("Automations are not available".into()),
        },
        "add_automation" => match crate::automation_hooks() {
            Some(h) => {
                let spec = a.get("spec").cloned().unwrap_or(serde_json::Value::Null);
                (h.add)(&spec).map(|id| json!({"added": id, "note": "The user can edit or turn it off in Kinora → Automations"}))
            }
            None => Err("Automations are not available".into()),
        },
        "system_status" => system_status(),
        "list_tools" => Ok(json!({"tools": TOOL_PAGES.iter().map(|(id, t)| json!({"id": id, "title": tr(t)})).collect::<Vec<_>>()})),
        "get_setting" => get_setting(s(a, "key").unwrap_or("")),
        "list_tasks" => list_tasks(b(a, "include_done").unwrap_or(false)),
        "list_alarms" => list_alarms(),
        "timer_status" => notch("state", json!({})),
        "list_downloads" => list_downloads(u(a, "limit").unwrap_or(15) as usize),
        "now_playing" => now_playing(),
        "prayer_times" => prayer_times(),
        "search_files" => search_files(s(a, "query").unwrap_or(""), u(a, "limit").unwrap_or(20) as usize),
        "disk_usage" => disk_usage(s(a, "path")),
        "scan_cleaner" => scan_cleaner(&cleaner_ids(a)?),
        // ---- Safe ----
        "open_tool" => {
            let id = s(a, "id").unwrap_or("");
            if !TOOL_PAGES.iter().any(|t| t.0 == id) {
                return Err(format!("unknown tool page: {id}"));
            }
            services::open_tool(id);
            ok()
        }
        "open_settings" => open_settings(s(a, "page").unwrap_or("")),
        "start_timer" => {
            let m = u(a, "minutes").unwrap_or(5);
            let r = notch("timer", json!({"minutes": m}))?;
            if let Some(l) = s(a, "label").map(str::trim).filter(|l| !l.is_empty()) {
                services::notch_toast("\u{E823}", &kinora_shell_core::trf!("%d-minute timer", m), l, 2500);
            }
            Ok(r)
        }
        "start_stopwatch" => notch("stopwatch", json!({})),
        "start_focus" => {
            if b(a, "block_sites") == Some(true) {
                settings::set_bool(kinora_bridge::config::keys::FOCUS_POMODORO, true);
            }
            let mut args = json!({});
            if let Some(m) = u(a, "minutes") {
                args["minutes"] = m.into();
            }
            let mut r = notch("focus", args)?;
            r["blocks_sites"] = settings::get_bool(kinora_bridge::config::keys::FOCUS_POMODORO, false).into();
            Ok(r)
        }
        "add_task" => add_task(s(a, "text").unwrap_or(""), s(a, "due")),
        "add_alarm" => add_alarm(s(a, "time").unwrap_or(""), s(a, "label").unwrap_or(""), s(a, "repeat").unwrap_or("once")),
        "save_note" => {
            let body = kinora_bridge::handlers::note_text(s(a, "title").unwrap_or(""), s(a, "text").unwrap_or(""), None);
            if body.is_empty() {
                return Err("the note is empty".into());
            }
            let p = kinora_notes::save_new(&body).map_err(|e| format!("could not save the note: {e}"))?;
            Ok(json!({"saved": p.display().to_string()}))
        }
        "play_quran" => play_quran(u(a, "surah"), s(a, "reciter")),
        "pause_media" => pause_media(),
        "listen" => {
            let url = web_url(a)?;
            kinora_listen::play_url(&url);
            Ok(json!({"playing": url}))
        }
        // Silent: the download starts in the background and shows in the notch (no window),
        // like the "Download now" suggestion; without the notch the Downloads page opens.
        "download" => {
            let url = web_url(a)?;
            services::open_tool(&format!("{}{url}", kinora_downloads::quick::BG_FILE_PREFIX));
            Ok(json!({"queued": url, "shown_in": "notch"}))
        }
        "download_video" => {
            let url = web_url(a)?;
            services::open_tool(&format!("{}{url}", kinora_downloads::quick::BG_VIDEO_PREFIX));
            let mut r = json!({"queued": url, "quality": "the default video quality from Settings → Downloads"});
            if let Some(q) = s(a, "quality") {
                r["quality_hint"] = q.into();
            }
            Ok(r)
        }
        "take_screenshot" => take_screenshot(s(a, "mode").unwrap_or("area")),
        "record_screen" => record_screen(s(a, "action").unwrap_or("")),
        "toggle_game_mode" => {
            let was = services::game_active();
            kinora_game::api::toggle_game_mode();
            Ok(json!({"game_mode": if was { "ending" } else { "starting for the app in front" }}))
        }
        "mute_mic" => {
            let on = b(a, "on").unwrap_or(true);
            if !kinora_voice::mic_status().available {
                return Err("no microphone found".into());
            }
            kinora_voice::set_mic_muted(on);
            Ok(json!({"muted": on}))
        }
        "open_url" => {
            let url = web_url(a)?;
            if !util::open(&url, "", false) {
                return Err("could not open the browser".into());
            }
            Ok(json!({"opened": url}))
        }
        "open_app" => open_app(s(a, "name").unwrap_or("")),
        "focus_feature" => {
            let f = s(a, "feature").unwrap_or("");
            let on = b(a, "on").unwrap_or(true);
            let (_, key, label) = FOCUS_FEATURES.iter().find(|x| x.0 == f).ok_or_else(|| format!("unknown feature: {f}"))?;
            settings::set_bool(key, on);
            Ok(json!({"feature": f, "on": on, "label": tr(label), "note": "applies in Chrome / Edge with the Kinora extension"}))
        }
        "notch_toast" => {
            let title = s(a, "title").unwrap_or("").trim();
            let text = s(a, "text").unwrap_or("").trim();
            if services::has_notch_toast() {
                services::notch_toast("\u{E8BD}", title, text, 5000);
            } else {
                services::notify(title, text);
            }
            ok()
        }
        // ---- Confirm (the caller has the user's OK) ----
        "run_cleaner" => run_cleaner(&cleaner_ids(a)?),
        "empty_recycle_bin" => run_cleaner(&["recycle"]),
        "uninstall_app" => uninstall_app(s(a, "name").unwrap_or("")),
        "set_setting" => set_setting(s(a, "key").unwrap_or(""), a.get("value").unwrap_or(&Value::Null)),
        "delete_file" => delete_file(s(a, "path").unwrap_or("")),
        "kill_process" => kill_process(s(a, "name"), u(a, "pid")),
        "extract_archive" => {
            let p = existing_path(s(a, "path").unwrap_or(""), true)?;
            if !kinora_archive::is_archive(&p.to_string_lossy()) {
                return Err("this is not an archive Kinora can extract".into());
            }
            let route = if s(a, "dest") == Some("here") { "archive-here" } else { "archive-to" };
            services::open_tool(&format!("{route}:{}", p.display()));
            Ok(json!({"extracting": p.display().to_string(), "note": "progress and questions show in Kinora's Archives tool"}))
        }
        "compress_video" => {
            let p = existing_path(s(a, "path").unwrap_or(""), true)?;
            const VIDEO: [&str; 12] = ["mp4", "mov", "mkv", "avi", "webm", "m4v", "wmv", "flv", "ts", "mts", "m2ts", "3gp"];
            let ext = p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            if !VIDEO.contains(&ext.as_str()) {
                return Err("this is not a video file".into());
            }
            services::open_tool(&format!("compress:{}", p.display()));
            let mut r = json!({"queued": p.display().to_string(), "note": "the user picks the preset and starts it in Kinora's video compressor"});
            if let Some(pr) = s(a, "preset") {
                r["preset_hint"] = pr.into();
            }
            Ok(r)
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

// ---- helpers ---------------------------------------------------------------------------------

fn web_url(a: &Value) -> Result<String, String> {
    let url = s(a, "url").unwrap_or("").trim().to_owned();
    if !kinora_downloads::naming::is_http_url(&url) {
        return Err("only http:// and https:// addresses can be opened".into());
    }
    Ok(url)
}

fn notch(cmd: &str, args: Value) -> Res {
    let r = services::notch_command(cmd, &args.to_string())?;
    Ok(serde_json::from_str(&r).unwrap_or_else(|_| json!({"ok": true})))
}

/// An absolute, existing path (file only when `file`). Route separators (`|`) are refused.
fn existing_path(p: &str, file: bool) -> Result<PathBuf, String> {
    let p = p.trim().trim_matches('"');
    if p.contains('|') || p.contains('\0') {
        return Err("invalid path".into());
    }
    let path = PathBuf::from(p);
    if !path.is_absolute() {
        return Err("use a full path such as C:\\Users\\me\\file.zip".into());
    }
    if file && !path.is_file() {
        return Err(format!("file not found: {p}"));
    }
    if !file && !path.exists() {
        return Err(format!("not found: {p}"));
    }
    Ok(path)
}

// ---- Read tools ------------------------------------------------------------------------------

fn system_status() -> Res {
    // GPU and temperatures come from the Health tool's sampler (2 s period).
    kinora_health::live::keepalive();
    let cpu = sysinfo::cpu_load(Duration::from_millis(400));
    let adapters = kinora_net::adapters::list();
    let active = kinora_net::adapters::active(&adapters).map(|i| adapters[i].clone());
    let c0 = active.as_ref().and_then(|a| kinora_net::adapters::counters(a.index));
    let t0 = Instant::now();
    let deadline = Instant::now() + Duration::from_millis(2600);
    while !kinora_health::live::snapshot().sampled && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let snap = kinora_health::live::snapshot();
    let rate = match (c0, active.as_ref().and_then(|a| kinora_net::adapters::counters(a.index))) {
        (Some((r0, s0)), Some((r1, s1))) if t0.elapsed().as_millis() > 50 => {
            let secs = t0.elapsed().as_secs_f64();
            Some(((r1.saturating_sub(r0)) as f64 / secs, (s1.saturating_sub(s0)) as f64 / secs))
        }
        _ => None,
    };
    let mem = sysinfo::memory();
    let gpus: Vec<Value> = snap
        .gpus
        .iter()
        .map(|g| {
            json!({
                "name": g.name,
                "load_pct": g.util.map(|v| v.round()),
                "temp_c": g.temp,
                "vram_used": g.vram_used.map(sysinfo::size_text),
                "vram_total": (g.vram_total > 0).then(|| sysinfo::size_text(g.vram_total)),
            })
        })
        .collect();
    Ok(json!({
        "cpu": {
            "load_pct": cpu.or(snap.cpu.util).map(|v| v.round()),
            "name": snap.cpu_info.name,
            "temp_c": snap.cpu.temp.map(|v| v.round()),
        },
        "memory": mem.map(|(used, total, load)| json!({"used": sysinfo::size_text(used), "total": sysinfo::size_text(total), "load_pct": load})),
        "gpus": gpus,
        "drives": sysinfo::drives(),
        "battery": sysinfo::battery(),
        "network": active.map(|a| json!({
            "adapter": a.name,
            "kind": format!("{:?}", a.kind),
            "ipv4": a.ipv4,
            "connected": a.up && !a.gateways.is_empty(),
            "down_per_s": rate.map(|r| sysinfo::size_text(r.0 as u64)),
            "up_per_s": rate.map(|r| sysinfo::size_text(r.1 as u64)),
        })),
        "game_mode": services::game_active(),
    }))
}

fn get_setting(key: &str) -> Res {
    let value_of = |k: &str, kind: SetKind| -> Value {
        settings::get_value(k).unwrap_or_else(|| match kind {
            SetKind::Bool(d) => d.into(),
            SetKind::Int(d, ..) => d.into(),
            SetKind::Num(d, ..) => d.into(),
            SetKind::Str(_, d) => d.into(),
        })
    };
    let key = key.trim();
    if key.is_empty() {
        let all: Vec<Value> = specs::SETTINGS.iter().map(|(k, kind, w, what)| json!({"key": k, "value": value_of(k, *kind), "writable": w, "meaning": what})).collect();
        return Ok(json!({"settings": all}));
    }
    let (k, kind, w, what) = specs::setting(key).ok_or_else(|| format!("{key} is not a setting the agent may read"))?;
    Ok(json!({"key": k, "value": value_of(k, kind), "writable": w, "meaning": what}))
}

fn read_json_list(file: &str) -> Vec<Value> {
    let text = util::read_text(&util::data_dir().join(file)).unwrap_or_default();
    let t = text.trim_start_matches('\u{feff}').trim();
    serde_json::from_str::<Vec<Value>>(t).unwrap_or_default()
}

fn list_tasks(include_done: bool) -> Res {
    let list = read_json_list("tasks.json");
    let total = list.len();
    let tasks: Vec<Value> = list
        .iter()
        .filter(|t| include_done || !t.get("done").and_then(Value::as_bool).unwrap_or(false))
        .take(100)
        .map(|t| {
            let due = t.get("due").and_then(Value::as_i64).unwrap_or(0);
            json!({
                "text": t.get("text").and_then(Value::as_str).unwrap_or(""),
                "due": (due > 0).then(|| sysinfo::local_time(due)),
                "done": t.get("done").and_then(Value::as_bool).unwrap_or(false),
            })
        })
        .collect();
    Ok(json!({"tasks": tasks, "total_including_done": total}))
}

fn days_text(mask: u64) -> String {
    const N: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    match mask & 0x7F {
        0 => "once".into(),
        0x7F => "every day".into(),
        m => (0..7).filter(|i| m & (1 << i) != 0).map(|i| N[i]).collect::<Vec<_>>().join(", "),
    }
}

fn list_alarms() -> Res {
    let list = read_json_list("alarms.json");
    let alarms: Vec<Value> = list
        .iter()
        .take(50)
        .map(|a| {
            let next = a.get("next_at").and_then(Value::as_i64).unwrap_or(0);
            json!({
                "time": format!("{:02}:{:02}", a.get("hour").and_then(Value::as_u64).unwrap_or(0), a.get("minute").and_then(Value::as_u64).unwrap_or(0)),
                "label": a.get("label").and_then(Value::as_str).unwrap_or(""),
                "repeat": days_text(a.get("days").and_then(Value::as_u64).unwrap_or(0)),
                "on": a.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                "next_ring": (next > 0).then(|| sysinfo::local_time(next)),
            })
        })
        .collect();
    Ok(json!({"alarms": alarms, "alarms_enabled": settings::get_bool("notch.alarms", true)}))
}

fn list_downloads(limit: usize) -> Res {
    let mut list = kinora_downloads::engine().list();
    list.sort_by(|a, b| b.id.cmp(&a.id));
    let total = list.len();
    let items: Vec<Value> = list
        .iter()
        .take(limit.clamp(1, 50))
        .map(|d| {
            json!({
                "name": d.name,
                "kind": format!("{:?}", d.kind).to_lowercase(),
                "status": format!("{:?}", d.status).to_lowercase(),
                "progress_pct": d.size.filter(|s| *s > 0).map(|s| d.done.min(s) * 100 / s),
                "size": d.size.map(sysinfo::size_text),
                "speed_per_s": (d.speed > 0.0).then(|| sysinfo::size_text(d.speed as u64)),
                "eta_s": d.eta,
                "path": d.path.as_ref().map(|p| p.display().to_string()),
                "error": d.error,
            })
        })
        .collect();
    Ok(json!({"downloads": items, "total": total}))
}

fn now_playing() -> Res {
    let quran = if kinora_quran::player::player_started() {
        let v: Value = serde_json::from_str(&kinora_quran::player().snapshot().to_json()).unwrap_or(Value::Null);
        let keep = ["playing", "state", "surah", "surah_name", "surah_name_en", "ayah", "reciter_name", "progress", "error"];
        match v {
            Value::Object(m) => Value::Object(m.into_iter().filter(|(k, _)| keep.contains(&k.as_str())).collect()),
            _ => Value::Null,
        }
    } else {
        Value::Null
    };
    let listen = kinora_listen::player::started().map(|p| p.snapshot()).filter(|s| s.state != kinora_listen::State::Idle).map(|s| {
        json!({
            "state": s.state,
            "title": s.title,
            "channel": s.channel,
            "page_url": s.page_url,
            "position_s": s.position_now(util::now()).round(),
            "duration_s": s.duration.round(),
        })
    });
    Ok(json!({"quran": quran, "listen": listen, "windows_media": sysinfo::media_now()}))
}

fn prayer_times() -> Res {
    let loc = kinora_faith::location();
    let day = kinora_faith::today();
    let times: Vec<Value> = kinora_faith::NAMES.iter().enumerate().map(|(i, n)| json!({"name": n, "time": kinora_faith::fmt_hm(day.local[i])})).collect();
    let next = kinora_faith::next_prayer().map(|(i, at)| {
        json!({"name": kinora_faith::NAMES[i], "at": sysinfo::local_time(at), "in_minutes": ((at - sysinfo::epoch_now()).max(0) + 59) / 60})
    });
    Ok(json!({
        "location": loc.name,
        "location_guessed": loc.guessed,
        "date": kinora_faith::date_key(day.date),
        "times": times,
        "next": next,
    }))
}

fn search_files(q: &str, limit: usize) -> Res {
    use kinora_productivity::search::{files, Kind};
    let gen = files::request(q.trim());
    let deadline = Instant::now() + Duration::from_secs(7);
    loop {
        if let Some(hits) = files::take(gen) {
            let total = hits.len();
            let items: Vec<Value> = hits
                .into_iter()
                .take(limit.clamp(1, 50))
                .map(|h| json!({"path": h.target, "name": h.title, "folder": h.kind == Kind::Folder}))
                .collect();
            return Ok(json!({"results": items, "total": total}));
        }
        if Instant::now() > deadline {
            files::cancel();
            return Err("Windows Search did not answer in time (is the Windows Search service running?)".into());
        }
        std::thread::sleep(Duration::from_millis(60));
    }
}

/// Bounded size summary of a folder: children sizes (deepest walk within the time budget).
fn disk_usage(path: Option<&str>) -> Res {
    use std::os::windows::fs::MetadataExt;
    let root = match path {
        Some(p) => existing_path(p, false)?,
        None => std::env::var_os("USERPROFILE").map(PathBuf::from).ok_or("no profile folder")?,
    };
    if !root.is_dir() {
        return Err("not a folder".into());
    }
    const BUDGET: Duration = Duration::from_secs(14);
    const REPARSE: u32 = 0x400;
    let deadline = Instant::now() + BUDGET;
    let mut partial = false;
    let mut entries: Vec<(String, u64, bool)> = Vec::new();
    let rd = std::fs::read_dir(&root).map_err(|e| format!("cannot read {}: {e}", root.display()))?;
    let children: Vec<_> = rd.flatten().collect();
    for e in children {
        let Ok(md) = std::fs::symlink_metadata(e.path()) else { continue };
        if md.file_attributes() & REPARSE != 0 {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        if md.is_dir() {
            let mut size = 0u64;
            let mut stack = vec![e.path()];
            while let Some(d) = stack.pop() {
                if Instant::now() > deadline {
                    partial = true;
                    break;
                }
                let Ok(rd) = std::fs::read_dir(&d) else { continue };
                for c in rd.flatten() {
                    let Ok(m) = c.metadata() else { continue };
                    if m.file_attributes() & REPARSE != 0 {
                        continue;
                    }
                    if m.is_dir() {
                        stack.push(c.path());
                    } else {
                        size += m.len();
                    }
                }
            }
            entries.push((name, size, true));
        } else {
            entries.push((name, md.len(), false));
        }
    }
    entries.sort_by(|a, b| b.1.cmp(&a.1));
    let total: u64 = entries.iter().map(|e| e.1).sum();
    let top: Vec<Value> = entries.iter().take(20).map(|(n, s, d)| json!({"name": n, "size": sysinfo::size_text(*s), "bytes": s, "folder": d})).collect();
    Ok(json!({"path": root.display().to_string(), "total": sysinfo::size_text(total), "items": top, "entries": entries.len(), "partial": partial}))
}

fn cleaner_ids(a: &Value) -> Result<Vec<&'static str>, String> {
    match a.get("categories").and_then(Value::as_array) {
        Some(list) => {
            let mut v = Vec::new();
            for x in list.iter().filter_map(Value::as_str) {
                let id = CLEANER_CATEGORIES.iter().copied().find(|c| *c == x).ok_or_else(|| format!("unknown cleaner category: {x}"))?;
                if !v.contains(&id) {
                    v.push(id);
                }
            }
            Ok(v)
        }
        None => Ok(CLEANER_CATEGORIES.iter().copied().filter(|id| kinora_clean::categories::category(id).is_some_and(|c| c.enabled())).collect()),
    }
}

fn cat_label(id: &str) -> String {
    kinora_clean::categories::category(id).map(|c| tr(c.label)).unwrap_or_else(|| id.to_owned())
}

fn scan_cleaner(ids: &[&str]) -> Res {
    if ids.is_empty() {
        return Err("no cleaner categories are switched on".into());
    }
    let days = kinora_clean::engine::download_days();
    let r = kinora_clean::categories::run_categories(ids, true, false, days, None, |_, _| {});
    let per: Vec<Value> = ids
        .iter()
        .map(|id| {
            let st = r.per.get(*id).copied().unwrap_or_default();
            json!({"id": id, "label": cat_label(id), "size": sysinfo::size_text(st.bytes), "files": st.files})
        })
        .collect();
    Ok(json!({"categories": per, "total": sysinfo::size_text(r.total), "deleted_nothing": true}))
}

fn open_settings(page: &str) -> Res {
    let page = page.trim();
    if page.is_empty() {
        services::open_settings("");
        return ok();
    }
    let pages = settings::pages();
    let hit = pages.iter().find(|p| p.title.eq_ignore_ascii_case(page) || tr(&p.title).eq_ignore_ascii_case(page));
    match hit {
        Some(p) => {
            services::open_settings(&p.title);
            Ok(json!({"opened": p.title}))
        }
        None => Err(format!("no settings page named {page}; pages: {}", pages.iter().map(|p| p.title.as_str()).collect::<Vec<_>>().join(", "))),
    }
}

fn add_task(text: &str, due: Option<&str>) -> Res {
    use kinora_bridge::handlers::{append_task_file, task_line, TASK_EVENT};
    let mut t = text.trim().to_owned();
    if let Some(d) = due.map(str::trim).filter(|d| !d.is_empty()) {
        t = format!("{t} {d}");
    }
    let line = task_line(&t);
    if line.is_empty() {
        return Err("the task is empty".into());
    }
    // The notch keeps the list in memory while it runs: it must add the task itself.
    let (tx, rx) = mpsc::channel();
    let l2 = line.clone();
    runtime::post(move || {
        let notch = runtime::module_ids().contains(&"notch");
        if notch {
            runtime::emit(TASK_EVENT, &l2);
        }
        let _ = tx.send(notch);
    });
    match rx.recv_timeout(Duration::from_secs(3)) {
        Ok(true) => Ok(json!({"added": line})),
        _ => {
            append_task_file(&util::data_dir().join("tasks.json"), &line)?;
            Ok(json!({"added": line, "note": "saved to the task list; the notch is off, so no reminder pops up"}))
        }
    }
}

/// `"HH:MM"` (also `"H:MM"`, `"HHMM"`) → (hour, minute).
pub fn parse_hm(t: &str) -> Option<(u32, u32)> {
    let t = t.trim();
    let (h, m) = match t.split_once(':') {
        Some((h, m)) => (h, m),
        None if t.len() == 4 => t.split_at(2),
        None => return None,
    };
    let (h, m): (u32, u32) = (h.trim().parse().ok()?, m.trim().parse().ok()?);
    (h < 24 && m < 60 && t.chars().all(|c| c.is_ascii_digit() || c == ':')).then_some((h, m))
}

/// Repeat name → days mask (bit 0 = Sunday … bit 6 = Saturday).
pub fn repeat_mask(r: &str) -> u8 {
    match r {
        "daily" => 0x7F,
        "weekdays" => 0b011_1110,
        "weekends" => 0b100_0001,
        _ => 0,
    }
}

fn add_alarm(time: &str, label: &str, repeat: &str) -> Res {
    let (hour, minute) = parse_hm(time).ok_or("time must be HH:MM (24-hour), e.g. 06:30")?;
    let r = notch("alarm", json!({"hour": hour, "minute": minute, "label": label.trim(), "days": repeat_mask(repeat)}))?;
    let next = r.get("next_at").and_then(Value::as_i64).filter(|t| *t > 0).map(sysinfo::local_time);
    Ok(json!({"time": format!("{hour:02}:{minute:02}"), "repeat": days_text(repeat_mask(repeat) as u64), "next_ring": next}))
}

fn play_quran(surah: Option<u64>, reciter: Option<&str>) -> Res {
    if let Some(r) = reciter.map(str::trim).filter(|r| !r.is_empty()) {
        if !r.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) || !r.contains('.') {
            return Err("reciter must be an id like ar.alafasy".into());
        }
        kinora_quran::set_reciter(r);
    }
    let p = kinora_quran::player();
    match surah {
        Some(n) => p.play_surah(n.clamp(1, 114) as u16, 1),
        None => p.play(),
    }
    Ok(json!({"playing": true, "surah": surah, "reciter": kinora_quran::reciter()}))
}

fn pause_media() -> Res {
    let mut paused = Vec::new();
    if kinora_quran::player::player_started() && kinora_quran::player().snapshot().playing {
        kinora_quran::player().pause();
        paused.push("quran");
    }
    if let Some(p) = kinora_listen::player::started() {
        if p.snapshot().state == kinora_listen::State::Playing {
            p.pause();
            paused.push("listen");
        }
    }
    if sysinfo::media_pause() {
        paused.push("windows_media");
    }
    Ok(json!({"paused": paused}))
}

fn take_screenshot(mode: &str) -> Res {
    if mode == "area" {
        services::open_tool("shot-capture");
        return Ok(json!({"opened": "area selection", "note": "the user selects the region; the editor opens after"}));
    }
    let f = kinora_shot::capture::grab(kinora_shot::Mode::Shot)?;
    let m = f.monitors.iter().find(|m| m.primary).or(f.monitors.first()).ok_or("no screen found")?;
    let p = kinora_shot::output::save(&m.img)?;
    Ok(json!({"saved": p.display().to_string()}))
}

fn record_screen(action: &str) -> Res {
    let rec = crate::module::recording();
    match action {
        "start" => {
            if rec != crate::module::Rec::Idle {
                return Err("Kinora is already recording".into());
            }
            services::open_tool("record-start");
            Ok(json!({"recording": "starting (after the countdown)"}))
        }
        "stop" => {
            if rec == crate::module::Rec::Idle {
                return Err("Kinora is not recording".into());
            }
            services::open_tool("record-toggle");
            Ok(json!({"recording": "stopping; the editor opens with the video"}))
        }
        "pause" => {
            if rec == crate::module::Rec::Idle {
                return Err("Kinora is not recording".into());
            }
            services::open_tool("record-pause");
            Ok(json!({"recording": if rec == crate::module::Rec::Paused { "resuming" } else { "pausing" }}))
        }
        _ => Err("action must be start, stop or pause".into()),
    }
}

fn open_app(name: &str) -> Res {
    use kinora_productivity::search::{self, Kind};
    let name = name.trim();
    let best = search::search(name).into_iter().filter(|h| h.kind == Kind::App && h.score > 0.0).max_by(|a, b| a.score.total_cmp(&b.score));
    let Some(hit) = best else { return Err(format!("no installed app matches {name}")) };
    let title = hit.title.clone();
    search::run(hit, false, false);
    Ok(json!({"started": title}))
}

// ---- Confirm tools ---------------------------------------------------------------------------

fn run_cleaner(ids: &[&str]) -> Res {
    use kinora_clean::categories;
    if ids.is_empty() {
        return Err("no cleaner categories are switched on".into());
    }
    if !categories::try_busy() {
        return Err("a cleanup is already running".into());
    }
    let days = kinora_clean::engine::download_days();
    kinora_clean::fsutil::log_line(format!("agent cleanup: {}", ids.join(",")));
    let r = categories::run_categories(ids, false, false, days, None, |_, _| {});
    categories::end_busy();
    kinora_clean::engine::mark_run();
    kinora_clean::engine::announce(r.total, r.admin_skipped);
    let per: Vec<Value> = ids.iter().map(|id| json!({"id": id, "label": cat_label(id), "freed": sysinfo::size_text(r.per.get(*id).map(|s| s.bytes).unwrap_or(0))})).collect();
    Ok(json!({"freed": sysinfo::size_text(r.total), "categories": per}))
}

fn uninstall_app(name: &str) -> Res {
    use kinora_tweaks::programs::{self, Kind};
    use kinora_tweaks::uninstall;
    let want = name.trim().to_lowercase();
    let all = programs::list_all();
    let exact: Vec<_> = all.iter().filter(|p| p.name.to_lowercase() == want).collect();
    let found: Vec<_> = if exact.is_empty() { all.iter().filter(|p| p.name.to_lowercase().contains(&want)).collect() } else { exact };
    let p = match found.as_slice() {
        [] => return Err(format!("no installed program is called {name}")),
        [p] => (*p).clone(),
        many => {
            let names: Vec<&str> = many.iter().take(10).map(|p| p.name.as_str()).collect();
            return Err(format!("several programs match; say which one: {}", names.join("; ")));
        }
    };
    if p.kind == Kind::Store {
        // Store apps have no wizard (removal would be silent): let the user do it.
        util::open("ms-settings:appsfeatures", "", false);
        return Ok(json!({"program": p.name, "note": "a Store app: Windows Settings → Apps opened so the user can uninstall it there"}));
    }
    if p.uninstall.trim().is_empty() {
        return Err(format!("{} has no uninstaller", p.name));
    }
    services::open_tool("uninstall");
    uninstall::list();
    let deadline = Instant::now() + Duration::from_secs(25);
    while !uninstall::snapshot().listed || uninstall::snapshot().programs.iter().all(|x| x.id != p.id) {
        if Instant::now() > deadline {
            return Err("the program list did not load in time".into());
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    // The official, interactive uninstaller (never the quiet command).
    uninstall::uninstall(&p.id, false);
    Ok(json!({"program": p.name, "started": "the program's own uninstaller (the user goes through it)"}))
}

fn set_setting(key: &str, v: &Value) -> Res {
    let (k, kind, writable, _) = specs::setting(key.trim()).ok_or_else(|| format!("{key} is not a setting the agent may change"))?;
    if !writable {
        return Err(format!("{k} can only be changed in Settings"));
    }
    match kind {
        SetKind::Bool(_) => settings::set_bool(k, v.as_bool().ok_or("value must be true or false")?),
        SetKind::Int(_, lo, hi) => {
            let n = v.as_i64().ok_or("value must be a whole number")?;
            if n < lo || n > hi {
                return Err(format!("value must be between {lo} and {hi}"));
            }
            settings::set_int(k, n as i32);
        }
        SetKind::Num(_, lo, hi) => {
            let n = v.as_f64().ok_or("value must be a number")?;
            if !(lo..=hi).contains(&n) {
                return Err(format!("value must be between {lo} and {hi}"));
            }
            settings::set_num(k, n);
        }
        SetKind::Str(max, _) => {
            let t = v.as_str().ok_or("value must be text")?;
            if t.chars().count() > max || t.chars().any(char::is_control) {
                return Err(format!("value must be at most {max} characters, one line"));
            }
            if k == kinora_quran::keys::RECITER {
                if !t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) || !t.contains('.') {
                    return Err("reciter must be an id like ar.alafasy".into());
                }
                kinora_quran::set_reciter(t);
            } else {
                settings::set_str(k, t);
            }
        }
    }
    Ok(json!({"key": k, "value": settings::get_value(k)}))
}

fn delete_file(p: &str) -> Res {
    let path = existing_path(p, false)?;
    let canon = std::fs::canonicalize(&path).map_err(|e| e.to_string())?;
    let shown = canon.display().to_string();
    let shown = shown.strip_prefix(r"\\?\").unwrap_or(&shown).to_owned();
    let path = PathBuf::from(&shown);
    if path.parent().is_none() || path.components().count() <= 2 {
        return Err("drive roots are not deleted".into());
    }
    kinora_clean::safety::check_user_delete(&path).map_err(|e| e.to_string())?;
    if let Some(why) = kinora_clean::safety::protected(&path) {
        return Err(format!("protected: {why}"));
    }
    if is_kinora_data(&path) {
        return Err("Kinora's own files are not deleted".into());
    }
    if !kinora_clean::fsutil::recycle(std::slice::from_ref(&path)) {
        return Err("could not move it to the Recycle Bin (in use, or no permission)".into());
    }
    Ok(json!({"recycled": shown, "undo": "restore it from the Recycle Bin"}))
}

fn is_kinora_data(p: &Path) -> bool {
    let d = util::data_dir();
    let lower = |x: &Path| x.display().to_string().to_lowercase();
    let (p, d) = (lower(p), lower(&d));
    p == d || p.starts_with(&format!("{}\\", d.trim_end_matches('\\')))
}

/// May the agent end this process? (`Err` = why not.)
pub fn kill_allowed(name: &str, pid: u32) -> Result<(), String> {
    let n = name.to_lowercase();
    if let Some(l) = kinora_startup::protected::lock_for(&n, pid) {
        return Err(format!("{name} is protected: {}", l.reason()));
    }
    if kinora_game::lists::never_touch(&n) {
        return Err(format!("{name} is protected (Windows, anti-cheat or a game launcher)"));
    }
    Ok(())
}

fn kill_process(name: Option<&str>, pid: Option<u64>) -> Res {
    let procs = kinora_startup::procs::query();
    let targets: Vec<_> = match (pid, name.map(str::trim).filter(|n| !n.is_empty())) {
        (Some(pid), _) => procs.iter().filter(|p| p.pid as u64 == pid).collect(),
        (None, Some(n)) => {
            let n = n.to_lowercase();
            let with_exe = if n.ends_with(".exe") { n.clone() } else { format!("{n}.exe") };
            procs.iter().filter(|p| p.name.to_lowercase() == n || p.name.to_lowercase() == with_exe).collect()
        }
        (None, None) => return Err("give the program name or the pid".into()),
    };
    if targets.is_empty() {
        return Err("no such process is running".into());
    }
    for p in &targets {
        kill_allowed(&p.name, p.pid)?;
    }
    let ids: Vec<(u32, i64)> = targets.iter().map(|p| (p.pid, p.create)).collect();
    let d = kinora_startup::actions::terminate(&ids);
    Ok(json!({"process": targets[0].name, "ended": d.ok, "failed": d.failed, "protected": d.locked}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hm_and_repeat() {
        assert_eq!(parse_hm("06:30"), Some((6, 30)));
        assert_eq!(parse_hm("6:05"), Some((6, 5)));
        assert_eq!(parse_hm("2359"), Some((23, 59)));
        assert_eq!(parse_hm("24:00"), None);
        assert_eq!(parse_hm("7pm"), None);
        assert_eq!(parse_hm("12:60"), None);
        assert_eq!(repeat_mask("daily"), 0x7F);
        assert_eq!(days_text(repeat_mask("weekdays") as u64), "Mon, Tue, Wed, Thu, Fri");
        assert_eq!(days_text(repeat_mask("weekends") as u64), "Sun, Sat");
        assert_eq!(days_text(0), "once");
    }

    #[test]
    fn protected_processes_refused() {
        for n in ["csrss.exe", "lsass.exe", "explorer.exe", "svchost.exe", "kinora.exe", "vgc.exe", "steam.exe", "EasyAntiCheat.exe", "dwm.exe"] {
            assert!(kill_allowed(n, 1234).is_err(), "{n}");
        }
        assert!(kill_allowed("anything.exe", 4).is_err());
        assert!(kill_allowed("notepad.exe", 1234).is_ok());
    }

    #[test]
    fn paths_checked() {
        assert!(existing_path("relative\\x.txt", false).is_err());
        assert!(existing_path("C:\\a|b", false).is_err());
        assert!(existing_path("C:\\definitely-not-here-kinora\\x.zip", true).is_err());
        assert!(is_kinora_data(&util::data_dir().join("shell.json")));
        assert!(!is_kinora_data(Path::new("C:\\Users\\x\\Documents")));
    }
}
