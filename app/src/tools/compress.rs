//! "Compress videos": make existing videos smaller. Add files (picker or drag & drop), see each
//! file's length, resolution, bitrate and size (ffprobe), pick a target (preset, bitrate or file
//! size), an optional resolution cap, H.264 / H.265, hardware encoding and the audio handling,
//! then run the queue with per-file progress, cancel and an honest result line. Originals are
//! never touched. Logic: `kinora_project::compress` (ffmpeg / ffprobe without a console window).

use super::ui_rows::{hrow, note, row_shell, text_col};
use super::rename::{caption, drop_zone, page_head, panel, rtl, small, status_line};
use super::{Group, ToolInfo};
use crate::rtl_text::{t, tf};
use crate::settings_ui::{TextEvent, TextField};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_project::compress::{self, AudioMode, Codec, Failure, Options, OutDir, Outcome, Preset, ResCap, Skip, Target, VideoInfo};
use kinora_project::encode::{fmt_bitrate, fmt_size};
use kinora_shell_core::{tr, trf};
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub const INFO: ToolInfo = ToolInfo { id: "compress", title: "Compress videos", icon: "film", group: Group::Media };

pub fn view(window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| CompressView::new(window, cx)).into()
}

/// Paths waiting for the view (`compress:<paths>` requests).
static REQUESTS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// `compress:<path>|<path>` (command line / Explorer): queue the files and open the tool.
pub fn open_request(cx: &mut App, id: &str) {
    if let Some(rest) = id.strip_prefix("compress:") {
        REQUESTS.lock().extend(rest.split('|').map(str::trim).filter(|p| !p.is_empty()).map(PathBuf::from));
    }
    crate::hub::open(cx, Some(INFO.id));
}

const VIDEO_EXTS: [&str; 12] = ["mp4", "mov", "mkv", "avi", "webm", "m4v", "wmv", "flv", "ts", "mts", "m2ts", "3gp"];

fn is_video(p: &Path) -> bool {
    p.extension().map(|e| VIDEO_EXTS.contains(&e.to_string_lossy().to_ascii_lowercase().as_str())).unwrap_or(false)
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
}

