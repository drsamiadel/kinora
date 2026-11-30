//! Shell-thread module: serves `\\.\pipe\Kinora.Bridge` while Kinora runs, keeps an existing
//! registration pointing at the current kinora.exe, and the Settings → "Browser" page — which
//! now holds every option of the extension (the popup is only a launcher): downloads,
//! screenshots, YouTube, short-video feeds, focus features and the weekly summary.
//!
//! Every `browser.*` change and every focus phase change of the notch's Pomodoro bumps the
//! config revision ([`config::bump`]), which answers the extensions' waiting `wait_config` polls.

use std::sync::Arc;

use kinora_shell_core::runtime::{self, ListenerId, Module};
use kinora_shell_core::settings::{self, button, choice, header, live_note, note, slider, text, toggle};
use kinora_shell_core::{services, tr, trf, util};

use crate::config::{self, keys};
use crate::{extension, handlers, pipe, register, usage};

/// Settings page title (also its id for `services::open_settings`).
pub const PAGE: &str = "Browser";
/// Bumped after Connect / Disconnect so the Settings window re-reads the page.
pub const KEY_CONNECTED: &str = "browser.connected";
/// Rows of the weekly summary.
const WEEK_ROWS: usize = 8;
/// An extension that reported within this many seconds counts as "seen".
const SEEN_SECS: u64 = 15 * 60;

fn connect() {
    match register::connect() {
        Ok(()) => {
            settings::set_bool(KEY_CONNECTED, true);
            services::notify(&tr("Browser"), &tr("Chrome and Edge can now talk to Kinora. Load the extension if you have not yet."));
        }
        Err(e) => {
            util::log(format!("bridge: connect failed: {e}"));
            services::notify_important(&tr("Browser"), &trf!("Could not connect Chrome / Edge: %ls", e));
        }
    }
}

fn disconnect() {
    register::disconnect();
    settings::set_bool(KEY_CONNECTED, false);
    services::notify(&tr("Browser"), &tr("Chrome and Edge are no longer connected to Kinora."));
}

fn open_extension_folder() {
    if let Err(e) = extension::open_folder() {
        services::notify_important(&tr("Browser"), &trf!("Could not prepare the extension folder: %ls", e));
    }
}

fn on(key: &str) -> impl Fn() -> bool + Send + Sync + 'static {
    let key = key.to_owned();
    move || settings::get_bool(&key, false)
}

/// Friendly name of a missing permission.
fn permission_name(p: &str) -> String {
    match p {
        "tabs" => tr("which site a tab shows"),
        "webRequest" => tr("YouTube's audio stream"),
        _ => p.trim_start_matches("*://").trim_start_matches("*.").trim_end_matches("/*").to_owned(),
    }
}

fn browser_name(b: &str) -> String {
    match b {
        "edge" => "Edge".into(),
        "chrome" => "Chrome".into(),
        "" => tr("Browser"),
        other => other.to_owned(),
    }
}

fn extension_status() -> String {
    let st = usage::states(SEEN_SECS);
    if st.is_empty() {
        return tr("The extension has not checked in yet. It does so within a minute while the browser is open.");
    }
    st.iter()
        .map(|(s, ago)| {
            let when = if *ago < 90 { tr("just now") } else { trf!("%d min ago", ago / 60) };
            trf!("%ls: extension %ls, last seen %ls.", browser_name(&s.browser), s.version, when)
        })
        .collect::<Vec<_>>()
        .join("  ")
}

fn missing_text() -> String {
    let st = usage::states(SEEN_SECS);
    let parts: Vec<String> = st
        .iter()
        .filter(|(s, _)| !s.missing.is_empty())
        .map(|(s, _)| {
            let names: Vec<String> = s.missing.iter().map(|p| permission_name(p)).collect();
            trf!("%ls needs permission in the browser for: %ls.", browser_name(&s.browser), names.join(", "))
        })
        .collect();
    if parts.is_empty() {
        return String::new();
    }
    format!("{} {}", parts.join("  "), tr("Click the Kinora button in the browser's toolbar and choose \"Allow\"."))
}

