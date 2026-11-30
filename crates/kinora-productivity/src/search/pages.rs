//! Windows Settings pages that quick search can open, with search keywords.

/// One Settings page: English name (translated with `tr`), URI to open, extra keywords.
pub struct SettingPage {
    /// English name, also the lang-file key.
    pub name: &'static str,
    /// `ms-settings:` URI (or another shell target).
    pub uri: &'static str,
    /// Space-separated English keywords.
    pub keys: &'static str,
}

const fn p(name: &'static str, uri: &'static str, keys: &'static str) -> SettingPage {
    SettingPage { name, uri, keys }
}

/// The pages, in no particular order.
pub const PAGES: &[SettingPage] = &[
    p("Display", "ms-settings:display", "screen monitor brightness resolution scale hdr"),
    p("Night light", "ms-settings:nightlight", "blue light warm"),
    p("Sound", "ms-settings:sound", "audio volume speaker microphone output input"),
    p("Notifications", "ms-settings:notifications", "alerts banners"),
    p("Do not disturb", "ms-settings:quiethours", "focus quiet"),
    p("Power & battery", "ms-settings:powersleep", "sleep battery energy power plan"),
    p("Storage", "ms-settings:storagesense", "disk space cleanup drive"),
    p("Multitasking", "ms-settings:multitasking", "snap alt tab virtual desktops"),
    p("Clipboard", "ms-settings:clipboard", "copy paste history"),
    p("About", "ms-settings:about", "pc name specs version system info rename"),
    p("Bluetooth & devices", "ms-settings:bluetooth", "bluetooth pair headphones devices"),
    p("Printers & scanners", "ms-settings:printers", "printer scanner print"),
    p("Mouse", "ms-settings:mousetouchpad", "cursor pointer scroll"),
    p("Touchpad", "ms-settings:devices-touchpad", "gestures trackpad"),
    p("Network & internet", "ms-settings:network", "internet connection ethernet"),
    p("Wi-Fi", "ms-settings:network-wifi", "wifi wireless wlan"),
    p("VPN", "ms-settings:network-vpn", "vpn"),
    p("Airplane mode", "ms-settings:network-airplanemode", "flight mode"),
    p("Mobile hotspot", "ms-settings:network-mobilehotspot", "hotspot tethering share"),
    p("Proxy", "ms-settings:network-proxy", "proxy"),
    p("Personalization", "ms-settings:personalization", "customize look"),
    p("Background", "ms-settings:personalization-background", "wallpaper desktop picture"),
    p("Colors", "ms-settings:colors", "accent dark mode light mode theme colour"),
    p("Themes", "ms-settings:themes", "theme cursor icons"),
    p("Lock screen", "ms-settings:lockscreen", "lock"),
    p("Taskbar", "ms-settings:taskbar", "tray"),
    p("Start menu", "ms-settings:personalization-start", "start"),
    p("Fonts", "ms-settings:fonts", "font typeface"),
    p("Installed apps", "ms-settings:appsfeatures", "uninstall programs apps features"),
    p("Default apps", "ms-settings:defaultapps", "open with browser default"),
    p("Startup apps", "ms-settings:startupapps", "autostart boot startup"),
    p("Your info", "ms-settings:yourinfo", "account profile picture"),
    p("Sign-in options", "ms-settings:signinoptions", "password pin windows hello fingerprint"),
    p("Date & time", "ms-settings:dateandtime", "clock time zone"),
    p("Language & region", "ms-settings:regionlanguage", "language keyboard locale region"),
    p("Typing", "ms-settings:typing", "keyboard autocorrect spelling"),
    p("Game Bar", "ms-settings:gaming-gamebar", "xbox capture"),
    p("Game Mode", "ms-settings:gaming-gamemode", "gaming performance"),
    p("Accessibility", "ms-settings:easeofaccess", "ease of access narrator magnifier"),
    p("Privacy & security", "ms-settings:privacy", "privacy permissions"),
    p("Camera permissions", "ms-settings:privacy-webcam", "webcam camera"),
    p("Microphone permissions", "ms-settings:privacy-microphone", "mic microphone"),
    p("Location", "ms-settings:privacy-location", "gps location"),
    p("Windows Update", "ms-settings:windowsupdate", "update upgrade patch"),
    p("Windows Security", "windowsdefender:", "antivirus defender firewall virus"),
    p("Recovery", "ms-settings:recovery", "reset restore reinstall"),
    p("Activation", "ms-settings:activation", "product key license"),
    p("For developers", "ms-settings:developers", "developer mode"),
    p("Optional features", "ms-settings:optionalfeatures", "features add"),
    p("Remote Desktop", "ms-settings:remotedesktop", "rdp remote"),
    p("Graphics", "ms-settings:display-advancedgraphics", "gpu graphics performance"),
    p("Control Panel", "control", "control panel classic"),
];

/// Score of a page for a query (`translated` = the page name in the UI language): best of the
/// name matches and keyword matches (≥ 60, weighted 0.85). `< 30` means "don't show".
pub fn page_score(q: &str, page: &SettingPage, translated: &str) -> f64 {
    use super::fuzzy::score;
    let mut s = score(q, translated).max(score(q, page.name));
    for k in page.keys.split(' ') {
        let m = score(q, k);
        if m >= 60.0 {
            s = s.max(m * 0.85);
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn best(q: &str) -> &'static str {
        PAGES.iter().max_by(|a, b| page_score(q, a, a.name).total_cmp(&page_score(q, b, b.name))).unwrap().uri
    }

    #[test]
    fn finds_by_name_and_keyword() {
        assert_eq!(PAGES.len(), 52);
        assert_eq!(best("wallpaper"), "ms-settings:personalization-background");
        assert_eq!(best("bluetooth"), "ms-settings:bluetooth");
        assert_eq!(best("uninstall"), "ms-settings:appsfeatures");
        assert_eq!(best("night"), "ms-settings:nightlight");
        let display = PAGES.iter().find(|p| p.name == "Display").unwrap();
        assert!(page_score("الشاشة", display, "الشاشة") >= 100.0);
    }
}
