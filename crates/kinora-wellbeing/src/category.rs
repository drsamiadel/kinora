//! Activity categories, the default app / site table, the user's editable mapping, and the
//! best-effort "which site is this browser tab" guess from a window title.
//!
//! Classification order (first match wins):
//! 1. the user's mapping for the exact app id, the exe file name, or `site:<site>`;
//! 2. the site's default category (YouTube → Media, GitHub → Work & Dev, …);
//! 3. exes that Game Mode saw as games (learned automatically);
//! 4. the default app table (exact exe name, or a substring of a Store app id);
//! 5. browsers → Browsing; everything else → Other.

use std::collections::{HashMap, HashSet};

/// What an app (or a site) is used for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Category {
    /// Work and development (editors, terminals, office, design tools).
    Work,
    /// Chat, mail and calls.
    Communication,
    /// Games and game launchers.
    Games,
    /// Video and music.
    Media,
    /// Browsers (and sites without a better category).
    Browsing,
    /// Anything else.
    Other,
}

/// Number of categories (array sizes in reports).
pub const COUNT: usize = 6;

impl Category {
    /// Every category, in display order.
    pub const ALL: [Category; COUNT] = [Category::Work, Category::Communication, Category::Games, Category::Media, Category::Browsing, Category::Other];

    /// Index into `[_; COUNT]` arrays.
    pub fn index(self) -> usize {
        self as usize
    }

    /// English label (translate with `tr`).
    pub fn label(self) -> &'static str {
        match self {
            Category::Work => "Work & Dev",
            Category::Communication => "Communication",
            Category::Games => "Games",
            Category::Media => "Media",
            Category::Browsing => "Browsing",
            Category::Other => "Other",
        }
    }

    /// Stable key used in settings.
    pub fn key(self) -> &'static str {
        match self {
            Category::Work => "work",
            Category::Communication => "communication",
            Category::Games => "games",
            Category::Media => "media",
            Category::Browsing => "browsing",
            Category::Other => "other",
        }
    }

    /// Parse a key (or an English label), case-insensitive.
    pub fn from_key(s: &str) -> Option<Category> {
        let s = s.trim().to_ascii_lowercase();
        Category::ALL.into_iter().find(|c| c.key() == s || c.label().to_ascii_lowercase() == s || (s == "dev" && *c == Category::Work))
    }

    /// The next category (for "click to change" chips).
    pub fn next(self) -> Category {
        Category::ALL[(self.index() + 1) % COUNT]
    }
}

use Category::*;

