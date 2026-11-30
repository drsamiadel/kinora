//! Explorer menu tool: turn the "Kinora" item of File Explorer's right-click menu on / off,
//! choose its actions, see where each one shows, and get to the classic-menu tweak. Logic lives
//! in `kinora_explorer` (registry layout, `kinora.exe --explorer …` command line, request
//! listener); this view only flips the settings and asks the crate to apply them.
//!
//! Also routes the tool ids the menu sends (`main.rs` `handle()` → [`handles`] / [`open_request`]).
use super::clean::{hrow, note, row_shell, text_col};
use super::{Group, ToolInfo};
use crate::rtl_text::{para, t, v};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_explorer::actions::{split_tool_id, Action, ALL};
use kinora_explorer::layout::contexts_of;
use kinora_explorer::modern::{self, Op};
use kinora_explorer::{menu, openwith};
use kinora_shell_core::{i18n, services, settings, tr, trf};
use std::path::PathBuf;
use std::time::Duration;

pub const INFO: ToolInfo = ToolInfo { id: "explorer-menu", title: "Explorer menu", icon: "menu", group: Group::Developer };

pub fn view(_window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|_| ExplorerMenuView).into()
}

pub struct ExplorerMenuView;

fn checkbox(on: bool) -> Div {
    div()
        .size(px(16.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .border_1()
        .border_color(rgb(if on { ZOOM } else { FAINT }))
        .when(on, |d| d.bg(rgb(ZOOM)).child(icon("check", 11., 0xffffff)))
}

fn badge(text: impl Into<SharedString>, color: u32) -> Div {
    div().flex_none().px(px(7.)).py(px(2.)).rounded(px(6.)).bg(rgb(RAISE2)).text_size(px(10.5)).text_color(rgb(color)).child(v(text))
}

fn section(text: &str) -> Div {
    div().pt(px(14.)).pb(px(4.)).child(label(t(text)))
}

/// Wrapping paragraph aligned to the reading side.
fn wrap(text: String, size: f32, color: u32) -> Div {
    div().w_full().text_size(px(size)).text_color(rgb(color)).when(i18n::rtl(), |d| d.text_right()).child(para(text))
}

/// Flip a setting and write the registry now (the module re-checks on the settings change too;
/// an identical layout is not written twice).
fn set_and_apply(key: &str, on: bool) {
    settings::set_bool(key, on);
    let _ = menu::apply();
}

/// Run a Windows 11 menu operation on a worker thread and re-render until it is done.
fn run_modern(cx: &mut Context<ExplorerMenuView>, op: Op) {
    modern::start(op);
    cx.spawn(async move |this, cx| loop {
        cx.background_executor().timer(Duration::from_millis(300)).await;
        let busy = modern::busy();
        if this.update(cx, |_, cx| cx.notify()).is_err() || !busy {
            break;
        }
    })
    .detach();
    cx.notify();
}

/// Ask first, then [`run_modern`].
fn confirm_modern(window: &mut Window, cx: &mut Context<ExplorerMenuView>, msg: String, detail: String, yes: String, op: Op) {
    let rx = window.prompt(PromptLevel::Info, &msg, Some(&detail), &[PromptButton::ok(yes), PromptButton::cancel(tr("Cancel"))], cx);
    cx.spawn(async move |this, cx| {
        if let Ok(0) = rx.await {
            let _ = this.update(cx, |_, cx| run_modern(cx, op));
        }
    })
    .detach();
}

/// The "New Windows 11 menu" card: opt-in first-level entry (signed sparse package).
fn modern_card(wanted_menu: bool, cx: &mut Context<ExplorerMenuView>) -> Div {
    let st = modern::status();
    let busy = modern::busy();
    let on = modern::wanted() && st.installed();
    let last_err = modern::last().and_then(|(op, r)| r.err().filter(|_| op != Op::RestartExplorer).map(|e| (op, e)));
    let status = if busy {
        tr("Working… (Windows may ask for administrator permission once)")
    } else if !st.supported {
        tr("Needs Windows 11.")
    } else if !st.dll {
        tr("kinora_shellext.dll is missing next to kinora.exe, so this cannot be turned on.")
    } else if let Some((_, e)) = &last_err {
        trf!("Could not finish: %ls", e)
    } else if on && (st.moved || st.outdated) {
        tr("Kinora was moved or updated: the entry is being registered again.")
    } else if on {
        tr("On: Kinora is on the first level of the Windows 11 menu for files, folders and folder background. Drives keep it under \"Show more options\".")
    } else if st.installed() {
        tr("Installed but hidden. Click here to remove it completely.")
    } else if st.trusted || st.cert {
        tr("Off, but the Kinora Local certificate is still on this PC. Click here to remove it.")
    } else if !wanted_menu {
        tr("Turn on the menu above first.")
    } else {
        tr("Off. Turning it on asks for administrator permission once.")
    };
    let leftovers = st.installed() || st.trusted || st.cert;
    let can_toggle = !busy && (leftovers || st.supported && st.dll && wanted_menu);
    let row = label_row("modern-on", tr("Show Kinora in the new Windows 11 menu"), status, toggle(on))
        .when(can_toggle, |d| d.cursor_pointer())
        .when(!can_toggle, |d| d.opacity(0.6))
        .on_click(cx.listener(move |_, _, window, cx| {
            if !can_toggle {
                return;
            }
            // anything of ours on the PC → the switch removes it all
            let st = modern::status();
            if st.installed() || st.trusted || st.cert {
                confirm_modern(
                    window,
                    cx,
                    tr("Remove Kinora from the new Windows 11 menu?"),
                    tr("Kinora removes its app package, then the Kinora Local certificate from this PC and from Trusted People (one administrator prompt). The classic entry under \"Show more options\" comes back."),
                    tr("Remove"),
                    Op::Uninstall,
                );
            } else {
                confirm_modern(
                    window,
                    cx,
                    tr("Show Kinora in the new Windows 11 menu?"),
                    tr("Windows shows only signed app packages on the first level of the menu. Kinora will:\n• create a code-signing certificate \"CN=Kinora Local\" for your account (its private key never leaves this PC);\n• add that certificate to Trusted People on this PC (one administrator prompt). Windows will then accept app packages signed with it — only Kinora has its key; it is not a root certificate and does not make websites or other programs trusted;\n• sign a small app package for this Kinora folder and register it for your account.\nTurning this off removes the package, the certificate and the trust again."),
                    tr("Continue"),
                    Op::Install,
                );
            }
        }));
    let restart = hrow()
        .gap(px(SP_ROW))
        .child(
            button("restart-explorer", tr("Restart Explorer")).child(icon("restart", 12., FG)).on_click(cx.listener(|_, _, window, cx| {
                confirm_modern(
                    window,
                    cx,
                    tr("Restart File Explorer?"),
                    tr("The taskbar and open folder windows close and come back in a few seconds."),
                    tr("Restart"),
                    Op::RestartExplorer,
                );
            })),
        )
        .child(div().flex_1().min_w_0().text_size(px(11.5)).text_color(rgb(FAINT)).when(i18n::rtl(), |d| d.text_right()).child(para(tr(
            "Usually not needed. If the new entry does not show, restart Explorer once.",
        ))));
    panel_card()
        .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).when(i18n::rtl(), |d| d.text_right()).child(t("New Windows 11 menu")))
        .child(row)
        .child(wrap(
            tr("Kinora shows in the first menu, without \"Show more options\". It follows the actions chosen below. Windows needs a signed app package for this; Kinora signs one on this PC with its own certificate."),
            11.5,
            MUTED,
        ))
        .when(on || matches!(modern::last(), Some((Op::Install, Ok(()))) | Some((Op::RestartExplorer, _))), |d| d.child(restart))
}