fn fmt_len(s: f64) -> String {
    let s = s.max(0.0).round() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

fn skip_text(s: &Skip) -> String {
    match s {
        Skip::AlreadySmall { current } => trf!("Already small (%ls): this preset would not make it smaller.", fmt_bitrate(*current)),
        Skip::TargetNotLower { target, current } => trf!("The target (%ls) is not lower than the current bitrate (%ls).", fmt_bitrate(*target), fmt_bitrate(*current)),
        Skip::AlreadyUnderSize { size } => trf!("The file is already %ls, not bigger than the target.", fmt_size(*size)),
        Skip::SizeTooSmall => tr("The target size is too small for this length."),
    }
}

fn failure_text(f: &Failure) -> String {
    match f {
        Failure::Skipped(s) => skip_text(s),
        Failure::Cancelled => tr("Cancelled"),
        Failure::NotSmaller { after, before } => trf!("The result (%ls) was not smaller than the original (%ls), so it was removed.", fmt_size(*after), fmt_size(*before)),
        Failure::Error(e) => trf!("Failed: %ls", e.clone()),
    }
}

#[derive(Clone)]
enum St {
    Probing,
    Idle,
    Queued,
    Running(f32),
    Done(Outcome),
    Failed(String),
    Cancelled,
}

struct Entry {
    path: PathBuf,
    info: Option<Result<VideoInfo, String>>,
    st: St,
    /// "Subtitles (.srt)" for this file (auto captions, when turned on in Settings).
    subs: Subs,
}

impl Drop for Entry {
    fn drop(&mut self) {
        if let Subs::Running(job) = &self.subs {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }
}

enum Subs {
    None,
    Running(kinora_captions::Job),
    Done(PathBuf),
    Failed(String),
}

/// `<stem>.srt` next to the video, or `<stem> (2).srt`, … — never an existing file.
fn srt_path(video: &Path) -> PathBuf {
    let dir = video.parent().map(Path::to_path_buf).unwrap_or_default();
    let stem = video.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "video".into());
    let mut p = dir.join(format!("{stem}.srt"));
    let mut i = 2;
    while p.exists() {
        p = dir.join(format!("{stem} ({i}).srt"));
        i += 1;
    }
    p
}

/// Finish subtitle jobs that are done (writes the .srt). True when something changed.
fn poll_subs(entries: &mut [Entry]) -> bool {
    let mut changed = false;
    for e in entries.iter_mut() {
        let Subs::Running(job) = &e.subs else { continue };
        changed = true; // progress to redraw
        let Some(r) = job.result.lock().take() else { continue };
        changed = true;
        e.subs = match r {
            Ok(words) => {
                let cues = kinora_captions::cues_from_words(&words);
                if cues.is_empty() {
                    Subs::Failed(tr("No speech was found in this recording."))
                } else {
                    let out = srt_path(&e.path);
                    match std::fs::write(&out, kinora_captions::to_srt(&cues)) {
                        Ok(()) => Subs::Done(out),
                        Err(err) => Subs::Failed(trf!("Failed: %ls", err.to_string())),
                    }
                }
            }
            Err(err) if err == "cancelled" => Subs::None,
            Err(err) => Subs::Failed(trf!("Captions failed: %ls", err)),
        };
    }
    changed
}

#[derive(Default)]
struct Shared {
    entries: Vec<Entry>,
    running: bool,
    dirty: bool,
}

pub struct CompressView {
    shared: Arc<Mutex<Shared>>,
    opts: Options,
    cancel: Arc<AtomicBool>,
    bitrate: Entity<TextField>,
    size: Entity<TextField>,
    msg: Option<(String, bool)>,
    ffmpeg: bool,
    scroll: ScrollHandle,
    _subs: Vec<Subscription>,
}

fn parse_num(s: &str) -> Option<f32> {
    s.trim().replace(',', ".").parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0)
}

