//! Image tools view: compress / resize / convert a batch of images (JPEG, PNG, WebP lossy or
//! lossless, AVIF), keep or strip EXIF, output next to the originals (with a suffix) or into a
//! folder; progress and before / after sizes. Logic: `kinora_files::images` (background thread).

use super::ui_rows::{hrow, note, row_shell, text_col};
use super::rename::{caption, drop_zone, expand_dropped, page_head, panel, rtl, small, status_line, stepper, watch_signal};
use super::{Group, ToolInfo};
use crate::rtl_text::{t, tf, v};
use crate::settings_ui::{TextEvent, TextField};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_files::fsx::{self, file_name, fmt_size};
use kinora_files::images::{self, Format, Options, FORMATS};
use kinora_files::module::{KEY_IMG_EXIF, KEY_IMG_QUALITY, KEY_IMG_SKIP_LARGER, KEY_IMG_SUFFIX};
use kinora_shell_core::{settings, tr, trf};
use std::collections::HashSet;
use std::path::PathBuf;

pub const INFO: ToolInfo = ToolInfo { id: "images", title: "Image tools", icon: "image", group: Group::Productivity };

pub fn view(window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| ImagesView::new(window, cx)).into()
}

/// `images:<paths>` from the Explorer menu (GPUI thread).
pub fn open_request(cx: &mut App, id: &str) {
    if let Some(paths) = kinora_files::route_paths(id, "images") {
        images::request(paths);
    }
    crate::hub::open(cx, Some(INFO.id));
}

const SIZES: [u32; 5] = [3840, 2560, 1920, 1280, 800];
const SHOW: usize = 300;

pub struct ImagesView {
    files: Vec<PathBuf>,
    opts: Options,
    width: Entity<TextField>,
    height: Entity<TextField>,
    suffix: Entity<TextField>,
    msg: Option<(String, bool)>,
    scroll: ScrollHandle,
    _subs: Vec<Subscription>,
}

fn parse_px(s: &str) -> u32 {
    s.trim().parse::<u32>().unwrap_or(0).min(65_535)
}