/// A small drawing of a right-click menu: a title, faint placeholder rows and the highlighted
/// row(s) the user is looking for.
fn menu_mock(title: &str, rows: &[(Option<&str>, &str, bool)]) -> Div {
    let rtl = i18n::rtl();
    let mut m = div().w_full().flex().flex_col().gap(px(2.)).p(px(6.)).rounded(px(8.)).bg(rgb(BG)).border_1().border_color(rgb(LINE));
    for (ic, text, hot) in rows {
        let row = hrow()
            .w_full()
            .h(px(26.))
            .gap(px(SP_ROW))
            .px(px(8.))
            .rounded(px(5.))
            .when(*hot, |d| d.bg(rgb(RAISE2)).border_1().border_color(rgb(ZOOM)))
            .child(match ic {
                Some(name) => icon(name, 12., if *hot { FG } else { FAINT }).into_any_element(),
                None => div().size(px(12.)).flex_none().into_any_element(),
            });
        m = m.child(if text.is_empty() {
            row.child(div().h(px(6.)).w(relative(0.55)).rounded_full().bg(rgb(RAISE2)))
        } else {
            row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(11.5))
                    .text_color(rgb(if *hot { FG } else { MUTED }))
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .when(rtl, |d| d.text_right())
                    .child(t(text)),
            )
        });
    }
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(div().w_full().text_size(px(11.)).text_color(rgb(MUTED)).when(rtl, |d| d.text_right()).child(t(title)))
        .child(m)
}