fn week_row(i: usize) -> String {
    usage::week().get(i).map(|(site, secs)| format!("{site}  —  {}", usage::fmt_secs(*secs))).unwrap_or_default()
}

fn register_page() {
    use keys::*;
    let tracking = || {
        let pause = settings::get_bool(PAUSE, false);
        let limits = settings::get_bool(LIMITS, false);
        let focus = settings::get_bool(FOCUS_POMODORO, false) || settings::get_bool(FOCUS_SCHEDULE, false);
        pause || limits || focus || settings::get_bool(GRAYSCALE, false)
    };
    let mut items = vec![
        header("Chrome and Edge"),
        note("The Kinora extension saves all images of a page, takes full-page screenshots, copies text from images, summarizes and translates with your AI provider, sends downloads to Kinora and can play YouTube as audio only. It talks only to Kinora on this PC."),
        note("Status: connected").visible_if(register::is_connected),
        note("Status: not connected").visible_if(|| !register::is_connected()),
        button("Connect Chrome / Edge", connect).hint("Lets the Kinora extension talk to Kinora, for your Windows account only. No administrator rights needed."),
        button("Disconnect", disconnect).visible_if(register::is_connected).hint("Removes Kinora from Chrome's and Edge's list of helper apps."),
        live_note("Extension status", extension_status).visible_if(register::is_connected),
        live_note("Needs permission in the browser", missing_text).visible_if(|| !missing_text().is_empty()),
        header("Install the extension"),
        button("Open the extension folder", open_extension_folder),
        note("1. In Chrome open chrome://extensions (in Edge: edge://extensions)."),
        note("2. Turn on \"Developer mode\"."),
        note("3. Click \"Load unpacked\" and choose the folder Kinora opened."),
        note("4. Pin Kinora from the puzzle-piece menu, then click \"Connect Chrome / Edge\" above if you have not yet."),
        note("Kinora never installs the extension by itself; you can remove it any time from the browser's extensions page."),
        // ---- what the popup used to hold
        header("Downloads and screenshots"),
        toggle(TO_KINORA, "Send downloads to Kinora", false).hint("Kinora downloads the link without your browser cookies: files that need you to be signed in stay in the browser if Kinora cannot get them."),
        slider(TO_KINORA_MIN_MB, "Only files larger than", 0.0, 500.0, 1.0, 2.0).unit("MB").visible_if(on(TO_KINORA)),
        toggle(SHOT_EDITOR, "Open screenshots in Kinora's editor", false),
        header("YouTube"),
        toggle(AUDIO_ONLY, "Audio only on YouTube", false).hint("Plays only the sound to save data; the video's picture is shown instead. Ads and live streams may still load video. Reload the page after turning it off."),
        toggle(YT_SHORTS, "Hide Shorts", false).hint("Removes the Shorts shelf and tab; a Shorts link opens as a normal video."),
        toggle(YT_RECS, "Hide recommendations", false).hint("Hides the home feed, the \"Up next\" sidebar and the end-screen videos. Search and subscriptions stay."),
        toggle(YT_AUTOPLAY, "Turn autoplay off", false),
        toggle(YT_COMMENTS, "Hide comments", false),
        header("Short videos and feeds"),
        note("Hides endless feeds on the sites themselves; messages and notifications stay. Sites change their pages often, so a part may show again until Kinora is updated."),
        toggle(IG_REELS, "Instagram: hide Reels and Explore", false),
        toggle(IG_FEED, "Instagram: hide the home feed", false),
        toggle(FB_REELS, "Facebook: hide Reels and Watch", false),
        toggle(FB_FEED, "Facebook: hide the home feed", false),
        toggle(TIKTOK, "Block TikTok", false).hint("To allow TikTok for a while each day instead, turn this off and give it a daily time limit below."),
        toggle(X_FOLLOWING, "X (Twitter): show Following instead of \"For you\"", false),
        toggle(HIDE_COUNTS, "Hide like and view counts (YouTube, Instagram)", false),
        header("Focus"),
        note("These work on your distracting sites. They are enforced by the extension; nothing about your browsing leaves this PC."),
        text(SITES, "Distracting sites", config::DEFAULT_SITES).hint("Separate the sites with commas, for example: youtube.com, reddit.com"),
        toggle(PAUSE, "Mindful pause", false).hint("Opening a distracting site first shows a short breathing pause with \"Continue\" and \"Close tab\"."),
        slider(PAUSE_SECONDS, "Pause length", 3.0, 30.0, 1.0, 5.0).unit("seconds").visible_if(on(PAUSE)),
        toggle(SCROLL_BRAKE, "Infinite scroll brake", false).hint("After a long scroll in a feed, asks gently whether you want to keep going."),
        slider(SCROLL_SCREENS, "Ask after", 5.0, 100.0, 1.0, 20.0).unit("screens").visible_if(on(SCROLL_BRAKE)),
        toggle(GRAYSCALE, "Grayscale on distracting sites", false).hint("Works on YouTube, Instagram, Facebook, TikTok, X and Reddit."),
        toggle(LIMITS, "Daily time limits", false).hint("The extension counts the time you spend on these sites, shows the minutes left on its button and covers the site when the time is up (once a day you can add 5 minutes)."),
        text(LIMIT_LIST, "Minutes per day for each site", config::DEFAULT_LIMITS).hint("For example: youtube.com=60, tiktok.com=15").visible_if(on(LIMITS)),
        toggle(FOCUS_POMODORO, "Block distracting sites during Pomodoro focus", false).hint("While a Pomodoro focus round runs in the notch, distracting sites show the time left instead."),
        toggle(FOCUS_SCHEDULE, "Block distracting sites on a schedule", false),
        text(FOCUS_HOURS, "Focus hours", config::DEFAULT_HOURS).hint("For example: 09:00-12:00, 14:00-17:00").visible_if(on(FOCUS_SCHEDULE)),
        choice(FOCUS_DAYS, "Days", &config::DAY_CHOICES, 0).visible_if(on(FOCUS_SCHEDULE)),
        header("This week"),
        note("Time on your distracting sites in the last 7 days, counted by the extension in each browser."),
        live_note("No time counted yet.", || tr("No time counted yet.")).visible_if(|| usage::week().is_empty()),
    ];
    for i in 0..WEEK_ROWS {
        items.push(live_note("Site time", move || week_row(i)).visible_if(move || usage::week().len() > i));
    }
    items.push(note("Counting starts when a focus feature is on (pause, limits, focus blocking or grayscale).").visible_if(move || !tracking()));
    settings::page(PAGE, "\u{E774}", 63, items);
}