impl CompressView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let opts = Options::load();
        let (b0, s0) = match opts.target {
            Target::Bitrate(b) => (format!("{b}"), String::new()),
            Target::Size(s) => (String::new(), format!("{s}")),
            _ => (String::new(), String::new()),
        };
        let bitrate = cx.new(|cx| TextField::new(b0, "Mbps, e.g. 4", window, cx));
        let size = cx.new(|cx| TextField::new(s0, "MB, e.g. 25", window, cx));
        let subs = vec![
            cx.subscribe(&bitrate, |v: &mut CompressView, f, ev: &TextEvent, cx| {
                if *ev == TextEvent::Changed {
                    if let Some(b) = parse_num(f.read(cx).text()) {
                        v.set_target(Target::Bitrate(b), cx);
                    }
                }
            }),
            cx.subscribe(&size, |v: &mut CompressView, f, ev: &TextEvent, cx| {
                if *ev == TextEvent::Changed {
                    if let Some(s) = parse_num(f.read(cx).text()) {
                        v.set_target(Target::Size(s), cx);
                    }
                }
            }),
        ];
        // Poll the shared state while the view exists (redraw only when something changed).
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(200)).await;
            let ok = this
                .update(cx, |v: &mut CompressView, cx| {
                    let req: Vec<PathBuf> = std::mem::take(&mut *REQUESTS.lock());
                    if !req.is_empty() {
                        v.add(req);
                    }
                    let subs = poll_subs(&mut v.shared.lock().entries);
                    let dirty = std::mem::take(&mut v.shared.lock().dirty) || subs;
                    if dirty {
                        cx.notify();
                    }
                })
                .is_ok();
            if !ok {
                break;
            }
        })
        .detach();
        let mut v = CompressView {
            shared: Arc::new(Mutex::new(Shared::default())),
            opts,
            cancel: Arc::new(AtomicBool::new(false)),
            bitrate,
            size,
            msg: None,
            ffmpeg: kinora_project::ffmpeg_available(),
            scroll: ScrollHandle::new(),
            _subs: subs,
        };
        let req: Vec<PathBuf> = std::mem::take(&mut *REQUESTS.lock());
        v.add(req);
        v
    }

    fn set_target(&mut self, t: Target, cx: &mut Context<Self>) {
        self.opts.target = t;
        self.opts.save();
        cx.notify();
    }

    fn set_opts(&mut self, f: impl FnOnce(&mut Options), cx: &mut Context<Self>) {
        f(&mut self.opts);
        self.opts.save();
        cx.notify();
    }

    fn add(&mut self, paths: Vec<PathBuf>) {
        let mut files = vec![];
        for p in paths {
            if p.is_dir() {
                if let Ok(rd) = std::fs::read_dir(&p) {
                    files.extend(rd.flatten().map(|e| e.path()).filter(|x| x.is_file()));
                }
            } else {
                files.push(p);
            }
        }
        let mut skipped = 0;
        let mut g = self.shared.lock();
        for p in files {
            if !is_video(&p) {
                skipped += 1;
                continue;
            }
            if g.entries.iter().any(|e| e.path == p) {
                continue;
            }
            g.entries.push(Entry { path: p.clone(), info: None, st: St::Probing, subs: Subs::None });
            let sh = self.shared.clone();
            std::thread::Builder::new()
                .name("kinora-ffprobe".into())
                .spawn(move || {
                    let r = compress::probe(&p);
                    let mut g = sh.lock();
                    if let Some(e) = g.entries.iter_mut().find(|e| e.path == p) {
                        e.info = Some(r);
                        e.st = St::Idle;
                    }
                    g.dirty = true;
                })
                .ok();
        }
        drop(g);
        self.msg = (skipped > 0).then(|| (trf!("%d files are not videos this tool can read.", skipped), true));
    }

    fn pick(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true, prompt: Some(tr("Add videos").into()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |v, cx| {
                    v.add(paths);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let mut g = self.shared.lock();
        if g.running {
            return;
        }
        let mut n = 0;
        for e in g.entries.iter_mut() {
            if matches!(e.info, Some(Ok(_))) && matches!(e.st, St::Idle | St::Failed(_) | St::Cancelled) {
                e.st = St::Queued;
                n += 1;
            }
        }
        if n == 0 {
            return;
        }
        g.running = true;
        drop(g);
        self.cancel.store(false, Ordering::Relaxed);
        let (sh, cancel, opts) = (self.shared.clone(), self.cancel.clone(), self.opts);
        std::thread::Builder::new()
            .name("kinora-compress".into())
            .spawn(move || {
                loop {
                    let next = {
                        let mut g = sh.lock();
                        let i = g.entries.iter().position(|e| matches!(e.st, St::Queued));
                        if let Some(i) = i {
                            g.entries[i].st = St::Running(0.0);
                            g.dirty = true;
                            if let Some(Ok(info)) = &g.entries[i].info {
                                Some((g.entries[i].path.clone(), info.clone()))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    };
                    let Some((path, info)) = next else { break };
                    let sh2 = sh.clone();
                    let p2 = path.clone();
                    let r = compress::compress(&path, &info, &opts, &cancel, move |f| {
                        let mut g = sh2.lock();
                        if let Some(e) = g.entries.iter_mut().find(|e| e.path == p2) {
                            e.st = St::Running(f);
                        }
                        g.dirty = true;
                    });
                    let mut g = sh.lock();
                    if let Some(e) = g.entries.iter_mut().find(|e| e.path == path) {
                        e.st = match r {
                            Ok(o) => St::Done(o),
                            Err(Failure::Cancelled) => St::Cancelled,
                            Err(e) => St::Failed(failure_text(&e)),
                        };
                    }
                    if cancel.load(Ordering::Relaxed) {
                        for e in g.entries.iter_mut().filter(|e| matches!(e.st, St::Queued)) {
                            e.st = St::Cancelled;
                        }
                    }
                    g.dirty = true;
                }
                let mut g = sh.lock();
                g.running = false;
                g.dirty = true;
            })
            .ok();
        cx.notify();
    }

    fn options(&self, cx: &mut Context<Self>) -> Div {
        let o = self.opts;
        let mut targets = hrow().gap(px(4.)).flex_wrap();
        for p in Preset::ALL {
            targets = targets.child(chip(SharedString::from(format!("cv-p-{}", p.label())), t(p.label()), o.target == Target::Preset(p)).on_click(cx.listener(move |v, _, _, cx| v.set_target(Target::Preset(p), cx))));
        }
        let is_b = matches!(o.target, Target::Bitrate(_));
        let is_s = matches!(o.target, Target::Size(_));
        targets = targets
            .child(chip("cv-t-b", t("Bitrate"), is_b).on_click(cx.listener(|v, _, _, cx| {
                let b = parse_num(v.bitrate.read(cx).text()).unwrap_or(4.0);
                v.set_target(Target::Bitrate(b), cx);
            })))
            .child(chip("cv-t-s", t("File size"), is_s).on_click(cx.listener(|v, _, _, cx| {
                let s = parse_num(v.size.read(cx).text()).unwrap_or(25.0);
                v.set_target(Target::Size(s), cx);
            })));
        let mut res = hrow().gap(px(4.));
        for r in ResCap::ALL {
            res = res.child(chip(SharedString::from(format!("cv-r-{}", r.label())), t(r.label()), o.res == r).on_click(cx.listener(move |v, _, _, cx| v.set_opts(|o| o.res = r, cx))));
        }
        let codec = hrow()
            .gap(px(4.))
            .child(chip("cv-c-264", t("H.264 (plays everywhere)"), o.codec == Codec::H264).on_click(cx.listener(|v, _, _, cx| v.set_opts(|o| o.codec = Codec::H264, cx))))
            .child(chip("cv-c-265", t("H.265 (smaller)"), o.codec == Codec::H265).on_click(cx.listener(|v, _, _, cx| v.set_opts(|o| o.codec = Codec::H265, cx))));
        let audio = hrow()
            .gap(px(4.))
            .child(chip("cv-a-aac", t("AAC 128 kb/s"), o.audio == AudioMode::Aac128).on_click(cx.listener(|v, _, _, cx| v.set_opts(|o| o.audio = AudioMode::Aac128, cx))))
            .child(chip("cv-a-copy", t("Keep as is"), o.audio == AudioMode::Copy).on_click(cx.listener(|v, _, _, cx| v.set_opts(|o| o.audio = AudioMode::Copy, cx))));
        let out = hrow()
            .gap(px(4.))
            .child(chip("cv-o-next", t("Next to the original"), o.out == OutDir::NextToOriginal).on_click(cx.listener(|v, _, _, cx| v.set_opts(|o| o.out = OutDir::NextToOriginal, cx))))
            .child(chip("cv-o-videos", t("In my videos folder"), o.out == OutDir::VideosFolder).on_click(cx.listener(|v, _, _, cx| v.set_opts(|o| o.out = OutDir::VideosFolder, cx))));
        let hw = o.hardware;
        panel(t("Options"))
            .child(caption("Target"))
            .child(targets)
            .when(is_b, |d| d.child(hrow().gap(px(8.)).child(div().w(px(150.)).child(self.bitrate.clone())).child(small(tr("video megabits per second")))))
            .when(is_s, |d| d.child(hrow().gap(px(8.)).child(div().w(px(150.)).child(self.size.clone())).child(small(tr("megabytes for the whole file")))))
            .when(matches!(o.target, Target::Preset(_)), |d| d.child(small(tr("High keeps about 60 % of the bitrate, Medium 40 %, Small 25 % (never below a sensible minimum)."))))
            .child(caption("Resolution"))
            .child(res)
            .child(caption("Codec"))
            .child(codec)
            .child(
                label_row("cv-hw", tr("Use the graphics card's encoder"), tr("Much faster. Kinora falls back to the processor when it is not available."), toggle(hw))
                    .cursor_pointer()
                    .on_click(cx.listener(|v, _, _, cx| v.set_opts(|o| o.hardware = !o.hardware, cx))),
            )
            .child(caption("Audio"))
            .child(audio)
            .child(caption("Save to"))
            .child(out)
            .child(small(tr("Saved as \"name (compressed).mp4\". The original is never changed.")))
    }

    fn file_row(&self, i: usize, e: &Entry, running: bool, cx: &mut Context<Self>) -> AnyElement {
        let name = file_name(&e.path);
        let (detail, plan_line): (String, Option<(String, bool)>) = match &e.info {
            None => (tr("Reading…"), None),
            Some(Err(err)) => (trf!("Cannot read this video: %ls", err.clone()), None),
            Some(Ok(info)) => {
                let d = format!("{} · {}×{} · {} · {}", fmt_len(info.duration), info.width, info.height, fmt_bitrate(info.video_bps + info.audio_bps), fmt_size(info.size));
                let p = match compress::plan(info, &self.opts) {
                    Ok(p) => Some((trf!("About %ls at %ls", fmt_size(p.estimate), fmt_bitrate(p.video_bps)), false)),
                    Err(reason) => Some((skip_text(&reason), true)),
                };
                (d, p)
            }
        };
        let status: Option<(String, u32)> = match &e.st {
            St::Probing | St::Idle => plan_line.map(|(s, warn)| (s, if warn { 0xe0a84a } else { MUTED })),
            St::Queued => Some((tr("Waiting…"), MUTED)),
            St::Running(f) => Some((format!("{:.0} %", f * 100.0), FG)),
            St::Done(o) => Some((o.summary(), OK)),
            St::Failed(err) => Some((err.clone(), REC)),
            St::Cancelled => Some((tr("Cancelled"), MUTED)),
        };
        let frac = match e.st {
            St::Running(f) => Some(f),
            _ => None,
        };
        let out = match &e.st {
            St::Done(o) => Some(o.output.clone()),
            _ => None,
        };
        // Optional: an .srt from the speech (auto captions turned on and the model downloaded).
        let can_subs = matches!(e.info, Some(Ok(ref x)) if x.has_audio)
            && kinora_captions::enabled()
            && kinora_captions::models::is_ready(&kinora_captions::model());
        let subs_line: Option<(String, u32)> = match &e.subs {
            Subs::None => None,
            Subs::Running(job) => {
                let (f, stage) = *job.progress.lock();
                Some((format!("{} {:.0} %", tr(stage), f * 100.0), FG))
            }
            Subs::Done(p) => Some((trf!("Subtitles saved: %ls", file_name(p)), OK)),
            Subs::Failed(err) => Some((err.clone(), REC)),
        };
        let subs_running = matches!(e.subs, Subs::Running(_));
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                row_shell(("cv-file", i))
                    .child(icon("film", 14., MUTED))
                    .child(text_col(name, detail))
                    .when_some(out, |r, o| r.child(icon_button(("cv-open", i), "folder", 11.).on_click(move |_, _, _cx| { let _ = kinora_shell_core::util::reveal(&o); })))
                    .when(can_subs, |r| {
                        r.child(button(("cv-srt", i), if subs_running { t("Stop subtitles") } else { t("Subtitles (.srt)") }).child(icon("captions", 12., FG)).on_click(cx.listener(move |v, _, _, cx| {
                            let mut g = v.shared.lock();
                            if let Some(e) = g.entries.get_mut(i) {
                                e.subs = match &e.subs {
                                    Subs::Running(job) => {
                                        job.cancel.store(true, Ordering::Relaxed);
                                        Subs::None
                                    }
                                    _ => Subs::Running(kinora_captions::start(e.path.clone(), kinora_captions::model(), kinora_captions::language())),
                                };
                            }
                            drop(g);
                            cx.notify();
                        })))
                    })
                    .when(!running, |r| {
                        r.child(icon_button(("cv-x", i), "x", 10.).on_click(cx.listener(move |v, _, _, cx| {
                            let mut g = v.shared.lock();
                            if i < g.entries.len() {
                                g.entries.remove(i);
                            }
                            drop(g);
                            cx.notify();
                        })))
                    }),
            )
            .when_some(status, |d, (s, c)| d.child(div().px(px(36.)).text_size(px(11.5)).text_color(rgb(c)).when(rtl(), |d| d.text_right()).child(crate::rtl_text::para(s))))
            .when_some(subs_line, |d, (s, c)| d.child(div().px(px(36.)).text_size(px(11.5)).text_color(rgb(c)).when(rtl(), |d| d.text_right()).child(crate::rtl_text::para(s))))
            .when_some(frac, |d, f| d.child(div().mx(px(36.)).h(px(4.)).rounded_full().bg(rgb(LINE)).child(div().h_full().w(relative(f)).rounded_full().bg(rgb(ZOOM)))))
            .into_any_element()
    }
}

impl Render for CompressView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (running, rows, n_ready) = {
            let g = self.shared.lock();
            let rows: Vec<AnyElement> = g.entries.iter().enumerate().map(|(i, e)| self.file_row(i, e, g.running, cx)).collect();
            let n_ready = g.entries.iter().filter(|e| matches!(e.info, Some(Ok(_))) && matches!(e.st, St::Idle | St::Failed(_) | St::Cancelled)).count();
            (g.running, rows, n_ready)
        };
        let empty = rows.is_empty();

        let ffmpeg = (!self.ffmpeg).then(|| {
            panel(t("ffmpeg is needed"))
                .child(note(tr("Compressing videos needs ffmpeg (free). Press \"Install ffmpeg\"; it takes about a minute.")))
                .child(
                    hrow()
                        .gap(px(8.))
                        .child(primary_button("cv-ff-install", t("Install ffmpeg")).on_click(|_, _, _| {
                            kinora_project::tools::start_ffmpeg_install();
                        }))
                        .child(button("cv-ff-check", t("Check again")).on_click(cx.listener(|v, _, _, cx| {
                            kinora_project::tools::clear_cache();
                            v.ffmpeg = kinora_project::ffmpeg_available();
                            cx.notify();
                        }))),
                )
        });

        let files = panel(tf!("Videos (%d)", rows.len() as i32))
            .child(
                hrow()
                    .gap(px(6.))
                    .flex_wrap()
                    .child(button("cv-add", t("Add videos…")).child(icon("film", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.pick(cx))))
                    .when(!empty && !running, |d| {
                        d.child(button("cv-clear", t("Clear list")).on_click(cx.listener(|v, _, _, cx| {
                            v.shared.lock().entries.clear();
                            cx.notify();
                        })))
                    }),
            )
            .when(empty, |d| {
                d.child(drop_zone("cv-drop", "film", "Drop videos or folders here").on_drop(cx.listener(|v, paths: &ExternalPaths, _, cx| {
                    v.add(paths.paths().to_vec());
                    cx.notify();
                })))
            })
            .children(rows);

        let run = panel(t("Run")).child(
            hrow()
                .gap(px(8.))
                .child(div().flex_1())
                .when(running, |d| {
                    d.child(button("cv-cancel", t("Cancel")).on_click(cx.listener(|v, _, _, cx| {
                        v.cancel.store(true, Ordering::Relaxed);
                        cx.notify();
                    })))
                })
                .child(
                    primary_button("cv-run", tf!("Compress %d videos", n_ready as i32))
                        .when(n_ready == 0 || running || !self.ffmpeg, |d| d.opacity(0.4).cursor_default())
                        .on_click(cx.listener(|v, _, _, cx| {
                            if v.ffmpeg {
                                v.start(cx)
                            }
                        })),
                ),
        );

        div()
            .id("compress-tool")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p(px(SP_PAGE))
            .flex()
            .flex_col()
            .gap(px(14.))
            .font_family(ui_font())
            .on_drop(cx.listener(|v, paths: &ExternalPaths, _, cx| {
                v.add(paths.paths().to_vec());
                cx.notify();
            }))
            .child(page_head("Compress videos", "Make videos smaller to share or keep. The original file is never changed."))
            .when_some(self.msg.clone(), |d, m| d.child(status_line(&m)))
            .children(ffmpeg)
            .child(files)
            .child(self.options(cx))
            .child(run)
    }
}
