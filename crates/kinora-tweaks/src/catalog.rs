//! The curated Windows 11 (24H2 / 25H2) tweak catalogue.
//!
//! Every tweak is a set of registry values ([`Op`]) with the value it writes ([`Op::on`]) and the
//! Windows default ([`Op::off`], written only when undoing a tweak that Kinora did not apply and
//! therefore has no journal entry for). Undo normally restores the exact previous values from the
//! journal ([`crate::journal`]).
//!
//! Only documented / well-known values are listed; anything uncertain was left out (see the crate
//! docs). Policy values (`…\Policies\…`) and `HKLM` need administrator rights and go through the
//! elevated helper.

use crate::reg::Raw;

/// Category (sidebar chips in the Tweaks view).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Category {
    /// Privacy & telemetry.
    Privacy,
    /// Ads & suggestions.
    Ads,
    /// Copilot, Recall, Click to Do, web search.
    Ai,
    /// Background activity.
    Background,
    /// File Explorer.
    Explorer,
    /// Gaming.
    Gaming,
}

impl Category {
    /// Every category, in display order.
    pub const ALL: [Category; 6] = [Category::Privacy, Category::Ads, Category::Ai, Category::Background, Category::Explorer, Category::Gaming];
    /// English title (translate with `tr`).
    pub fn title(self) -> &'static str {
        match self {
            Category::Privacy => "Privacy",
            Category::Ads => "Ads & suggestions",
            Category::Ai => "AI",
            Category::Background => "Background",
            Category::Explorer => "File Explorer",
            Category::Gaming => "Gaming",
        }
    }
}

/// How careful the user should be.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Risk {
    /// Cosmetic / privacy only; nothing stops working.
    Low,
    /// A Windows feature stops working until undone.
    Medium,
}

impl Risk {
    /// English label.
    pub fn label(self) -> &'static str {
        match self {
            Risk::Low => "Low risk",
            Risk::Medium => "Medium risk",
        }
    }
}

/// Registry hive of an [`Op`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hive {
    /// The current user.
    Cu,
    /// The machine (administrator).
    Lm,
}

/// A registry value as written by a tweak.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Val {
    /// `REG_DWORD`.
    Dword(u32),
    /// `REG_SZ`.
    Str(&'static str),
    /// The value does not exist (deleted).
    Absent,
}

impl Val {
    /// As a raw value (`None` = delete).
    pub fn raw(self) -> Option<Raw> {
        match self {
            Val::Dword(v) => Some(Raw::dword(v)),
            Val::Str(s) => Some(Raw::sz(s)),
            Val::Absent => None,
        }
    }
    /// Does a current value (None = missing) equal this one?
    pub fn matches(self, cur: Option<&Raw>) -> bool {
        match (self.raw(), cur) {
            (None, None) => true,
            (Some(a), Some(b)) => a.same(b),
            _ => false,
        }
    }
    /// Preview text.
    pub fn display(self) -> String {
        match self.raw() {
            Some(r) => r.display(),
            None => "(deleted)".into(),
        }
    }
}

/// One registry value of a tweak.
#[derive(Clone, Copy, Debug)]
pub struct Op {
    /// Hive.
    pub hive: Hive,
    /// Key path below the hive (64-bit view).
    pub path: &'static str,
    /// Value name ("" = the key's default value).
    pub name: &'static str,
    /// Value when the tweak is applied.
    pub on: Val,
    /// Windows default (used to undo a tweak that has no journal entry).
    pub off: Val,
    /// A missing value already behaves like [`Op::on`].
    pub missing_is_on: bool,
}

impl Op {
    /// Needs administrator rights (machine hive or a user policy key, which users cannot write).
    pub fn admin(&self) -> bool {
        self.hive == Hive::Lm || self.path.to_ascii_lowercase().starts_with("software\\policies\\")
    }
    /// Is the op in effect given the current value?
    pub fn is_on(&self, cur: Option<&Raw>) -> bool {
        self.on.matches(cur) || (cur.is_none() && self.missing_is_on)
    }
    /// `HKCU\…` / `HKLM\…` for previews.
    pub fn location(&self) -> String {
        let h = if self.hive == Hive::Lm { "HKLM" } else { "HKCU" };
        let n = if self.name.is_empty() { "(Default)" } else { self.name };
        format!("{h}\\{}\\{n}", self.path)
    }
}