/// Default app table: `name.exe` matches the exe file name exactly; anything else is a
/// substring of the lower-cased app id (Store apps' AUMIDs).
const DEFAULT_APPS: &[(&str, Category)] = &[
    // Games & launchers
    ("valorant.exe", Games),
    ("valorant-win64-shipping.exe", Games),
    ("riotclientservices.exe", Games),
    ("riotclientux.exe", Games),
    ("leagueclient.exe", Games),
    ("leagueclientux.exe", Games),
    ("league of legends.exe", Games),
    ("steam.exe", Games),
    ("steamwebhelper.exe", Games),
    ("epicgameslauncher.exe", Games),
    ("battle.net.exe", Games),
    ("eadesktop.exe", Games),
    ("upc.exe", Games),
    ("galaxyclient.exe", Games),
    ("cs2.exe", Games),
    ("dota2.exe", Games),
    ("r5apex.exe", Games),
    ("r5apex_dx12.exe", Games),
    ("fortniteclient-win64-shipping.exe", Games),
    ("robloxplayerbeta.exe", Games),
    ("minecraft.exe", Games),
    ("minecraftlauncher.exe", Games),
    ("overwatch.exe", Games),
    ("rocketleague.exe", Games),
    ("gta5.exe", Games),
    ("gta5_enhanced.exe", Games),
    ("eldenring.exe", Games),
    ("cod.exe", Games),
    ("rainbowsix.exe", Games),
    ("pubg.exe", Games),
    ("tslgame.exe", Games),
    ("fc25.exe", Games),
    ("fc26.exe", Games),
    ("microsoft.gamingapp", Games),
    ("microsoft.xboxapp", Games),
    ("minecraftuwp", Games),
    // Work & development
    ("code.exe", Work),
    ("code - insiders.exe", Work),
    ("cursor.exe", Work),
    ("windsurf.exe", Work),
    ("zed.exe", Work),
    ("devenv.exe", Work),
    ("idea64.exe", Work),
    ("pycharm64.exe", Work),
    ("rider64.exe", Work),
    ("clion64.exe", Work),
    ("webstorm64.exe", Work),
    ("goland64.exe", Work),
    ("rustrover64.exe", Work),
    ("phpstorm64.exe", Work),
    ("studio64.exe", Work),
    ("sublime_text.exe", Work),
    ("notepad++.exe", Work),
    ("windowsterminal.exe", Work),
    ("wt.exe", Work),
    ("cmd.exe", Work),
    ("powershell.exe", Work),
    ("pwsh.exe", Work),
    ("conhost.exe", Work),
    ("openconsole.exe", Work),
    ("mintty.exe", Work),
    ("alacritty.exe", Work),
    ("wezterm-gui.exe", Work),
    ("githubdesktop.exe", Work),
    ("postman.exe", Work),
    ("docker desktop.exe", Work),
    ("claude.exe", Work),
    ("chatgpt.exe", Work),
    ("winword.exe", Work),
    ("excel.exe", Work),
    ("powerpnt.exe", Work),
    ("onenote.exe", Work),
    ("msaccess.exe", Work),
    ("acrobat.exe", Work),
    ("acrord32.exe", Work),
    ("notion.exe", Work),
    ("obsidian.exe", Work),
    ("figma.exe", Work),
    ("photoshop.exe", Work),
    ("illustrator.exe", Work),
    ("afterfx.exe", Work),
    ("adobe premiere pro.exe", Work),
    ("resolve.exe", Work),
    ("blender.exe", Work),
    ("unity.exe", Work),
    ("unrealeditor.exe", Work),
    ("godot.exe", Work),
    ("windowsterminal", Work),
    ("microsoft.office", Work),
    ("windowsnotepad", Work),
    // Communication
    ("discord.exe", Communication),
    ("slack.exe", Communication),
    ("teams.exe", Communication),
    ("ms-teams.exe", Communication),
    ("zoom.exe", Communication),
    ("telegram.exe", Communication),
    ("signal.exe", Communication),
    ("whatsapp.exe", Communication),
    ("outlook.exe", Communication),
    ("olk.exe", Communication),
    ("thunderbird.exe", Communication),
    ("skype.exe", Communication),
    ("messenger.exe", Communication),
    ("whatsappdesktop", Communication),
    ("telegramdesktop", Communication),
    ("msteams", Communication),
    ("outlookforwindows", Communication),
    ("windowscommunicationsapps", Communication),
    // Media
    ("spotify.exe", Media),
    ("vlc.exe", Media),
    ("mpv.exe", Media),
    ("potplayermini64.exe", Media),
    ("potplayermini.exe", Media),
    ("mpc-hc64.exe", Media),
    ("mpc-be64.exe", Media),
    ("wmplayer.exe", Media),
    ("foobar2000.exe", Media),
    ("aimp.exe", Media),
    ("itunes.exe", Media),
    ("obs64.exe", Media),
    ("spotifyab.spotifymusic", Media),
    ("microsoft.zunevideo", Media),
    ("microsoft.zunemusic", Media),
    ("netflix", Media),
    ("appleinc.applemusic", Media),
    ("appleinc.appletv", Media),
    ("disney", Media),
];

/// Browser executables (lower-case file names).
const BROWSERS: &[&str] = &[
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "brave.exe",
    "opera.exe",
    "vivaldi.exe",
    "arc.exe",
    "zen.exe",
    "librewolf.exe",
    "waterfox.exe",
    "floorp.exe",
    "chromium.exe",
    "thorium.exe",
    "browser.exe",
    "iexplore.exe",
];

/// Store / AUMID ids of browsers (substrings of the lower-cased id).
const BROWSER_IDS: &[&str] = &["msedge", "microsoftedge", "chrome", "firefox", "brave", "opera", "vivaldi", "thebrowsercompany"];

