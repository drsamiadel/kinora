//! Hub page "Downloads": add a link (paste detection, folder, connections), "Download video"
//! (yt-dlp: info, quality, subtitles, playlist, install / update yt-dlp and ffmpeg), the list
//! with per-connection progress, speed, ETA and actions, filters, clear completed. Logic:
//! `kinora-downloads` (engine threads; this view only renders snapshots and sends commands).
//! `kinora.exe --download <url>` / `--download-video <url>` arrive here through
//! [`open_request`].

use std::path::PathBuf;
use std::time::Duration;

use super::ui_rows::{hrow, note, text_col};
use super::rename::{caption, page_head, panel, rtl, small, status_line, stepper};
use super::{Group, ToolInfo};
use crate::pdf::input::{BoxEvent, TextBox};
use crate::rtl_text::{t, tf, v};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_downloads::video::{self, Quality, SubTrack, VideoInfo, VideoRequest};
use kinora_downloads::{engine, keys, naming, Kind, NewDownload, Phase, Snapshot, Status};
use kinora_shell_core::{settings, tr, trf, util};
use parking_lot::Mutex;

pub const INFO: ToolInfo = ToolInfo { id: "downloads", title: "Downloads", icon: "download", group: Group::Productivity };

pub fn view(window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| DownloadsView::new(window, cx)).into()
}

/// A video page handed over by `--download-video` before / while the view is open.
static PENDING_VIDEO: Mutex<Option<String>> = Mutex::new(None);

/// `download:<url>` (queue it) / `download-video:<url>` (open "Download video" with it).
pub fn open_request(cx: &mut App, id: &str) {
    if let Some((is_video, url)) = kinora_downloads::parse_request(id) {
        if is_video {
            *PENDING_VIDEO.lock() = Some(url);
            kinora_downloads::SIGNAL.bump();
        } else if let Err(e) = engine().add(NewDownload { url, ..Default::default() }) {
            log::warn!("downloads: {e}");
        }
    }
    crate::hub::open(cx, Some(INFO.id));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Active,
    Completed,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    File,
    Video,
}

enum VState {
    Idle,
    Probing,
    Ready(String, Box<VideoInfo>),
    Error(String),
}

pub struct DownloadsView {
    tab: Tab,
    url_box: Entity<TextBox>,
    video_box: Entity<TextBox>,
    refresh_box: Entity<TextBox>,
    refresh_for: Option<u64>,
    conns: i64,
    dir: Option<PathBuf>,
    clip: Option<String>,
    clip_seen: Option<String>,
    msg: Option<(String, bool)>,
    filter: Filter,
    items: Vec<Snapshot>,
    vstate: VState,
    quality: Quality,
    subs: Vec<SubTrack>,
    playlist: bool,
    to_videos: bool,
    /// Folder chosen for video downloads (remembered in `downloads.videoTarget`).
    vdir: Option<PathBuf>,
    ytdlp: bool,
    ffmpeg: bool,
    waiting_install: bool,
    update_msg: Option<(String, bool)>,
    updating: bool,
    scroll: ScrollHandle,
    _subs: Vec<Subscription>,
}

/// "12.3 MB".
fn fmt_size(b: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut x = b as f64;
    let mut i = 0;
    while x >= 1024.0 && i < U.len() - 1 {
        x /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} {}", tr(U[0]))
    } else {
        format!("{x:.1} {}", tr(U[i]))
    }
}