impl Render for ExplorerMenuView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wanted = menu::wanted();
        let installed = menu::installed();
        let err = menu::last_error();
        let status = match (&err, wanted, installed) {
            (Some(e), _, _) => trf!("Could not update the menu: %ls", e),
            (None, true, true) => tr("On: right-click a file, folder, empty space in a folder or a drive."),
            (None, true, false) => tr("No action is turned on, so nothing is added."),
            (None, false, _) => tr("Off: nothing of Kinora is in the right-click menu."),
        };

        let main = label_row("menu-on", tr("Add Kinora to the right-click menu"), status, toggle(wanted)).cursor_pointer().on_click(cx.listener(move |_, _, _, cx| {
            set_and_apply(menu::KEY, !wanted);
            cx.notify();
        }));

        // Where the item is: on Windows 11 under "Show more options" (drawn, so it is found).
        let win11 = menu::is_windows_11();
        let classic = menu::classic_menu_on();
        let modern_on = modern::wanted() && modern::status().installed();
        let mut where_card = panel_card().child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).when(i18n::rtl(), |d| d.text_right()).child(t("Where to find it")));
        if win11 && !classic && modern_on {
            where_card = where_card
                .child(wrap(tr("Right-click a file, a folder or empty space in a folder: Kinora is in the first menu. On drives it is under \"Show more options\"."), 12.5, FG))
                .child(menu_mock("Windows 11 menu", &[(None, "", false), (Some("menu"), "Open with", false), (Some("sparkle"), "Kinora", true), (Some("layout"), "Show more options", false)]));
        } else if win11 && !classic {
            where_card = where_card
                .child(wrap(
                    tr("Right-click a file, then choose \"Show more options\": Kinora is in that second menu. Shift + right-click opens it directly."),
                    12.5,
                    FG,
                ))
                .child(
                    hrow()
                        .w_full()
                        .items_center()
                        .gap(px(SP_GAP))
                        .child(menu_mock("1. Windows 11 menu", &[(None, "", false), (Some("menu"), "Open with", false), (None, "", false), (Some("layout"), "Show more options", true)]))
                        .child(icon("chevron", 14., MUTED).with_transformation(Transformation::rotate(radians(if i18n::rtl() { std::f32::consts::FRAC_PI_2 } else { -std::f32::consts::FRAC_PI_2 }))))
                        .child(menu_mock("2. More options", &[(None, "", false), (Some("sparkle"), "Kinora", true), (None, "", false), (None, "", false)])),
                )
                .child(hrow().gap(px(SP_ROW)).child(button("classic-menu", tr("Use the classic menu")).child(icon("sliders", 12., FG)).on_click(|_, _, _| services::open_tool("tweaks"))).child(
                    div().flex_1().min_w_0().text_size(px(11.5)).text_color(rgb(FAINT)).when(i18n::rtl(), |d| d.text_right()).child(para(tr("Puts Kinora at the top of the menu.")))
                ));
        } else {
            let place = if !win11 {
                tr("The Kinora item is in the right-click menu itself.")
            } else {
                tr("The classic right-click menu is on, so Kinora shows at the top of the menu.")
            };
            where_card = where_card.child(wrap(place, 12.5, FG)).child(menu_mock("Right-click menu", &[(None, "", false), (Some("sparkle"), "Kinora", true), (None, "", false)]));
        }

        // "Open with" for PDF files: first level of the Windows 11 menu.
        let ow_on = settings::get_bool(openwith::KEY, true);
        let ow_installed = menu::open_with_installed();
        let ow_status = if !wanted {
            tr("Turn on the menu above to add Kinora to \"Open with\".")
        } else if ow_on && ow_installed {
            tr("Kinora is listed in \"Open with\" for PDF files.")
        } else if ow_on {
            tr("Not registered yet.")
        } else {
            tr("Off: Kinora is not offered in \"Open with\".")
        };
        let open_with = panel_card()
            .when(!wanted, |d| d.opacity(0.6))
            .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).when(i18n::rtl(), |d| d.text_right()).child(t("Open PDF files with Kinora")))
            .child(
                label_row("ow-on", tr("Offer Kinora in \"Open with\" for PDF files"), ow_status, toggle(wanted && ow_on)).cursor_pointer().on_click(cx.listener(move |_, _, _, cx| {
                    if wanted {
                        set_and_apply(openwith::KEY, !ow_on);
                    }
                    cx.notify();
                })),
            )
            .child(wrap(tr("Shows on the first level of the Windows 11 right-click menu. Your default PDF app does not change."), 11.5, MUTED))
            .child(
                hrow()
                    .gap(px(SP_ROW))
                    .child(
                        button("ow-default", tr("Make Kinora the default PDF app")).child(icon("link", 12., FG)).on_click(move |_, _, cx| {
                            cx.open_url(if ow_installed { openwith::DEFAULT_APPS_URI } else { openwith::DEFAULT_APPS_PLAIN_URI });
                        }),
                    )
                    .child(div().flex_1().min_w_0().text_size(px(11.5)).text_color(rgb(FAINT)).when(i18n::rtl(), |d| d.text_right()).child(para(tr(
                        "Opens Windows Settings: you choose the default app there. Kinora never changes it on its own.",
                    )))),
            );

        // actions
        let mut list = div().flex().flex_col();
        for a in ALL {
            let on = menu::action_on(a);
            let places: Vec<String> = contexts_of(a).iter().map(|c| tr(c.label())).collect();
            let sep = if i18n::code() == "ar" { "، " } else { ", " };
            let detail = format!("{} · {}", tr(a.hint()), places.join(sep));
            let key = a.key();
            list = list.child(
                row_shell(SharedString::from(format!("act-{}", a.id())))
                    .cursor_pointer()
                    .when(!wanted, |d| d.opacity(0.5))
                    .child(checkbox(on))
                    .child(text_col(tr(a.label()), detail))
                    .when(!a.available(), |d| d.child(badge(tr("Coming soon"), MUTED)))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        set_and_apply(&key, !on);
                        cx.notify();
                    })),
            );
        }

        let notes = div()
            .flex()
            .flex_col()
            .child(note(tr("Only your account is changed (HKEY_CURRENT_USER), no administrator rights. Each action shows only where it makes sense: PDF actions on PDF files, image actions on images, disk map on folders and drives.")))
            .child(note(tr("Turning this off removes everything Kinora added to the menu. Before deleting the Kinora folder, turn it off here (or run kinora.exe --explorer-uninstall).")))
            .child(note(tr("Before deleting the Kinora folder, also turn off the new Windows 11 menu (or run kinora.exe --explorer-modern uninstall).")));

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(SP_GAP))
            .p(px(SP_PAGE))
            .font_family(ui_font())
            .child(hrow().child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t("Explorer menu"))))
            .child(wrap(tr("Kinora actions in File Explorer's right-click menu: open PDFs, rename, send to phone, images, OCR, clean build folders, disk map, copy path."), 12.5, MUTED))
            .child(
                div()
                    .id("explorer-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(SP_GAP))
                    .child(panel_card().child(main))
                    .when(win11 || modern::status().installed(), |d| d.child(modern_card(wanted, cx)))
                    .child(where_card)
                    .child(open_with)
                    .child(section("Actions"))
                    .child(list)
                    .child(notes),
            )
    }
}