/// Known sites: (lower-case needle, display name, category).
const SITES: &[(&str, &str, Category)] = &[
    ("youtube", "YouTube", Media),
    ("netflix", "Netflix", Media),
    ("twitch", "Twitch", Media),
    ("spotify", "Spotify", Media),
    ("soundcloud", "SoundCloud", Media),
    ("shahid", "Shahid", Media),
    ("anghami", "Anghami", Media),
    ("prime video", "Prime Video", Media),
    ("disney+", "Disney+", Media),
    ("crunchyroll", "Crunchyroll", Media),
    ("github", "GitHub", Work),
    ("gitlab", "GitLab", Work),
    ("stack overflow", "Stack Overflow", Work),
    ("chatgpt", "ChatGPT", Work),
    ("claude", "Claude", Work),
    ("gemini", "Gemini", Work),
    ("google docs", "Google Docs", Work),
    ("google sheets", "Google Sheets", Work),
    ("google slides", "Google Slides", Work),
    ("google drive", "Google Drive", Work),
    ("notion", "Notion", Work),
    ("figma", "Figma", Work),
    ("jira", "Jira", Work),
    ("confluence", "Confluence", Work),
    ("linear", "Linear", Work),
    ("vercel", "Vercel", Work),
    ("mdn web docs", "MDN", Work),
    ("docs.rs", "docs.rs", Work),
    ("crates.io", "crates.io", Work),
    ("localhost", "localhost", Work),
    ("gmail", "Gmail", Communication),
    ("outlook", "Outlook", Communication),
    ("whatsapp", "WhatsApp", Communication),
    ("discord", "Discord", Communication),
    ("telegram", "Telegram", Communication),
    ("messenger", "Messenger", Communication),
    ("slack", "Slack", Communication),
    ("microsoft teams", "Microsoft Teams", Communication),
    ("google meet", "Google Meet", Communication),
    ("facebook", "Facebook", Browsing),
    ("instagram", "Instagram", Browsing),
    ("reddit", "Reddit", Browsing),
    ("tiktok", "TikTok", Browsing),
    ("linkedin", "LinkedIn", Browsing),
    ("twitter", "X", Browsing),
    ("wikipedia", "Wikipedia", Browsing),
    ("amazon", "Amazon", Browsing),
    ("google search", "Google", Browsing),
];

/// Lower-case exe file name of an app id that is a path (`""` for Store app ids).
pub fn exe_name(app_id_or_exe: &str) -> String {
    if !app_id_or_exe.contains('\\') && !app_id_or_exe.to_ascii_lowercase().ends_with(".exe") {
        return String::new();
    }
    app_id_or_exe.rsplit(['\\', '/']).next().unwrap_or("").to_lowercase()
}

/// Is this app (id + exe path, either may be empty) a web browser?
pub fn is_browser(app_id: &str, exe: &str) -> bool {
    let n = if exe.is_empty() { exe_name(app_id) } else { exe_name(exe) };
    if !n.is_empty() {
        return BROWSERS.contains(&n.as_str());
    }
    let id = app_id.to_lowercase();
    BROWSER_IDS.iter().any(|b| id.contains(b))
}

/// Default category of a known site name (as returned by [`site_from_title`]).
pub fn site_category(site: &str) -> Option<Category> {
    let s = site.to_lowercase();
    SITES.iter().find(|(_, name, _)| name.to_lowercase() == s).map(|(_, _, c)| *c)
}

const SEPARATORS: [&str; 7] = [" - ", " — ", " – ", " | ", " · ", " • ", " / "];
const BROWSER_WORDS: [&str; 14] =
    ["chrome", "edge", "firefox", "brave", "opera", "vivaldi", "chromium", "zen browser", "librewolf", "waterfox", "floorp", "thorium", "yandex", "arc"];

fn split_title(title: &str) -> Vec<String> {
    let mut parts = vec![title.to_owned()];
    for sep in SEPARATORS {
        parts = parts.iter().flat_map(|p| p.split(sep).map(str::to_owned).collect::<Vec<_>>()).collect();
    }
    parts.into_iter().map(|p| p.trim().to_owned()).filter(|p| !p.is_empty()).collect()
}

fn contains_word(hay: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(i) = hay[start..].find(needle) {
        let a = start + i;
        let b = a + needle.len();
        let before = hay[..a].chars().next_back().is_none_or(|c| !c.is_alphanumeric());
        let after = hay[b..].chars().next().is_none_or(|c| !c.is_alphanumeric());
        if before && after {
            return true;
        }
        start = a + needle.len().max(1);
        if start >= hay.len() {
            break;
        }
    }
    false
}

fn looks_like_domain(s: &str) -> bool {
    let s = s.trim().trim_start_matches("www.");
    let Some((_, tld)) = s.rsplit_once('.') else { return false };
    s.len() <= 40
        && !s.contains(' ')
        && !s.contains('@')
        && tld.len() >= 2
        && tld.chars().all(|c| c.is_ascii_alphabetic())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && !s.starts_with('.')
}