fn fmt_secs(s: u64) -> String {
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// English error (`"message — detail"`) translated.
fn tr_error(e: &str) -> String {
    match e.split_once(" — ") {
        Some((m, d)) => format!("{} ({d})", tr(m)),
        None => tr(e),
    }
}

fn clipboard_url(cx: &App) -> Option<String> {
    let text = cx.read_from_clipboard().and_then(|c| c.text())?;
    let text = text.trim();
    (naming::is_http_url(text) && !text.contains(char::is_whitespace)).then(|| text.to_owned())
}

fn reveal(p: &std::path::Path) {
    util::open("explorer.exe", &format!("/select,\"{}\"", p.display()), false);
}

impl DownloadsView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let url_box = cx.new(|cx| TextBox::new("Paste a download link (http:// or https://)", false, false, window, cx));
        let video_box = cx.new(|cx| TextBox::new("Paste a video page address (YouTube, Facebook…)", false, false, window, cx));
        let refresh_box = cx.new(|cx| TextBox::new("New address for the same file", false, false, window, cx));
        let subs = vec![
            cx.subscribe(&url_box, |v: &mut DownloadsView, _, ev: &BoxEvent, cx| {
                if *ev == BoxEvent::Submit {
                    v.add(cx);
                }
            }),
            cx.subscribe(&video_box, |v: &mut DownloadsView, _, ev: &BoxEvent, cx| {
                if *ev == BoxEvent::Submit {
                    v.probe(cx);
                }
            }),
            cx.subscribe(&refresh_box, |v: &mut DownloadsView, _, ev: &BoxEvent, cx| match ev {
                BoxEvent::Submit => v.apply_refresh(cx),
                BoxEvent::Cancel => {
                    v.refresh_for = None;
                    cx.notify();
                }
                _ => {}
            }),
            // Copied a link in the browser, then switched to Kinora: offer it.
            cx.observe_window_activation(window, |v: &mut DownloadsView, window, cx| {
                if window.is_window_active() {
                    v.check_clipboard(cx);
                }
            }),
        ];
        let mut view = DownloadsView {
            tab: Tab::File,
            url_box,
            video_box,
            refresh_box,
            refresh_for: None,
            conns: settings::get_num(keys::CONNECTIONS, 8.0).round().clamp(1.0, 16.0) as i64,
            dir: None,
            clip: None,
            clip_seen: None,
            msg: None,
            filter: Filter::All,
            items: engine().list(),
            vstate: VState::Idle,
            quality: Quality::Best,
            subs: vec![],
            playlist: false,
            to_videos: false,
            vdir: {
                let s = kinora_shell_core::settings::get_str("downloads.videoTarget", "");
                (!s.trim().is_empty()).then(|| PathBuf::from(s.trim()))
            },
            ytdlp: false,
            ffmpeg: false,
            waiting_install: false,
            update_msg: None,
            updating: false,
            scroll: ScrollHandle::new(),
            _subs: subs,
        };
        view.check_clipboard(cx);
        view.check_tools(cx);
        view.take_pending(cx);
        // Refresh: twice a second while something runs, else only when the engine signals.
        cx.spawn(async move |this, cx| {
            let mut seen = kinora_downloads::SIGNAL.generation();
            loop {
                let active = engine().has_active();
                if active {
                    cx.background_executor().timer(Duration::from_millis(500)).await;
                } else {
                    kinora_downloads::SIGNAL.changed(seen).await;
                    cx.background_executor().timer(Duration::from_millis(60)).await;
                }
                seen = kinora_downloads::SIGNAL.generation();
                if this
                    .update(cx, |v: &mut DownloadsView, cx| {
                        v.items = engine().list();
                        v.take_pending(cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        view
    }

    fn check_clipboard(&mut self, cx: &mut Context<Self>) {
        if !settings::get_bool(keys::CLIPBOARD, true) {
            return;
        }
        let url = clipboard_url(cx);
        if url.is_some() && url != self.clip_seen && self.url_box.read(cx).text().trim().is_empty() {
            self.clip = url;
            cx.notify();
        }
    }

    fn check_tools(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (y, f) = cx.background_executor().spawn(async { (video::ytdlp_path().is_some(), video::ffmpeg_path().is_some()) }).await;
            let _ = this.update(cx, |v: &mut DownloadsView, cx| {
                v.ytdlp = y;
                v.ffmpeg = f;
                cx.notify();
            });
        })
        .detach();
    }

    fn take_pending(&mut self, cx: &mut Context<Self>) {
        if let Some(url) = PENDING_VIDEO.lock().take() {
            self.tab = Tab::Video;
            self.video_box.update(cx, |b, cx| b.set_text(url, cx));
            self.probe(cx);
        }
    }

    fn add_url(&mut self, url: String, cx: &mut Context<Self>) {
        let req = NewDownload { url, dir: self.dir.clone(), connections: Some(self.conns as usize), paused: false };
        match engine().add(req) {
            Ok(_) => {
                self.url_box.update(cx, |b, cx| b.set_text("", cx));
                self.msg = None;
                self.items = engine().list();
            }
            Err(e) => self.msg = Some((tr(&e), true)),
        }
        cx.notify();
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        let url = self.url_box.read(cx).text().trim().to_owned();
        if url.is_empty() {
            if let Some(c) = self.clip.take() {
                self.clip_seen = Some(c.clone());
                return self.add_url(c, cx);
            }
            return;
        }
        self.add_url(url, cx);
    }

    /// Remember (or forget) the folder for video downloads.
    fn set_vdir(&mut self, d: Option<PathBuf>) {
        kinora_shell_core::settings::set_str("downloads.videoTarget", &d.as_ref().map(|p| p.display().to_string()).unwrap_or_default());
        self.vdir = d;
    }

    fn pick_vdir(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some(tr("Choose folder").into()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await {
                if let Some(p) = paths.pop() {
                    let _ = this.update(cx, |v: &mut DownloadsView, cx| {
                        v.set_vdir(Some(p));
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn pick_dir(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some(tr("Choose folder").into()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await {
                if let Some(p) = paths.pop() {
                    let _ = this.update(cx, |v: &mut DownloadsView, cx| {
                        v.dir = Some(p);
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn apply_refresh(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.refresh_for else { return };
        let url = self.refresh_box.read(cx).text().trim().to_owned();
        match engine().refresh_url(id, &url) {
            Ok(()) => {
                self.refresh_for = None;
                self.msg = Some((tr("Address updated. The download continues from where it stopped."), false));
            }
            Err(e) => self.msg = Some((tr(&e), true)),
        }
        cx.notify();
    }

    // ---- video ----

    fn probe(&mut self, cx: &mut Context<Self>) {
        let url = self.video_box.read(cx).text().trim().to_owned();
        if !naming::is_http_url(&url) {
            self.vstate = VState::Error(tr("Enter an http:// or https:// address."));
            cx.notify();
            return;
        }
        if !self.ytdlp {
            self.vstate = VState::Error(tr("yt-dlp is not installed."));
            cx.notify();
            return;
        }
        self.vstate = VState::Probing;
        let cookies = kinora_downloads::video_cookies();
        let u = url.clone();
        cx.spawn(async move |this, cx| {
            let r = cx.background_executor().spawn(async move { video::probe(&u, cookies) }).await;
            let _ = this.update(cx, |v: &mut DownloadsView, cx| {
                match r {
                    Ok(info) => {
                        v.quality = Quality::Best;
                        v.subs.clear();
                        v.playlist = false;
                        v.vstate = VState::Ready(url, Box::new(info));
                    }
                    Err(e) => v.vstate = VState::Error(tr_error(&e)),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn add_video(&mut self, cx: &mut Context<Self>) {
        let VState::Ready(url, info) = &self.vstate else { return };
        let dir = match &self.vdir {
            Some(d) => d.clone(),
            None if self.to_videos => kinora_downloads::videos_dir(),
            None => self.dir.clone().unwrap_or_else(kinora_downloads::download_dir),
        };
        let req = VideoRequest { url: url.clone(), info: (**info).clone(), quality: self.quality, subtitles: self.subs.clone(), playlist: self.playlist, dir, cookies: kinora_downloads::video_cookies() };
        match engine().add_video(req) {
            Ok(_) => {
                self.vstate = VState::Idle;
                self.video_box.update(cx, |b, cx| b.set_text("", cx));
                self.msg = None;
                self.items = engine().list();
            }
            Err(e) => self.msg = Some((tr(&e), true)),
        }
        cx.notify();
    }

    fn install_ytdlp(&mut self, cx: &mut Context<Self>) {
        if !video::start_ytdlp_install() {
            cx.open_url(video::RELEASES_URL);
        }
        self.wait_for_tools(cx);
    }

    fn install_ffmpeg(&mut self, cx: &mut Context<Self>) {
        if !video::start_ffmpeg_install() {
            cx.open_url("https://www.gyan.dev/ffmpeg/builds/");
        }
        self.wait_for_tools(cx);
    }

    /// Look for the tools every 2 s (up to 15 minutes) after an install was started.
    fn wait_for_tools(&mut self, cx: &mut Context<Self>) {
        if self.waiting_install {
            return;
        }
        self.waiting_install = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            for _ in 0..450 {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let (y, f) = cx.background_executor().spawn(async { (video::ytdlp_path().is_some(), video::ffmpeg_path().is_some()) }).await;
                let done = this
                    .update(cx, |v: &mut DownloadsView, cx| {
                        let changed = v.ytdlp != y || v.ffmpeg != f;
                        v.ytdlp = y;
                        v.ffmpeg = f;
                        if changed {
                            cx.notify();
                        }
                        y && f
                    })
                    .unwrap_or(true);
                if done {
                    break;
                }
            }
            let _ = this.update(cx, |v: &mut DownloadsView, cx| {
                v.waiting_install = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn update_ytdlp(&mut self, cx: &mut Context<Self>) {
        if self.updating {
            return;
        }
        self.updating = true;
        self.update_msg = Some((tr("Updating yt-dlp…"), false));
        cx.spawn(async move |this, cx| {
            let r = cx.background_executor().spawn(async { video::update_ytdlp() }).await;
            let _ = this.update(cx, |v: &mut DownloadsView, cx| {
                v.updating = false;
                v.update_msg = Some(match r {
                    Ok(s) => (if s.is_empty() { tr("yt-dlp is up to date.") } else { s }, false),
                    Err(e) => (if e.is_empty() { tr("yt-dlp could not update itself.") } else { tr_error(&e) }, true),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    // ---- rendering ----

    fn file_panel(&self, cx: &mut Context<Self>) -> Div {
        let dir_text = match &self.dir {
            Some(d) => d.display().to_string(),
            None => {
                let base = kinora_downloads::download_dir().display().to_string();
                if settings::get_bool(keys::CATEGORIES, false) {
                    trf!("%ls (by type)", base)
                } else {
                    base
                }
            }
        };
        panel(t("Add download"))
            .child(
                hrow()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().child(self.url_box.clone()))
                    .child(button("dl-paste", t("Paste")).child(icon("copy", 12., FG)).on_click(cx.listener(|v: &mut DownloadsView, _, _, cx| {
                        if let Some(u) = cx.read_from_clipboard().and_then(|c| c.text()) {
                            let u = u.trim().to_owned();
                            v.url_box.update(cx, |b, cx| b.set_text(u, cx));
                            v.clip = None;
                        }
                    })))
                    .child(primary_button("dl-add", t("Download")).on_click(cx.listener(|v: &mut DownloadsView, _, _, cx| v.add(cx)))),
            )
            .when_some(self.clip.clone(), |d, c| {
                let c2 = c.clone();
                d.child(
                    hrow()
                        .gap(px(8.))
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(8.))
                        .bg(rgb(RAISE))
                        .child(icon("link", 13., ZOOM))
                        .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(12.)).text_color(rgb(FG)).child(v(trf!("Copied link: %ls", c))))
                        .child(button("dl-clip-add", t("Download it")).on_click(cx.listener(move |v: &mut DownloadsView, _, _, cx| {
                            v.clip = None;
                            v.clip_seen = Some(c2.clone());
                            v.add_url(c2.clone(), cx);
                        })))
                        .child(icon_button("dl-clip-x", "x", 11.).on_click(cx.listener(|v: &mut DownloadsView, _, _, cx| {
                            v.clip_seen = v.clip.take();
                            cx.notify();
                        }))),
                )
            })
            .child(
                hrow()
                    .gap(px(10.))
                    .flex_wrap()
                    .child(caption("Save to"))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(12.)).text_color(rgb(FG)).child(v(dir_text)))
                    .child(button("dl-dir", t("Change…")).on_click(cx.listener(|v: &mut DownloadsView, _, _, cx| v.pick_dir(cx))))
                    .when(self.dir.is_some(), |d| {
                        d.child(button("dl-dir-reset", t("Default")).on_click(cx.listener(|v: &mut DownloadsView, _, _, cx| {
                            v.dir = None;
                            cx.notify();
                        })))
                    }),
            )
            .child(
                hrow().gap(px(10.)).child(caption("Connections")).child(stepper("dl-conns", self.conns, 1, 16, 1, cx, |v: &mut DownloadsView, n, cx| {
                    v.conns = n;
                    cx.notify();
                })),
            )
    }

    fn video_panel(&self, cx: &mut Context<Self>) -> Div {
        let mut p = panel(t("Download video")).child(note(tr(video::RIGHTS_NOTE)));
        if !self.ytdlp {
            p = p
                .child(note(tr("Video downloads use yt-dlp, a free open-source tool. Kinora does not include it: install it once (a window opens where you can read and accept the installation).")))
                .child(
                    hrow()
                        .gap(px(8.))
                        .child(primary_button("dl-ytdlp-install", t("Install yt-dlp")).on_click(cx.listener(|v: &mut DownloadsView, _, _, cx| v.install_ytdlp(cx))))
                        .child(button("dl-ytdlp-page", t("Download page")).on_click(|_, _, cx| cx.open_url(video::RELEASES_URL)))
                        .when(self.waiting_install, |d| d.child(small(t("Waiting for the installation…")))),
                );
            return p;
        }
        if !self.ffmpeg {
            p = p.child(
                hrow()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().child(note(tr("ffmpeg is needed to merge the best video with its audio and to save audio as MP3 / M4A."))))
                    .child(button("dl-ffmpeg-install", t("Install ffmpeg")).on_click(cx.listener(|v: &mut DownloadsView, _, _, cx| v.install_ffmpeg(cx)))),
            );
        }
        p = p.child(
            hrow()
                .gap(px(8.))
                .child(div().flex_1().min_w_0().child(self.video_box.clone()))
                .child(primary_button("dl-v-probe", t("Get video info")).on_click(cx.listener(|v: &mut DownloadsView, _, _, cx| v.probe(cx)))),
        );
        match &self.vstate {
            VState::Idle => {}
            VState::Probing => p = p.child(small(t("Reading the page…"))),
            VState::Error(e) => p = p.child(status_line(&(e.clone(), true))),
            VState::Ready(_, info) => p = p.child(self.video_choices(info, cx)),
        }
        p.child(
            hrow()
                .gap(px(8.))
                .child(button("dl-ytdlp-update", t("Update yt-dlp")).child(icon("refresh", 12., FG)).on_click(cx.listener(|v: &mut DownloadsView, _, _, cx| v.update_ytdlp(cx))))
                .child(button("dl-v-cookies", t("Browser cookies…")).on_click(|_, _, _| kinora_shell_core::services::open_settings(kinora_downloads::PAGE)))
                .when_some(self.update_msg.clone(), |d, (m, err)| d.child(div().flex_1().min_w_0().text_size(px(11.5)).text_color(rgb(if err { REC } else { MUTED })).child(v(m)))),
        )
    }

    fn video_choices(&self, info: &VideoInfo, cx: &mut Context<Self>) -> Div {
        let mut meta = Vec::new();
        if let Some(u) = &info.uploader {
            meta.push(u.clone());
        }
        if let Some(d) = info.duration {
            meta.push(fmt_secs(d as u64));
        }
        if !info.site.is_empty() {
            meta.push(info.site.clone());
        }
        let qualities = hrow().gap(px(6.)).flex_wrap().children(info.qualities_for(self.playlist).into_iter().enumerate().map(|(i, q)| {
            let label = match info.approx_size(q) {
                Some(s) => format!("{} · ~{}", tr(q.label()), fmt_size(s)),
                None => tr(q.label()),
            };
            chip(("dl-q", i), v(label), self.quality == q).on_click(cx.listener(move |v: &mut DownloadsView, _, _, cx| {
                v.quality = q;
                cx.notify();
            }))
        }));
        let subs = hrow().gap(px(6.)).flex_wrap().children(info.subtitles.iter().enumerate().map(|(i, s)| {
            let lang = if s.lang.starts_with("ar") { tr("Arabic") } else { tr("English") };
            let label = if s.auto { trf!("%ls (automatic)", lang) } else { lang };
            let on = self.subs.contains(s);
            let s2 = s.clone();
            chip(("dl-sub", i), v(format!("{} {}", if on { "✓" } else { "+" }, label)), on).on_click(cx.listener(move |v: &mut DownloadsView, _, _, cx| {
                if let Some(i) = v.subs.iter().position(|x| *x == s2) {
                    v.subs.remove(i);
                } else {
                    v.subs.push(s2.clone());
                }
                cx.notify();
            }))
        }));
        let mut d = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(crate::rtl_text::para_auto(info.title.clone())))
            .when(!meta.is_empty(), |d| d.child(small(meta.join(" · "))))
            .child(caption("Quality"))
            .child(qualities);
        if !info.subtitles.is_empty() {
            d = d.child(caption("Subtitles")).child(subs);
        }
        if let Some(pl) = &info.playlist {
            let text = match pl.count {
                Some(n) => trf!("Download the whole playlist \"%ls\" (%d videos)", pl.title, n as i32),
                None => trf!("Download the whole playlist \"%ls\"", pl.title),
            };
            d = d.child(toggle_row("dl-pl", text, self.playlist).on_click(cx.listener(|v: &mut DownloadsView, _, _, cx| {
                v.playlist = !v.playlist;
                cx.notify();
            })));
        }
        d.child(
            hrow()
                .gap(px(6.))
                .child(caption("Save to"))
                .child(chip("dl-v-dl", t("Downloads folder"), !self.to_videos && self.vdir.is_none()).on_click(cx.listener(|v: &mut DownloadsView, _, _, cx| {
                    v.to_videos = false;
                    v.set_vdir(None);
                    cx.notify();
                })))
                .child(chip("dl-v-videos", t("Videos folder"), self.to_videos && self.vdir.is_none()).on_click(cx.listener(|v: &mut DownloadsView, _, _, cx| {
                    v.to_videos = true;
                    v.set_vdir(None);
                    cx.notify();
                })))
                .child(
                    chip(
                        "dl-v-pick",
                        match &self.vdir {
                            Some(d) => crate::rtl_text::v(d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| d.display().to_string())),
                            None => t("Choose folder…"),
                        },
                        self.vdir.is_some(),
                    )
                    .on_click(cx.listener(|v: &mut DownloadsView, _, _, cx| v.pick_vdir(cx))),
                )
                .child(div().flex_1())
                // Play only the sound in Kinora (kinora-listen; the notch shows it).
                .child(button("dl-v-listen", t("Listen (audio only)")).on_click(cx.listener(|v: &mut DownloadsView, _, _, _| {
                    if let VState::Ready(url, _) = &v.vstate {
                        kinora_listen::play_url(url);
                    }
                })))
                .child(primary_button("dl-v-add", t("Download")).on_click(cx.listener(|v: &mut DownloadsView, _, _, cx| v.add_video(cx)))),
        )
    }

    fn progress_bar(s: &Snapshot) -> Div {
        let color = match s.status {
            Status::Completed => OK,
            Status::Failed | Status::Canceled => REC,
            Status::Paused => MUTED,
            _ => ZOOM,
        };
        let track = div().w_full().h(px(5.)).rounded_full().bg(rgb(RAISE2)).relative().overflow_hidden();
        let size = s.size.unwrap_or(0);
        if s.status != Status::Completed && s.segments.len() > 1 && size > 0 {
            // one fill per connection, at its place in the file
            let rtl = rtl();
            track.children(s.segments.iter().map(|g| {
                let left = g.start as f32 / size as f32;
                let w = g.done() as f32 / size as f32;
                let pos = if rtl { 1.0 - left - w } else { left };
                div().absolute().top_0().h_full().left(relative(pos.max(0.0))).w(relative(w)).bg(rgb(color))
            }))
        } else {
            let frac = match (s.status, s.fraction()) {
                (Status::Completed, _) => 1.0,
                (_, Some(f)) => f as f32,
                _ => 0.0,
            };
            track.flex().when(rtl(), |d| d.justify_end()).child(div().h_full().rounded_full().bg(rgb(color)).w(relative(frac)))
        }
    }

    fn detail(s: &Snapshot) -> String {
        let mut parts: Vec<String> = Vec::new();
        match (s.size, s.status) {
            (Some(t), Status::Completed) => parts.push(fmt_size(t)),
            (Some(t), _) => parts.push(trf!("%ls of %ls", fmt_size(s.done), fmt_size(t))),
            (None, _) if s.done > 0 => parts.push(fmt_size(s.done)),
            _ => {}
        }
        let status = match (s.status, s.phase) {
            (Status::Downloading, Phase::Connecting) => tr("Connecting…"),
            (Status::Downloading, Phase::Retrying { secs, attempt }) => trf!("No connection, retrying in %d s (try %d)", secs as i32, attempt as i32),
            (Status::Downloading, Phase::Stopping) => tr("Stopping…"),
            (Status::Downloading, Phase::Finishing) => tr("Finishing…"),
            (Status::Downloading, _) => {
                let mut x = trf!("%ls/s", fmt_size(s.speed as u64));
                if let Some(e) = s.eta {
                    x.push_str(" · ");
                    x.push_str(&trf!("%ls left", fmt_secs(e)));
                }
                if s.connections > 1 {
                    x.push_str(" · ");
                    x.push_str(&trf!("%d connections", s.connections as i32));
                }
                x
            }
            (st, _) => tr(st.label()),
        };
        parts.push(status);
        if let Some((i, n)) = s.video.as_ref().and_then(|v| v.item) {
            parts.push(trf!("video %d of %d", i as i32, n as i32));
        }
        if s.status == Status::Completed {
            if s.hashing {
                parts.push(tr("SHA-256…"));
            }
        } else if s.kind == Kind::File && !s.resumable && s.size.is_some() && s.status == Status::Downloading {
            parts.push(tr("no resume support"));
        }
        parts.join(" · ")
    }

    fn row(&self, s: &Snapshot, cx: &mut Context<Self>) -> Div {
        let id = s.id;
        let name = if s.name.is_empty() { naming::name_from_url(&s.url).unwrap_or_else(|| s.url.clone()) } else { s.name.clone() };
        let ic = match (s.kind, s.status) {
            (_, Status::Completed) => "status-ok",
            (_, Status::Failed) => "status-fail",
            (_, Status::Paused | Status::Canceled) => "status-pending",
            (Kind::Video, _) => "play",
            _ => "download",
        };
        let ic_color = match s.status {
            Status::Completed => OK,
            Status::Failed => REC,
            _ => MUTED,
        };
        let mut actions = hrow().gap(px(2.)).flex_none();
        let path = s.path.clone();
        match s.status {
            Status::Queued | Status::Downloading => {
                actions = actions.child(icon_button(("dl-pause", id as usize), "pause", 12.).on_click(move |_, _, _| engine().pause(id)));
                actions = actions.child(icon_button(("dl-cancel", id as usize), "stop", 12.).on_click(move |_, _, _| engine().cancel(id)));
            }
            Status::Paused | Status::Failed | Status::Canceled => {
                let label = if s.status == Status::Paused { "Resume" } else { "Try again" };
                actions = actions.child(button(("dl-resume", id as usize), t(label)).on_click(move |_, _, _| engine().resume(id)));
                if s.kind == Kind::File {
                    actions = actions.child(button(("dl-refresh", id as usize), t("Refresh address")).on_click(cx.listener(move |v: &mut DownloadsView, _, window, cx| {
                        v.refresh_for = Some(id);
                        v.refresh_box.update(cx, |b, cx| b.set_text("", cx));
                        v.refresh_box.read(cx).focus(window);
                        cx.notify();
                    })));
                }
            }
            Status::Completed => {
                if let Some(p) = path.clone() {
                    let p2 = p.clone();
                    actions = actions
                        .child(icon_button(("dl-open", id as usize), "file", 12.).on_click(move |_, _, _| {
                            util::open(&p.to_string_lossy(), "", false);
                        }))
                        .child(icon_button(("dl-reveal", id as usize), "folder", 12.).on_click(move |_, _, _| reveal(&p2)));
                }
                if s.kind == Kind::File && s.sha256.is_none() && !s.hashing {
                    actions = actions.child(icon_button(("dl-sha", id as usize), "code", 12.).on_click(move |_, _, _| engine().compute_sha256(id)));
                }
            }
        }
        let url = s.url.clone();
        actions = actions
            .child(icon_button(("dl-copy", id as usize), "link", 12.).on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(url.clone()))))
            .child(icon_button(("dl-remove", id as usize), "x", 12.).on_click(move |_, _, _| engine().remove(id, false)));
        if s.status == Status::Completed && path.is_some() {
            let nm = name.clone();
            actions = actions.child(icon_button(("dl-remove-file", id as usize), "trash", 12.).on_click(cx.listener(move |_, _, window, cx| {
                super::ui_rows::confirm(window, cx, trf!("Move \"%ls\" to the Recycle Bin?", nm), tr("The download is removed from the list and its file goes to the Recycle Bin."), tr("Remove with file"), move || engine().remove(id, true));
            })));
        }
        let mut body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.))
            .px(px(10.))
            .py(px(8.))
            .rounded(px(8.))
            .bg(rgb(RAISE))
            .child(hrow().gap(px(10.)).child(icon(ic, 16., ic_color)).child(text_col(name, Self::detail(s))).child(actions))
            .child(Self::progress_bar(s));
        if let (Some(e), Status::Failed | Status::Downloading) = (&s.error, s.status) {
            body = body.child(div().text_size(px(11.5)).text_color(rgb(if s.status == Status::Failed { REC } else { MUTED })).when(rtl(), |d| d.text_right()).child(crate::rtl_text::para(tr_error(e))));
        }
        if let Some(h) = &s.sha256 {
            let h2 = h.clone();
            body = body.child(
                hrow()
                    .gap(px(6.))
                    .child(small(v("SHA-256")))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(11.)).text_color(rgb(FG)).child(h.clone()))
                    .child(icon_button(("dl-sha-copy", id as usize), "copy", 11.).on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(h2.clone())))),
            );
        }
        if self.refresh_for == Some(id) {
            body = body.child(
                hrow()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().child(self.refresh_box.clone()))
                    .child(primary_button(("dl-refresh-ok", id as usize), t("Use this address")).on_click(cx.listener(|v: &mut DownloadsView, _, _, cx| v.apply_refresh(cx))))
                    .child(button(("dl-refresh-cancel", id as usize), t("Cancel")).on_click(cx.listener(|v: &mut DownloadsView, _, _, cx| {
                        v.refresh_for = None;
                        cx.notify();
                    }))),
            );
        }
        body
    }
}

impl Render for DownloadsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = hrow()
            .gap(px(6.))
            .child(chip("dl-tab-file", t("File"), self.tab == Tab::File).on_click(cx.listener(|v: &mut DownloadsView, _, _, cx| {
                v.tab = Tab::File;
                cx.notify();
            })))
            .child(chip("dl-tab-video", t("Video"), self.tab == Tab::Video).on_click(cx.listener(|v: &mut DownloadsView, _, _, cx| {
                v.tab = Tab::Video;
                v.check_tools(cx);
                cx.notify();
            })));
        let add = if self.tab == Tab::File { self.file_panel(cx) } else { self.video_panel(cx) };

        let count = |f: Filter| self.items.iter().filter(|s| matches(f, s)).count();
        let mut filters = hrow().gap(px(6.)).flex_wrap();
        for (i, (f, label)) in [(Filter::All, "All"), (Filter::Active, "Active"), (Filter::Completed, "Completed"), (Filter::Failed, "Failed")].into_iter().enumerate() {
            filters = filters.child(chip(("dl-filter", i), v(format!("{} ({})", tr(label), count(f))), self.filter == f).on_click(cx.listener(move |v: &mut DownloadsView, _, _, cx| {
                v.filter = f;
                cx.notify();
            })));
        }
        let any_done = self.items.iter().any(|s| s.status == Status::Completed);
        let any_active = self.items.iter().any(|s| s.status.is_active());
        let any_paused = self.items.iter().any(|s| matches!(s.status, Status::Paused | Status::Failed));
        filters = filters
            .child(div().flex_1())
            .when(any_active, |d| d.child(button("dl-pause-all", t("Pause all")).on_click(|_, _, _| engine().pause_all())))
            .when(any_paused, |d| d.child(button("dl-resume-all", t("Resume all")).on_click(|_, _, _| engine().resume_all())))
            .when(any_done, |d| d.child(button("dl-clear", t("Clear completed")).on_click(|_, _, _| engine().clear_completed())));

        let shown: Vec<Snapshot> = self.items.iter().rev().filter(|s| matches(self.filter, s)).cloned().collect();
        let mut list = panel(t("Downloads")).child(filters);
        if shown.is_empty() {
            list = list.child(note(tr(if self.items.is_empty() { "No downloads yet. Paste a link above, or send one from your browser with \"Download with Kinora\"." } else { "Nothing here." })));
        } else {
            for s in shown.iter().take(300) {
                list = list.child(self.row(s, cx));
            }
        }

        let page = page_column(window)
            .child(page_head("Downloads", "Fast downloads with several connections at once. Pause, resume after a restart or a lost connection, and download videos with yt-dlp."))
            .when_some(self.msg.clone(), |d, m| d.child(status_line(&m)))
            .child(tabs)
            .child(add)
            .child(list)
            .child(div().child(tf!("Settings: %ls", tr(kinora_downloads::PAGE))).text_size(px(11.5)).text_color(rgb(FAINT)).id("dl-settings").cursor_pointer().on_click(|_, _, _| kinora_shell_core::services::open_settings(kinora_downloads::PAGE)));
        div().id("downloads-tool").size_full().overflow_y_scroll().track_scroll(&self.scroll).p(px(SP_PAGE)).font_family(ui_font()).child(page)
    }
}

fn matches(f: Filter, s: &Snapshot) -> bool {
    match f {
        Filter::All => true,
        Filter::Active => matches!(s.status, Status::Queued | Status::Downloading | Status::Paused),
        Filter::Completed => s.status == Status::Completed,
        Filter::Failed => matches!(s.status, Status::Failed | Status::Canceled),
    }
}