/// Something done after the registry values change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Nothing (the value is read live, at the next sign-in or by new windows).
    None,
    /// Apply the mouse values now (`SPI_SETMOUSE`).
    Mouse,
}

/// A tweak of the catalogue.
#[derive(Clone, Copy, Debug)]
pub struct Tweak {
    /// Stable id (journal key, helper argument).
    pub id: &'static str,
    /// Category.
    pub category: Category,
    /// English title.
    pub title: &'static str,
    /// Plain-language English description (what changes, what stops working).
    pub desc: &'static str,
    /// Risk.
    pub risk: Risk,
    /// Part of the "Recommended" preset.
    pub recommended: bool,
    /// Registry values (empty for information-only entries).
    pub ops: &'static [Op],
    /// Extra step after a change.
    pub effect: Effect,
    /// File Explorer must restart before the change shows.
    pub restart_explorer: bool,
    /// Information only (no apply / undo).
    pub info_only: bool,
}

impl Tweak {
    /// Any op needs administrator rights.
    pub fn admin(&self) -> bool {
        self.ops.iter().any(Op::admin)
    }
}

const ADV: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced";
const CDM: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\ContentDeliveryManager";
const SEARCH: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Search";
const WINAI: &str = "SOFTWARE\\Policies\\Microsoft\\Windows\\WindowsAI";

const fn cu(path: &'static str, name: &'static str, on: Val, off: Val) -> Op {
    Op { hive: Hive::Cu, path, name, on, off, missing_is_on: false }
}
const fn lm(path: &'static str, name: &'static str, on: Val, off: Val) -> Op {
    Op { hive: Hive::Lm, path, name, on, off, missing_is_on: false }
}
const fn tw(id: &'static str, category: Category, title: &'static str, desc: &'static str, risk: Risk, recommended: bool, ops: &'static [Op]) -> Tweak {
    Tweak { id, category, title, desc, risk, recommended, ops, effect: Effect::None, restart_explorer: false, info_only: false }
}
const fn explorer(mut t: Tweak) -> Tweak {
    t.restart_explorer = true;
    t
}

use Category::*;
use Val::{Absent, Dword as D, Str as S};