/// The module.
#[derive(Default)]
pub struct BridgeModule {
    server: Option<pipe::Server>,
    focus_listener: Option<ListenerId>,
}

impl Module for BridgeModule {
    fn id(&self) -> &'static str {
        "browser"
    }
    fn order(&self) -> i32 {
        176
    }
    fn start(&mut self) {
        register_page();
        // The notch timer tells when a Pomodoro focus phase runs (payload: end, unix ms).
        self.focus_listener = Some(runtime::on(config::FOCUS_EVENT, |p| config::set_focus(config::focus_payload(p))));
        self.server = pipe::Server::start(pipe::PIPE_NAME, true, Arc::new(handlers::handle));
        // Off the shell thread: file work only.
        let _ = std::thread::Builder::new().name("kinora-bridge-upkeep".into()).spawn(|| {
            register::maintain();
            extension::refresh_existing();
            handlers::sweep_outbox();
        });
    }
    fn stop(&mut self) {
        // The registration stays: it is the user's choice and starts Kinora when needed.
        if let Some(id) = self.focus_listener.take() {
            runtime::off(id);
        }
        if let Some(s) = self.server.take() {
            s.stop();
        }
    }
    fn on_setting(&mut self, key: &str) {
        if key.starts_with("browser.") || key == settings::ALL {
            config::bump();
        }
    }
}