impl ImagesView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let opts = Options {
            quality: settings::get_int(KEY_IMG_QUALITY, 82).clamp(1, 100) as u8,
            suffix: settings::get_str(KEY_IMG_SUFFIX, "-small"),
            keep_exif: settings::get_bool(KEY_IMG_EXIF, false),
            skip_larger: settings::get_bool(KEY_IMG_SKIP_LARGER, true),
            ..Default::default()
        };
        let width = cx.new(|cx| TextField::new(String::new(), "Max width", window, cx));
        let height = cx.new(|cx| TextField::new(String::new(), "Max height", window, cx));
        let suffix = cx.new(|cx| TextField::new(opts.suffix.clone(), "Name suffix", window, cx));
        let subs = vec![
            cx.subscribe(&width, |v: &mut ImagesView, f, ev: &TextEvent, cx| {
                if *ev == TextEvent::Changed {
                    v.opts.max_width = parse_px(f.read(cx).text());
                    cx.notify();
                }
            }),
            cx.subscribe(&height, |v: &mut ImagesView, f, ev: &TextEvent, cx| {
                if *ev == TextEvent::Changed {
                    v.opts.max_height = parse_px(f.read(cx).text());
                    cx.notify();
                }
            }),
            cx.subscribe(&suffix, |v: &mut ImagesView, f, ev: &TextEvent, cx| {
                if *ev == TextEvent::Changed {
                    v.opts.suffix = f.read(cx).text().to_owned();
                    cx.notify();
                }
            }),
        ];
        watch_signal(cx, |v: &mut ImagesView, cx| {
            let req = images::take_requests();
            if !req.is_empty() {
                v.add(req);
            }
            cx.notify();
        });
        let mut v = ImagesView { files: Vec::new(), opts, width, height, suffix, msg: None, scroll: ScrollHandle::new(), _subs: subs };
        let req = images::take_requests();
        if !req.is_empty() {
            v.add(req);
        }
        v
    }

    fn add(&mut self, paths: Vec<PathBuf>) {
        let mut have: HashSet<String> = self.files.iter().map(|p| fsx::path_key(p)).collect();
        let mut skipped = 0;
        for p in expand_dropped(&paths, false) {
            if !images::is_image(&p) {
                skipped += 1;
                continue;
            }
            if have.insert(fsx::path_key(&p)) {
                self.files.push(p);
            }
        }
        self.msg = (skipped > 0).then(|| (trf!("%d files are not images this tool can read (JPEG, PNG, WebP, GIF, BMP, TIFF, ICO).", skipped), true));
    }

    fn pick(&mut self, folders: bool, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: !folders, directories: folders, multiple: true, prompt: Some(tr("Add images").into()) });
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

    fn pick_out(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some(tr("Choose folder").into()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await {
                let _ = this.update(cx, |v, cx| {
                    v.opts.out_dir = paths.pop();
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn set_size(&mut self, n: u32, cx: &mut Context<Self>) {
        self.opts.max_width = n;
        self.opts.max_height = n;
        let s = if n == 0 { String::new() } else { n.to_string() };
        self.width.update(cx, |f, cx| f.set_text(s.clone(), cx));
        self.height.update(cx, |f, cx| f.set_text(s, cx));
        cx.notify();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.files.is_empty() || images::job().running {
            return;
        }
        // results next to the originals need a suffix or another format, else they would only
        // get a "(2)" name
        if images::start(self.files.clone(), self.opts.clone()) {
            self.msg = None;
        }
        cx.notify();
    }

    fn options(&self, cx: &mut Context<Self>) -> Div {
        let o = &self.opts;
        let mut formats = hrow().gap(px(4.)).flex_wrap();
        for f in FORMATS {
            formats = formats.child(chip(SharedString::from(format!("img-fmt-{}", f.label())), t(f.label()), o.format == f).on_click(cx.listener(move |v, _, _, cx| {
                v.opts.format = f;
                cx.notify();
            })));
        }
        let lossy = matches!(o.format, Format::Jpeg | Format::Avif | Format::Same) || (o.format == Format::WebP && !o.webp_lossless);
        let wl = o.webp_lossless;
        let po = o.png_optimize;
        let formats = formats
            .when(o.format == Format::WebP, |d| {
                d.child(chip("img-webp-lossless", t("Lossless"), wl).on_click(cx.listener(|v, _, _, cx| {
                    v.opts.webp_lossless = !v.opts.webp_lossless;
                    cx.notify();
                })))
            })
            .when(matches!(o.format, Format::Png | Format::Same), |d| {
                d.child(chip("img-png-opt", t("Optimize PNG"), po).on_click(cx.listener(|v, _, _, cx| {
                    v.opts.png_optimize = !v.opts.png_optimize;
                    cx.notify();
                })))
            });

        let cur = if o.max_width == o.max_height { o.max_width } else { u32::MAX };
        let mut sizes = hrow().gap(px(4.)).flex_wrap().child(chip("img-size-0", t("Original size"), o.max_width == 0 && o.max_height == 0).on_click(cx.listener(|v, _, _, cx| v.set_size(0, cx))));
        for n in SIZES {
            sizes = sizes.child(chip(("img-size", n as usize), n.to_string(), cur == n).on_click(cx.listener(move |v, _, _, cx| v.set_size(n, cx))));
        }
        let out = match &o.out_dir {
            Some(d) => d.display().to_string(),
            None => tr("Next to each original"),
        };
        let (exif, skip) = (o.keep_exif, o.skip_larger);
        panel(t("Options"))
            .child(caption("Format"))
            .child(formats)
            .when(o.format == Format::Avif, |d| d.child(small(tr("AVIF makes the smallest files but takes a while per image."))))
            .when(lossy, |d| {
                d.child(label_row(
                    "img-q",
                    tr("Quality"),
                    tr("JPEG, WebP and AVIF. 75–85 looks the same as the original for most photos."),
                    stepper("img-quality", o.quality as i64, 10, 100, 5, cx, |v: &mut ImagesView, n, cx| {
                        v.opts.quality = n as u8;
                        cx.notify();
                    }),
                ))
            })
            .child(caption("Longest side at most"))
            .child(sizes)
            .child(hrow().gap(px(8.)).child(div().w(px(130.)).child(self.width.clone())).child(small("×")).child(div().w(px(130.)).child(self.height.clone())).child(small(tr("pixels; empty = any. Images are never enlarged."))))
            .child(
                label_row("img-exif", tr("Keep photo details (EXIF)"), tr("Camera, date and location. Off removes them, which is safer for sharing. Photos are always turned upright."), toggle(exif))
                    .cursor_pointer()
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.opts.keep_exif = !v.opts.keep_exif;
                        cx.notify();
                    })),
            )
            .child(
                label_row("img-skip", tr("Keep the original when the result is not smaller"), tr("Only when the size and format stay the same."), toggle(skip)).cursor_pointer().on_click(cx.listener(|v, _, _, cx| {
                    v.opts.skip_larger = !v.opts.skip_larger;
                    cx.notify();
                })),
            )
            .child(caption("Save to"))
            .child(
                hrow()
                    .gap(px(6.))
                    .flex_wrap()
                    .child(chip("img-out-here", t("Next to each original"), o.out_dir.is_none()).on_click(cx.listener(|v, _, _, cx| {
                        v.opts.out_dir = None;
                        cx.notify();
                    })))
                    .child(chip("img-out-dir", t("In a folder…"), o.out_dir.is_some()).on_click(cx.listener(|v, _, _, cx| v.pick_out(cx))))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(small(out))),
            )
            .child(hrow().gap(px(8.)).child(div().w(px(140.)).flex_none().child(caption("Name suffix"))).child(div().flex_1().child(self.suffix.clone())))
            .child(small(trf!("Example: %ls", {
                let fmt = match o.format {
                    Format::Same => "jpg",
                    f => f.ext(),
                };
                format!("photo{}.{fmt}", o.suffix.trim())
            })))
    }
}