/// The catalogue.
pub static TWEAKS: &[Tweak] = &[
    // ---- Privacy ------------------------------------------------------------------------------------
    tw(
        "privacy.advertising-id",
        Privacy,
        "Advertising ID",
        "Turns off the advertising ID that apps use to show you personalised ads.",
        Risk::Low,
        true,
        &[cu("Software\\Microsoft\\Windows\\CurrentVersion\\AdvertisingInfo", "Enabled", D(0), D(1))],
    ),
    tw(
        "privacy.tailored",
        Privacy,
        "Tailored experiences",
        "Microsoft stops using your diagnostic data for personalised tips, ads and recommendations.",
        Risk::Low,
        true,
        &[cu("Software\\Microsoft\\Windows\\CurrentVersion\\Privacy", "TailoredExperiencesWithDiagnosticDataEnabled", D(0), D(1))],
    ),
    tw(
        "privacy.diagnostic-required",
        Privacy,
        "Diagnostic data: required only",
        "Windows sends only the required diagnostic data, never the optional data. The Settings page then says some settings are managed by your organisation.",
        Risk::Low,
        true,
        &[lm("SOFTWARE\\Policies\\Microsoft\\Windows\\DataCollection", "AllowTelemetry", D(1), Absent)],
    ),
    tw(
        "privacy.activity-history",
        Privacy,
        "Activity history",
        "Windows stops collecting and uploading the list of apps, files and sites you used.",
        Risk::Low,
        true,
        &[
            lm("SOFTWARE\\Policies\\Microsoft\\Windows\\System", "PublishUserActivities", D(0), Absent),
            lm("SOFTWARE\\Policies\\Microsoft\\Windows\\System", "UploadUserActivities", D(0), Absent),
        ],
    ),
    tw(
        "privacy.feedback",
        Privacy,
        "Feedback requests",
        "Windows never asks for your feedback (Feedback frequency: Never).",
        Risk::Low,
        true,
        &[
            cu("Software\\Microsoft\\Siuf\\Rules", "NumberOfSIUFInPeriod", D(0), Absent),
            cu("Software\\Microsoft\\Siuf\\Rules", "PeriodInNanoSeconds", Absent, Absent),
        ],
    ),
    tw(
        "privacy.online-speech",
        Privacy,
        "Online speech recognition",
        "Your voice is no longer sent to Microsoft's online speech service. Voice typing (Win+H) and some voice features stop working until you undo this.",
        Risk::Medium,
        false,
        &[cu("Software\\Microsoft\\Speech_OneCore\\Settings\\OnlineSpeechPrivacy", "HasAccepted", D(0), Absent)],
    ),
    tw(
        "privacy.typing-insights",
        Privacy,
        "Typing insights",
        "Windows stops collecting statistics about your typing (Settings › Time & language › Typing).",
        Risk::Low,
        true,
        &[cu("Software\\Microsoft\\Input\\Settings", "InsightsEnabled", D(0), Absent)],
    ),
    // ---- Ads & suggestions --------------------------------------------------------------------------
    tw(
        "ads.start-recommendations",
        Ads,
        "Tips and new apps in Start",
        "Start stops recommending tips, shortcuts and new apps in its Recommended section.",
        Risk::Low,
        true,
        &[cu(ADV, "Start_IrisRecommendations", D(0), Absent)],
    ),
    tw(
        "ads.promoted-apps",
        Ads,
        "Promoted apps",
        "Windows stops silently installing suggested apps and showing app suggestions in Start.",
        Risk::Low,
        true,
        &[
            cu(CDM, "SilentInstalledAppsEnabled", D(0), D(1)),
            cu(CDM, "SubscribedContent-338388Enabled", D(0), D(1)),
            cu(CDM, "SystemPaneSuggestionsEnabled", D(0), D(1)),
        ],
    ),
    tw(
        "ads.lock-screen",
        Ads,
        "Lock screen tips",
        "No more fun facts, tips and tricks on the lock screen.",
        Risk::Low,
        true,
        &[cu(CDM, "RotatingLockScreenOverlayEnabled", D(0), D(1)), cu(CDM, "SubscribedContent-338387Enabled", D(0), D(1))],
    ),
    tw(
        "ads.settings",
        Ads,
        "Suggestions in Settings",
        "The Settings app stops showing suggested content.",
        Risk::Low,
        true,
        &[
            cu(CDM, "SubscribedContent-338393Enabled", D(0), D(1)),
            cu(CDM, "SubscribedContent-353694Enabled", D(0), D(1)),
            cu(CDM, "SubscribedContent-353696Enabled", D(0), D(1)),
        ],
    ),
    explorer(tw(
        "ads.explorer-sync",
        Ads,
        "Ads in File Explorer",
        "File Explorer stops showing notifications from sync providers (such as OneDrive offers).",
        Risk::Low,
        true,
        &[cu(ADV, "ShowSyncProviderNotifications", D(0), Absent)],
    )),
    tw(
        "ads.get-more",
        Ads,
        "\"Get even more out of Windows\"",
        "Windows stops suggesting ways to finish setting up your device after updates.",
        Risk::Low,
        true,
        &[cu("Software\\Microsoft\\Windows\\CurrentVersion\\UserProfileEngagement", "ScoobeSystemSettingEnabled", D(0), Absent)],
    ),
    tw(
        "ads.tips",
        Ads,
        "Tips notifications",
        "No more tips and suggestions notifications, and no welcome experience after updates.",
        Risk::Low,
        true,
        &[cu(CDM, "SubscribedContent-338389Enabled", D(0), D(1)), cu(CDM, "SubscribedContent-310093Enabled", D(0), D(1))],
    ),
    tw(
        "ads.account-notifications",
        Ads,
        "Account notifications in Start",
        "Start stops showing Microsoft account reminders and offers.",
        Risk::Low,
        true,
        &[cu(ADV, "Start_AccountNotifications", D(0), Absent)],
    ),
    tw(
        "ads.search-highlights",
        Ads,
        "Search highlights",
        "Search stops showing trending content and illustrations of the day.",
        Risk::Low,
        true,
        &[cu("Software\\Microsoft\\Windows\\CurrentVersion\\SearchSettings", "IsDynamicSearchBoxEnabled", D(0), Absent)],
    ),
    // ---- AI ------------------------------------------------------------------------------------------
    explorer(tw(
        "ai.copilot",
        Ai,
        "Copilot",
        "Hides the Copilot taskbar button and turns off Windows Copilot by policy. The Copilot app itself can be removed in the Uninstaller.",
        Risk::Low,
        true,
        &[
            lm("SOFTWARE\\Policies\\Microsoft\\Windows\\WindowsCopilot", "TurnOffWindowsCopilot", D(1), Absent),
            cu(ADV, "ShowCopilotButton", D(0), Absent),
        ],
    )),
    tw(
        "ai.recall",
        Ai,
        "Recall snapshots",
        "Recall never saves snapshots of your screen (only on Copilot+ PCs; harmless elsewhere).",
        Risk::Low,
        true,
        &[lm(WINAI, "DisableAIDataAnalysis", D(1), Absent)],
    ),
    tw(
        "ai.click-to-do",
        Ai,
        "Click to Do",
        "Turns off Click to Do, which analyses what is on your screen (Copilot+ PCs).",
        Risk::Low,
        true,
        &[lm(WINAI, "DisableClickToDo", D(1), Absent)],
    ),
    explorer(tw(
        "ai.web-search",
        Ai,
        "Bing web results in Start search",
        "Start search shows only results from your PC, without Bing. Also turns off search suggestions in the File Explorer search box.",
        Risk::Low,
        true,
        &[
            cu("Software\\Policies\\Microsoft\\Windows\\Explorer", "DisableSearchBoxSuggestions", D(1), Absent),
            cu(SEARCH, "BingSearchEnabled", D(0), Absent),
        ],
    )),
    // ---- Background ---------------------------------------------------------------------------------
    tw(
        "background.apps",
        Background,
        "Background apps",
        "Store apps stop running in the background. Apps like Phone Link, Mail or Weather only update and notify while open.",
        Risk::Medium,
        false,
        &[
            cu("Software\\Microsoft\\Windows\\CurrentVersion\\BackgroundAccessApplications", "GlobalUserDisabled", D(1), Absent),
            cu(SEARCH, "BackgroundAppGlobalToggle", D(0), Absent),
        ],
    ),
    tw(
        "background.edge",
        Background,
        "Edge startup boost and background mode",
        "Microsoft Edge no longer preloads at sign-in or keeps running after you close it. Edge then says it is managed by your organisation.",
        Risk::Low,
        true,
        &[
            lm("SOFTWARE\\Policies\\Microsoft\\Edge", "StartupBoostEnabled", D(0), Absent),
            lm("SOFTWARE\\Policies\\Microsoft\\Edge", "BackgroundModeEnabled", D(0), Absent),
        ],
    ),
    tw(
        "background.game-dvr",
        Background,
        "Game Bar background recording",
        "Xbox Game Bar stops recording games in the background (Win+Alt+R stops working). Game Mode keeps working.",
        Risk::Low,
        false,
        &[
            cu("Software\\Microsoft\\Windows\\CurrentVersion\\GameDVR", "AppCaptureEnabled", D(0), Absent),
            cu("System\\GameConfigStore", "GameDVR_Enabled", D(0), D(1)),
        ],
    ),
    // ---- File Explorer ------------------------------------------------------------------------------
    explorer(tw(
        "explorer.extensions",
        Explorer,
        "Show file extensions",
        "File names show their extension (.exe, .pdf…), which helps spot disguised files.",
        Risk::Low,
        true,
        &[cu(ADV, "HideFileExt", D(0), D(1))],
    )),
    explorer(tw(
        "explorer.hidden-files",
        Explorer,
        "Show hidden files",
        "File Explorer shows hidden files and folders.",
        Risk::Low,
        false,
        &[cu(ADV, "Hidden", D(1), D(2))],
    )),
    explorer(tw(
        "explorer.classic-menu",
        Explorer,
        "Classic right-click menu",
        "Right-click shows the full Windows 10 style menu straight away, without \"Show more options\".",
        Risk::Low,
        false,
        &[cu("Software\\Classes\\CLSID\\{86ca1aa0-34aa-4e8b-a509-50c905bae2a2}\\InprocServer32", "", S(""), Absent)],
    )),
    tw(
        "explorer.this-pc",
        Explorer,
        "Open File Explorer to This PC",
        "New File Explorer windows open on This PC (your drives) instead of Home.",
        Risk::Low,
        false,
        &[cu(ADV, "LaunchTo", D(1), Absent)],
    ),
    explorer(tw(
        "explorer.recent-files",
        Explorer,
        "Recent files in Home",
        "File Explorer's Home stops listing the files you opened recently.",
        Risk::Low,
        false,
        &[cu("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer", "ShowRecent", D(0), Absent)],
    )),
    // ---- Gaming -------------------------------------------------------------------------------------
    Tweak {
        id: "gaming.gpu-scheduling",
        category: Gaming,
        title: "Hardware-accelerated GPU scheduling",
        desc: "Shown for information: change it in Settings › Display › Graphics (needs a restart). It helps some games and hurts others.",
        risk: Risk::Low,
        recommended: false,
        ops: &[],
        effect: Effect::None,
        restart_explorer: false,
        info_only: true,
    },
    tw(
        "gaming.game-mode",
        Gaming,
        "Game Mode",
        "Keeps Windows Game Mode on: Windows Update and background work wait while you play.",
        Risk::Low,
        true,
        &[Op { hive: Hive::Cu, path: "Software\\Microsoft\\GameBar", name: "AutoGameModeEnabled", on: D(1), off: Absent, missing_is_on: true }],
    ),
    Tweak {
        id: "gaming.mouse-acceleration",
        category: Gaming,
        title: "Turn off mouse acceleration",
        desc: "Turns off \"Enhance pointer precision\" so the pointer moves the same distance however fast you move the mouse. Preferred by many players of shooters.",
        risk: Risk::Low,
        recommended: false,
        ops: &[
            cu("Control Panel\\Mouse", "MouseSpeed", S("0"), S("1")),
            cu("Control Panel\\Mouse", "MouseThreshold1", S("0"), S("6")),
            cu("Control Panel\\Mouse", "MouseThreshold2", S("0"), S("10")),
        ],
        effect: Effect::Mouse,
        restart_explorer: false,
        info_only: false,
    },
];