// ---- requests from the menu -----------------------------------------------------------------

/// Tool ids from the menu that are routed here (`pdf:` belongs to the PDF reader). A tool that
/// takes over one of these prefixes adds its own `handle()` arm **above** the explorer arm.
const ROUTED: [&str; 7] = ["clean-dev:", "diskmap:", "rename:", "send:", "images:", "pdfmerge:", "ocr:"];

/// Is `id` a menu request this file routes?
pub fn handles(id: &str) -> bool {
    ROUTED.iter().any(|p| id.starts_with(p))
}

/// Open what a menu request asks for (GPUI thread).
pub fn open_request(cx: &mut App, id: &str) {
    let Some((prefix, paths)) = split_tool_id(id) else {
        crate::hub::open(cx, None);
        return;
    };
    let first = paths.first().map(PathBuf::from);
    match (prefix, first) {
        ("diskmap", Some(p)) => {
            kinora_clean::diskmap::scan(p);
            crate::hub::open(cx, Some("diskmap"));
        }
        ("clean-dev", Some(p)) => {
            // The Cleaner view has no API to pick its tab: add the folder to the developer roots,
            // scan, open the Cleaner and say where to look.
            let mut roots = kinora_clean::engine::dev_roots();
            if !roots.iter().any(|r| r.as_os_str().eq_ignore_ascii_case(p.as_os_str())) {
                roots.push(p.clone());
                kinora_clean::engine::set_dev_roots(&roots);
            }
            kinora_clean::engine::scan_dev();
            crate::hub::open(cx, Some("clean"));
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string());
            services::notify_important(&tr("Clean build folders"), &trf!("Open the Developer tab to see the build folders in %ls.", name));
        }
        _ => {
            let label = Action::from_id(prefix).map(|a| tr(a.label())).unwrap_or_else(|| prefix.to_owned());
            crate::hub::open(cx, Some(INFO.id));
            services::notify_important(&tr("Coming soon"), &trf!("“%ls” is not in Kinora yet.", label));
        }
    }
}
