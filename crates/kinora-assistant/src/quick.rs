//! Quick commands: short, unambiguous requests ("scroll down", "مرر لتحت", "تايمر ٥ دقايق") run
//! straight through a Kinora tool, with no AI round trip (pure, unit-tested).
//!
//! Only a whole request matches (after polite words and Kinora's name are dropped): "scroll down
//! and open the first result" goes to the AI as usual. Arabic is normalised first (hamza forms,
//! taa marbuta, alef maqsura, diacritics, Arabic-Indic digits), so Egyptian and Modern Standard
//! spellings both match.

use serde_json::{json, Value};

/// A request Kinora can do at once.
#[derive(Clone, Debug, PartialEq)]
pub struct Quick {
    /// The `kinora-agent` tool.
    pub tool: &'static str,
    pub args: Value,
}

fn keys(k: &str) -> Quick {
    Quick { tool: "act", args: json!({"steps": [{"keys": k}], "look_after": false}) }
}

fn scroll(lines: i32) -> Quick {
    Quick { tool: "act", args: json!({"steps": [{"scroll": lines}], "look_after": false}) }
}

fn tool(name: &'static str, args: Value) -> Quick {
    Quick { tool: name, args }
}

/// Normalise for matching: lower case, Arabic letter forms unified, diacritics, tatweel and
/// punctuation dropped, Arabic-Indic digits to ASCII, single spaces.
pub fn normalise(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars().flat_map(char::to_lowercase) {
        let c = match c {
            'أ' | 'إ' | 'آ' | 'ٱ' => 'ا',
            'ة' => 'ه',
            'ى' => 'ي',
            'ؤ' => 'و',
            'ئ' => 'ي',
            '\u{0660}'..='\u{0669}' => char::from(b'0' + (c as u32 - 0x0660) as u8),
            '\u{06F0}'..='\u{06F9}' => char::from(b'0' + (c as u32 - 0x06F0) as u8),
            // Diacritics and tatweel.
            '\u{064B}'..='\u{0652}' | '\u{0670}' | 'ـ' => continue,
            c if c.is_alphanumeric() => c,
            _ => ' ',
        };
        out.push(c);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Words that only make a request polite or address Kinora.
const FILLER: &[&str] = &[
    "please", "pls", "kinora", "hey", "hi", "now", "for me", "can you", "could you", "would you", "لو سمحت", "من فضلك", "بعد اذنك", "يا كينورا",
    "كينورا", "ممكن", "عايزك", "عاوزك", "اريدك", "اريد", "عايز", "عاوز", "يا", "بسرعه", "دلوقتي", "الان", "لي", "ليا",
];

fn strip_filler(t: &str) -> String {
    let mut s = format!(" {t} ");
    // Longest first, so "يا كينورا" goes before "يا".
    let mut list: Vec<&str> = FILLER.to_vec();
    list.sort_by_key(|f| std::cmp::Reverse(f.len()));
    for f in list {
        let pat = format!(" {f} ");
        while s.contains(&pat) {
            s = s.replace(&pat, " ");
        }
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Fixed phrases (already normalised) → what they do.
fn phrase(t: &str) -> Option<Quick> {
    const DOWN: &[&str] = &["scroll down", "scroll", "page down", "go down", "مرر لاسفل", "مرر للاسفل", "مرر لتحت", "انزل", "انزل لتحت", "نزل", "نزل لتحت", "اسكرول لتحت", "اسكرول داون", "سكرول لتحت"];
    const UP: &[&str] = &["scroll up", "page up", "go up", "مرر لاعلي", "مرر للاعلي", "مرر لفوق", "اطلع", "اطلع لفوق", "طلع لفوق", "اسكرول لفوق", "اسكرول اب", "سكرول لفوق"];
    const BACK: &[&str] = &["go back", "back", "ارجع", "ارجع ورا", "رجوع", "الصفحه اللي فاتت", "الصفحه السابقه"];
    const FORWARD: &[&str] = &["go forward", "forward", "قدام", "روح قدام", "الصفحه التاليه"];
    const REFRESH: &[&str] = &["refresh", "reload", "refresh the page", "reload the page", "حدث", "حدث الصفحه", "اعمل ريفريش", "ريفريش", "اعاده تحميل"];
    const NEW_TAB: &[&str] = &["new tab", "open a new tab", "open new tab", "تاب جديد", "افتح تاب جديد", "علامه تبويب جديده", "افتح علامه تبويب جديده"];
    const CLOSE_TAB: &[&str] = &["close tab", "close the tab", "close this tab", "اقفل التاب", "اقفل التاب ده", "اغلق التبويب", "اغلق علامه التبويب", "قفل التاب"];
    const COPY: &[&str] = &["copy", "copy that", "copy it", "انسخ", "انسخ ده", "نسخ"];
    const PASTE: &[&str] = &["paste", "paste it", "الصق", "لزق", "الزق", "لصق"];
    const UNDO: &[&str] = &["undo", "undo that", "تراجع", "رجع اللي عملته", "الغي اخر حاجه"];
    const SELECT_ALL: &[&str] = &["select all", "حدد الكل", "علم علي الكل", "اختار الكل"];
    const PAUSE: &[&str] = &["pause", "pause the music", "pause music", "stop the music", "stop music", "وقف الموسيقي", "وقف الاغنيه", "اوقف الموسيقي", "اوقف", "وقف", "استوب", "بوز"];
    const STOPWATCH: &[&str] = &["start the stopwatch", "start stopwatch", "stopwatch", "ساعه ايقاف", "شغل ساعه الايقاف", "شغل الستوب ووتش", "ستوب ووتش"];
    const SHOT: &[&str] = &["screenshot", "take a screenshot", "take screenshot", "سكرين شوت", "خد سكرين شوت", "اعمل سكرين شوت", "صور الشاشه", "لقطه شاشه", "خذ لقطه شاشه"];
    const MUTE: &[&str] = &["mute the mic", "mute mic", "mute the microphone", "mute microphone", "اكتم المايك", "اقفل المايك", "اكتم الميكروفون", "اغلق الميكروفون"];
    const UNMUTE: &[&str] = &["unmute the mic", "unmute mic", "unmute the microphone", "unmute microphone", "افتح المايك", "شغل المايك", "الغي كتم المايك", "افتح الميكروفون"];
    const QURAN: &[&str] = &["play quran", "play the quran", "play the koran", "شغل القران", "شغل قران", "افتح القران", "شغل القران الكريم"];
    const STOP_REC: &[&str] = &["stop recording", "stop the recording", "وقف التسجيل", "اوقف التسجيل", "وقف تسجيل الشاشه"];
    const START_REC: &[&str] = &["record the screen", "start recording", "record my screen", "سجل الشاشه", "ابدا التسجيل", "ابدا تسجيل الشاشه", "سجل الشاشه بتاعتي"];
    let is = |list: &[&str]| list.contains(&t);
    Some(if is(DOWN) {
        scroll(5)
    } else if is(UP) {
        scroll(-5)
    } else if is(BACK) {
        keys("alt+left")
    } else if is(FORWARD) {
        keys("alt+right")
    } else if is(REFRESH) {
        keys("f5")
    } else if is(NEW_TAB) {
        keys("ctrl+t")
    } else if is(CLOSE_TAB) {
        keys("ctrl+w")
    } else if is(COPY) {
        keys("ctrl+c")
    } else if is(PASTE) {
        keys("ctrl+v")
    } else if is(UNDO) {
        keys("ctrl+z")
    } else if is(SELECT_ALL) {
        keys("ctrl+a")
    } else if is(PAUSE) {
        tool("pause_media", json!({}))
    } else if is(STOPWATCH) {
        tool("start_stopwatch", json!({}))
    } else if is(SHOT) {
        tool("take_screenshot", json!({"mode": "area"}))
    } else if is(MUTE) {
        tool("mute_mic", json!({"on": true}))
    } else if is(UNMUTE) {
        tool("mute_mic", json!({"on": false}))
    } else if is(QURAN) {
        tool("play_quran", json!({}))
    } else if is(START_REC) {
        tool("record_screen", json!({"action": "start"}))
    } else if is(STOP_REC) {
        tool("record_screen", json!({"action": "stop"}))
    } else {
        return None;
    })
}

/// A number of minutes said in words or digits ("5", "خمس", "five", "ربع ساعه", "دقيقتين").
fn minutes(words: &str) -> Option<u64> {
    let w = words.trim();
    let fixed = match w {
        "دقيقه" | "دقيقه واحده" | "a minute" | "one minute" | "1 minute" => Some(1),
        "دقيقتين" | "two minutes" => Some(2),
        "ربع ساعه" | "quarter of an hour" | "a quarter of an hour" | "quarter hour" => Some(15),
        "نص ساعه" | "نصف ساعه" | "half an hour" | "half hour" => Some(30),
        "ساعه" | "an hour" | "one hour" | "1 hour" => Some(60),
        "ساعتين" | "two hours" | "2 hours" => Some(120),
        _ => None,
    };
    if fixed.is_some() {
        return fixed;
    }
    let mut parts = w.split(' ');
    let n = parts.next()?;
    let unit = parts.collect::<Vec<_>>().join(" ");
    let mult = match unit.as_str() {
        "" | "min" | "mins" | "minute" | "minutes" | "دقيقه" | "دقايق" | "دقائق" | "دقيقة" => 1,
        "hour" | "hours" | "ساعه" | "ساعات" => 60,
        _ => return None,
    };
    let n = n.parse::<u64>().ok().or_else(|| number_word(n))?;
    Some(n * mult)
}

fn number_word(w: &str) -> Option<u64> {
    const EN: &[&str] = &["one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten"];
    const AR: &[&str] = &["واحد", "اتنين", "تلاته", "اربعه", "خمسه", "سته", "سبعه", "تمانيه", "تسعه", "عشره"];
    const AR2: &[&str] = &["واحده", "اثنين", "ثلاث", "اربع", "خمس", "ست", "سبع", "ثماني", "تسع", "عشر"];
    const AR3: &[&str] = &["", "اثنان", "ثلاثه", "", "", "", "", "ثمانيه", "", ""];
    for list in [EN, AR, AR2, AR3] {
        if let Some(i) = list.iter().position(|x| !x.is_empty() && *x == w) {
            return Some(i as u64 + 1);
        }
    }
    match w {
        "fifteen" | "خمستاشر" | "خمسطاشر" | "خمسه عشر" => Some(15),
        "twenty" | "عشرين" | "عشرون" => Some(20),
        "thirty" | "تلاتين" | "ثلاثين" | "ثلاثون" => Some(30),
        "forty five" | "خمسه واربعين" => Some(45),
        "sixty" | "ستين" => Some(60),
        _ => None,
    }
}

/// "timer 5 minutes", "set a timer for ten minutes", "تايمر ٥ دقايق", "اعمل منبه بعد ربع ساعه".
fn timer(t: &str) -> Option<Quick> {
    const HEADS: &[&str] = &[
        "set a timer for", "set timer for", "start a timer for", "start a", "set a", "timer for", "timer", "a timer for", "اعمل تايمر", "شغل تايمر", "ظبط تايمر",
        "اضبط مؤقت", "اضبط موقت", "مؤقت", "موقت", "تايمر", "عداد",
    ];
    for h in HEADS {
        if let Some(rest) = t.strip_prefix(h) {
            let rest = rest.trim().trim_start_matches("for ").trim_start_matches("علي ").trim_start_matches("ل").trim();
            // "start a 5 minute timer" / "set a 10 minute timer"
            let rest = rest.strip_suffix(" timer").unwrap_or(rest).trim();
            if let Some(m) = minutes(rest).filter(|m| (1..=600).contains(m)) {
                return Some(tool("start_timer", json!({"minutes": m})));
            }
        }
    }
    None
}

/// The quick command a whole request asks for, if any.
pub fn parse(text: &str) -> Option<Quick> {
    let n = normalise(text);
    if n.is_empty() || n.chars().count() > 60 {
        return None;
    }
    let t = strip_filler(&n);
    if t.is_empty() {
        return None;
    }
    phrase(&t).or_else(|| timer(&t))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_of(t: &str) -> Option<&'static str> {
        parse(t).map(|q| q.tool)
    }

    #[test]
    fn normalises_arabic() {
        assert_eq!(normalise("مَرِّر لأسفل."), "مرر لاسفل");
        assert_eq!(normalise("تايمر ٥ دقايق!"), "تايمر 5 دقايق");
        assert_eq!(normalise("  Scroll   DOWN, please "), "scroll down please");
        assert_eq!(normalise("ساعة إيقاف"), "ساعه ايقاف");
    }

    #[test]
    fn scroll_and_keys() {
        for t in ["Scroll down.", "scroll down please", "Kinora, scroll down", "مرر لأسفل", "مرر لتحت", "نزل لتحت لو سمحت", "يا كينورا انزل"] {
            assert_eq!(parse(t), Some(scroll(5)), "{t}");
        }
        assert_eq!(parse("اطلع لفوق"), Some(scroll(-5)));
        assert_eq!(parse("Go back"), Some(keys("alt+left")));
        assert_eq!(parse("ارجع"), Some(keys("alt+left")));
        assert_eq!(parse("حدّث الصفحة"), Some(keys("f5")));
        assert_eq!(parse("افتح تاب جديد"), Some(keys("ctrl+t")));
        assert_eq!(parse("close this tab"), Some(keys("ctrl+w")));
        assert_eq!(parse("انسخ"), Some(keys("ctrl+c")));
    }

    #[test]
    fn tools() {
        assert_eq!(tool_of("pause the music"), Some("pause_media"));
        assert_eq!(tool_of("وقف الموسيقى"), Some("pause_media"));
        assert_eq!(tool_of("خد سكرين شوت"), Some("take_screenshot"));
        assert_eq!(parse("اكتم المايك"), Some(tool("mute_mic", json!({"on": true}))));
        assert_eq!(parse("Unmute the mic"), Some(tool("mute_mic", json!({"on": false}))));
        assert_eq!(tool_of("شغل القرآن"), Some("play_quran"));
        assert_eq!(tool_of("سجل الشاشة"), Some("record_screen"));
    }

    #[test]
    fn timers() {
        let m = |t: &str| parse(t).filter(|q| q.tool == "start_timer").map(|q| q.args["minutes"].as_u64().unwrap());
        assert_eq!(m("timer 5 minutes"), Some(5));
        assert_eq!(m("Set a timer for ten minutes."), Some(10));
        assert_eq!(m("start a 25 minute timer"), Some(25));
        assert_eq!(m("تايمر ٥ دقايق"), Some(5));
        assert_eq!(m("اعمل تايمر خمس دقايق"), Some(5));
        assert_eq!(m("مؤقت ربع ساعة"), Some(15));
        assert_eq!(m("تايمر دقيقتين"), Some(2));
        assert_eq!(m("timer 2 hours"), Some(120));
        assert_eq!(m("timer"), None);
        assert_eq!(m("timer 999 hours"), None);
    }

    #[test]
    fn longer_requests_go_to_the_ai() {
        for t in [
            "scroll down and open the first result",
            "مرر لتحت وافتح أول نتيجة",
            "copy the second paragraph",
            "what time is it",
            "stop",
            "",
            "pause the video at 3 minutes and then scroll down to the comments section please",
        ] {
            assert_eq!(parse(t), None, "{t}");
        }
    }
}