impl Render for ImagesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let job = images::job();
        let running = job.running;

        // ---- files ----
        let mut list = div().flex().flex_col();
        for (i, p) in self.files.iter().take(SHOW).enumerate() {
            let size = std::fs::metadata(p).map(|m| fmt_size(m.len())).unwrap_or_default();
            list = list.child(
                row_shell(("img-file", i))
                    .child(icon("image", 14., MUTED))
                    .child(text_col(file_name(p), p.parent().map(|d| d.display().to_string()).unwrap_or_default()))
                    .child(small(size))
                    .child(icon_button(("img-file-x", i), "x", 10.).on_click(cx.listener(move |v, _, _, cx| {
                        if i < v.files.len() {
                            v.files.remove(i);
                        }
                        cx.notify();
                    }))),
            );
        }
        if self.files.len() > SHOW {
            list = list.child(small(trf!("and %d more", (self.files.len() - SHOW) as i32)));
        }
        let files = panel(tf!("Images (%d)", self.files.len() as i32))
            .child(
                hrow()
                    .gap(px(6.))
                    .flex_wrap()
                    .child(button("img-add", t("Add images…")).child(icon("image", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.pick(false, cx))))
                    .child(button("img-add-dir", t("Add a folder…")).child(icon("folder", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.pick(true, cx))))
                    .when(!self.files.is_empty() && !running, |d| {
                        d.child(button("img-clear", t("Clear list")).on_click(cx.listener(|v, _, _, cx| {
                            v.files.clear();
                            images::clear();
                            cx.notify();
                        })))
                    }),
            )
            .when(self.files.is_empty(), |d| {
                d.child(drop_zone("img-drop", "image", "Drop images or folders here").on_drop(cx.listener(|v, paths: &ExternalPaths, _, cx| {
                    v.add(paths.paths().to_vec());
                    cx.notify();
                })))
            })
            .child(list);

        // ---- run / progress ----
        let n = self.files.len();
        let frac = if job.total > 0 { job.done as f32 / job.total as f32 } else { 0. };
        let run = panel(t("Run"))
            .when(running || job.total > 0, |d| {
                d.child(
                    div()
                        .w_full()
                        .h(px(6.))
                        .rounded_full()
                        .bg(rgb(LINE))
                        .child(div().h_full().w(relative(frac)).rounded_full().bg(rgb(if running { ZOOM } else { OK }))),
                )
                .child(small(if running { trf!("%d of %d…", job.done as i32, job.total as i32) } else if job.cancelled { trf!("Stopped after %d of %d.", job.done as i32, job.total as i32) } else { trf!("Done: %d of %d.", job.done as i32, job.total as i32) }))
            })
            .child(
                hrow()
                    .gap(px(8.))
                    .child(div().flex_1())
                    .when(running, |d| d.child(button("img-cancel", t("Stop")).on_click(|_, _, _| images::cancel())))
                    .child(
                        primary_button("img-run", tf!("Process %d images", n as i32))
                            .when(n == 0 || running, |d| d.opacity(0.4).cursor_default())
                            .on_click(cx.listener(|v, _, _, cx| v.start(cx))),
                    ),
            );

        // ---- results ----
        let results = (!job.results.is_empty()).then(|| {
            let (before, after) = job.totals();
            let mut rows = div().flex().flex_col();
            for (i, (src, r)) in job.results.iter().enumerate().take(SHOW) {
                let row = row_shell(("img-res", i));
                rows = rows.child(match r {
                    Ok(d) => {
                        let pct = images::saved_percent(d.before, d.after);
                        let detail = match &d.out {
                            Some(o) => {
                                let mut s = format!("{} → {}", fmt_size(d.before), fmt_size(d.after));
                                if d.new_size != d.size {
                                    s.push_str(&format!(" · {}×{} → {}×{}", d.size.0, d.size.1, d.new_size.0, d.new_size.1));
                                }
                                s.push_str(" · ");
                                s.push_str(&file_name(o));
                                s
                            }
                            None => tr("Kept the original: the result was not smaller"),
                        };
                        let out = d.out.clone();
                        row.child(icon("check", 13., OK))
                            .child(text_col(file_name(src), detail))
                            .when(d.out.is_some(), |r| r.child(div().flex_none().text_size(px(12.)).text_color(rgb(if pct >= 0 { OK } else { REC })).child(if pct >= 0 { format!("−{pct}%") } else { format!("+{}%", -pct) })))
                            .when_some(out, |r, o| r.child(icon_button(("img-res-open", i), "folder", 11.).on_click(move |_, _, _| fsx::reveal(&o))))
                    }
                    Err(e) => row.child(icon("x", 13., REC)).child(text_col(file_name(src), e.clone())),
                });
            }
            panel(t("Results"))
                .child(small(trf!("%ls → %ls (saved %d%%)", fmt_size(before), fmt_size(after), images::saved_percent(before, after))))
                .child(rows)
        });

        div()
            .id("images-tool")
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
            .child(page_head("Image tools", "Make images smaller, resize them or convert them to JPEG, PNG, WebP or AVIF. Originals are never changed."))
            .when_some(self.msg.clone(), |d, m| d.child(status_line(&m)))
            .child(files)
            .child(self.options(cx))
            .child(run)
            .children(results)
            .child(div().when(rtl(), |d| d.text_right()).child(note(tr("HEIC (iPhone) and AVIF images cannot be opened yet; convert them on the phone or save them as JPEG first."))))
            .child(div().id("img-settings").cursor_pointer().text_size(px(11.5)).text_color(rgb(FAINT)).child(v(trf!("Defaults: Settings → %ls", tr(kinora_files::PAGE)))).on_click(|_, _, _| kinora_shell_core::services::open_settings(kinora_files::PAGE)))
    }
}