/// Best-effort site name from a browser window title (`"Video - YouTube - Google Chrome"` →
/// `"YouTube"`). Only a known site name or a domain-looking segment is returned, never the page
/// title itself, so nothing personal is stored.
pub fn site_from_title(title: &str) -> Option<String> {
    // Edge: "Page and 3 more pages - Profile - Microsoft​ Edge" (with a zero-width space).
    let clean: String = title.chars().filter(|c| !matches!(c, '\u{200B}' | '\u{200E}' | '\u{200F}')).collect();
    let mut parts = split_title(&clean);
    while parts.len() > 1 && parts.last().is_some_and(|p| BROWSER_WORDS.iter().any(|w| contains_word(&p.to_lowercase(), w))) {
        parts.pop();
    }
    if parts.len() == 1 && BROWSER_WORDS.iter().any(|w| parts[0].to_lowercase() == *w || parts[0].to_lowercase().ends_with(&format!(" {w}"))) {
        return None;
    }
    for (i, p) in parts.iter().enumerate().rev() {
        let l = p.to_lowercase();
        // Inside the last segment a site name may be one word of several ("(2) WhatsApp");
        // elsewhere only a whole segment counts ("Linear algebra - Wikipedia" is not Linear).
        let last = i + 1 == parts.len();
        for (needle, name, _) in SITES {
            if l == *needle || (last && contains_word(&l, needle)) {
                return Some((*name).to_owned());
            }
        }
        if l == "x" {
            return Some("X".into());
        }
    }
    parts.iter().rev().find(|p| looks_like_domain(p)).map(|p| p.trim().trim_start_matches("www.").to_lowercase())
}

/// The user's mapping plus learned games (built from settings, see [`Mapping::parse`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mapping {
    /// Lower-case key (app id, exe file name or `site:<name>`) → category.
    pub user: HashMap<String, Category>,
    /// Lower-case exe file names Game Mode reported as games.
    pub games: HashSet<String>,
}

impl Mapping {
    /// From the settings lists: `map` entries `"key=category"`, `games` exe names.
    pub fn parse<S: AsRef<str>>(map: &[S], games: &[S]) -> Mapping {
        let mut m = Mapping::default();
        for e in map {
            if let Some((k, c)) = e.as_ref().rsplit_once('=') {
                if let (false, Some(c)) = (k.trim().is_empty(), Category::from_key(c)) {
                    m.user.insert(k.trim().to_lowercase(), c);
                }
            }
        }
        for g in games {
            let n = exe_name(g.as_ref());
            if !n.is_empty() {
                m.games.insert(n);
            }
        }
        m
    }

    /// Back to the settings list form (sorted).
    pub fn to_list(&self) -> Vec<String> {
        let mut v: Vec<String> = self.user.iter().map(|(k, c)| format!("{k}={}", c.key())).collect();
        v.sort();
        v
    }

    /// Category of an app id (`exe` = its exe path when known, may be empty), optionally for
    /// one site in a browser.
    pub fn classify(&self, app_id: &str, exe: &str, site: Option<&str>) -> Category {
        let id = app_id.to_lowercase();
        if let Some(site) = site.filter(|s| !s.is_empty()) {
            let s = site.to_lowercase();
            if let Some(c) = self.user.get(&format!("site:{s}")) {
                return *c;
            }
            if let Some(c) = site_category(&s) {
                return c;
            }
        }
        if let Some(c) = self.user.get(&id) {
            return *c;
        }
        let exe_n = if exe.is_empty() { exe_name(app_id) } else { exe_name(exe) };
        if !exe_n.is_empty() {
            if let Some(c) = self.user.get(&exe_n) {
                return *c;
            }
            if self.games.contains(&exe_n) {
                return Games;
            }
        }
        for (pat, c) in DEFAULT_APPS {
            let hit = if pat.ends_with(".exe") { exe_n == *pat } else { id.contains(pat) };
            if hit {
                return *c;
            }
        }
        if is_browser(app_id, exe) {
            return Browsing;
        }
        Other
    }