/// A tweak by id.
pub fn tweak(id: &str) -> Option<&'static Tweak> {
    TWEAKS.iter().find(|t| t.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn catalogue_is_sane() {
        let mut ids = HashSet::new();
        for t in TWEAKS {
            assert!(ids.insert(t.id), "duplicate id {}", t.id);
            assert!(t.id.chars().all(|c| c.is_ascii_lowercase() || c == '.' || c == '-'), "id {}", t.id);
            assert_eq!(t.info_only, t.ops.is_empty(), "{}", t.id);
            for o in t.ops {
                assert!(!o.path.starts_with('\\') && !o.path.ends_with('\\'), "{}", o.path);
                // nothing ever touches drivers, services or the system hive
                let p = o.path.to_ascii_lowercase();
                assert!(o.hive == Hive::Cu || p.starts_with("software\\policies\\"), "{}: HKLM only through policies", t.id);
                assert!(!p.contains("services\\") && !p.contains("system32"), "{}", t.id);
            }
        }
        assert!(TWEAKS.iter().filter(|t| t.recommended).all(|t| t.risk == Risk::Low && !t.info_only));
        for c in Category::ALL {
            assert!(TWEAKS.iter().any(|t| t.category == c));
        }
    }

    #[test]
    fn admin_detection() {
        assert!(tweak("ai.web-search").unwrap().admin()); // HKCU policy key
        assert!(tweak("ai.recall").unwrap().admin());
        assert!(!tweak("explorer.extensions").unwrap().admin());
        assert!(!tweak("gaming.game-mode").unwrap().admin());
    }
}