    /// Set (or with `None` remove) the user's category for a key.
    pub fn set(&mut self, key: &str, cat: Option<Category>) {
        let k = key.trim().to_lowercase();
        match cat {
            Some(c) => {
                self.user.insert(k, c);
            }
            None => {
                self.user.remove(&k);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults() {
        let m = Mapping::default();
        assert_eq!(m.classify(r"c:\riot games\valorant\live\valorant.exe", "", None), Games);
        assert_eq!(m.classify(r"c:\program files (x86)\steam\steam.exe", "", None), Games);
        assert_eq!(m.classify(r"c:\users\x\appdata\local\programs\microsoft vs code\code.exe", "", None), Work);
        assert_eq!(m.classify("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App", "", None), Work);
        assert_eq!(m.classify(r"c:\users\x\appdata\local\discord\app-1.0\discord.exe", "", None), Communication);
        assert_eq!(m.classify("5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App", "", None), Communication);
        assert_eq!(m.classify("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify", "", None), Media);
        assert_eq!(m.classify(r"c:\windows\explorer.exe", "", None), Other);
        assert_eq!(m.classify("308046B0AF4A39CB", r"C:\Program Files\Mozilla Firefox\firefox.exe", None), Browsing);
        assert_eq!(m.classify("MSEdge", "", None), Browsing);
        assert_eq!(m.classify(r"c:\program files\google\chrome\application\chrome.exe", "", Some("YouTube")), Media);
        assert_eq!(m.classify(r"c:\program files\google\chrome\application\chrome.exe", "", Some("GitHub")), Work);
        assert_eq!(m.classify(r"c:\program files\google\chrome\application\chrome.exe", "", Some("example.com")), Browsing);
    }

    #[test]
    fn user_mapping_wins_and_roundtrips() {
        let mut m = Mapping::parse(&["code.exe=games", "site:youtube=work", "bad", "x=nope"], &[r"D:\Games\Hades\Hades.exe"]);
        assert_eq!(m.user.len(), 2);
        assert_eq!(m.classify(r"c:\x\code.exe", "", None), Games);
        assert_eq!(m.classify(r"c:\x\chrome.exe", "", Some("YouTube")), Work);
        assert_eq!(m.classify(r"d:\games\hades\hades.exe", "", None), Games);
        m.set(r"C:\Apps\Tool.exe", Some(Category::Media));
        assert_eq!(m.classify(r"c:\apps\tool.exe", "", None), Media);
        m.set("code.exe", None);
        assert_eq!(m.classify(r"c:\x\code.exe", "", None), Work);
        let back = Mapping::parse(&m.to_list(), &[]);
        assert_eq!(back.user, m.user);
    }

    #[test]
    fn category_keys() {
        for c in Category::ALL {
            assert_eq!(Category::from_key(c.key()), Some(c));
            assert_eq!(Category::from_key(c.label()), Some(c));
        }
        assert_eq!(Category::from_key("Dev"), Some(Category::Work));
        assert_eq!(Category::Other.next(), Category::Work);
    }

    #[test]
    fn sites_from_titles() {
        assert_eq!(site_from_title("(3) Some video title - YouTube - Google Chrome").as_deref(), Some("YouTube"));
        assert_eq!(site_from_title("Pull requests · user/repo · GitHub — Mozilla Firefox").as_deref(), Some("GitHub"));
        assert_eq!(site_from_title("Inbox (2) - me@gmail.com - Gmail - Personal - Microsoft\u{200B} Edge").as_deref(), Some("Gmail"));
        assert_eq!(site_from_title("Home / X - Google Chrome").as_deref(), Some("X"));
        assert_eq!(site_from_title("docs.rs - Google Chrome").as_deref(), Some("docs.rs"));
        assert_eq!(site_from_title("Example Domain - example.com - Brave").as_deref(), Some("example.com"));
        assert_eq!(site_from_title("My private notes - Google Chrome"), None);
        assert_eq!(site_from_title("New Tab - Google Chrome"), None);
        assert_eq!(site_from_title("Google Chrome"), None);
        assert_eq!(site_from_title("Mozilla Firefox"), None);
        assert!(contains_word("watch on youtube now", "youtube"));
        assert!(!contains_word("youtuber", "youtube"));
    }

    #[test]
    fn browsers() {
        assert!(is_browser(r"c:\program files\google\chrome\application\chrome.exe", ""));
        assert!(is_browser("308046B0AF4A39CB", r"C:\Program Files\Mozilla Firefox\firefox.exe"));
        assert!(!is_browser(r"c:\x\code.exe", ""));
        assert_eq!(exe_name(r"C:\A\B.EXE"), "b.exe");
        assert_eq!(exe_name("Microsoft.App!x"), "");
    }
}
