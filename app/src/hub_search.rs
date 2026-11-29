//! Global search of the hub ("deep search"): tools (incl. the recorder and the audio studio),
//! Settings pages and every settings item (label, hint, choices), the texts **inside** each tool
//! page (section titles, buttons, rows — collected from the tool sources at build time, see
//! `build.rs`), and the user's own content: notes (title + text), notch tasks, text-expander
//! snippets and clipboard history. Every text is matched in English and in the current language;
//! matching ignores case, Arabic tashkeel / tatweel and hamza / alef / yeh / teh-marbuta variants
//! ([`fold`]). The hub draws the results grouped by [`Kind`] with the matches highlighted; this
//! module finds and ranks them.
//!
//! Speed: the static part (tools, settings, tool texts) is built once per language and cached;
//! the user's content is loaded on a background thread when a search starts ([`load_user`]) and
//! kept until the next search session.

use kinora_shell_core::settings::{self, Kind as ItemKind};
use kinora_shell_core::{i18n, tr};
use std::cell::RefCell;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

mod generated {
    include!(concat!(env!("OUT_DIR"), "/tool_strings.rs"));
}

/// Result groups, in display order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Tool,
    Setting,
    Section,
    Note,
    Task,
    Snippet,
    Clip,
}

impl Kind {
    /// English group title.
    pub fn title(self) -> &'static str {
        match self {
            Kind::Tool => "Tools",
            Kind::Setting => "Settings",
            Kind::Section => "Inside tools",
            Kind::Note => "Notes",
            Kind::Task => "Tasks",
            Kind::Snippet => "Text expander",
            Kind::Clip => "Clipboard",
        }
    }

    fn limit(self) -> usize {
        match self {
            Kind::Tool => 12,
            Kind::Setting | Kind::Section => 15,
            _ => 8,
        }
    }
}

/// What a result opens.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// A hub page (tool id, `hub::RECORD`, `hub::AUDIO_STUDIO`).
    Tool(&'static str),
    /// A Settings page (English title).
    Page(String),
    /// A settings item: English page title + item id ([`item_id`]).
    Setting { page: String, item: String },
    /// A text inside a tool page (English): open the tool, scroll to it and highlight it.
    Section { tool: &'static str, text: String },
    /// A note file: open it in Notes with the match selected.
    Note { path: PathBuf },
    /// A text-expander snippet (its abbreviation).
    Snippet(String),
    /// Clipboard history, filtered by the query.
    Clip,
}

/// One result. Texts are logical (translated), put in visual order when drawn; `*_hl` are the
/// byte ranges of the matched words.
#[derive(Clone, Debug)]
pub struct Hit {
    pub kind: Kind,
    pub title: String,
    pub title_hl: Vec<Range<usize>>,
    /// "Group" for tools, "Settings › Page", the tool's name, an excerpt of a note…
    pub crumb: String,
    pub crumb_hl: Vec<Range<usize>>,
    /// SVG icon name.
    pub icon: &'static str,
    pub target: Target,
    score: i32,
}

/// Stable id of a settings item inside its page (its key, or its English label for buttons).
pub fn item_id(item: &settings::Item) -> String {
    crate::settings_ui::item_id(item)
}

// ------------------------------------------------------------------------------------------------
// Folding (case, Arabic variants) with a map back to the original text
// ------------------------------------------------------------------------------------------------

/// Dropped when matching: Arabic tashkeel, Quranic marks, tatweel, the combining dot of `İ`.
fn ignorable(c: char) -> bool {
    matches!(c as u32, 0x0610..=0x061A | 0x064B..=0x065F | 0x0670 | 0x0640 | 0x06D6..=0x06ED | 0x0307)
}

fn fold_char(c: char, out: &mut String) {
    let m = match c {
        'أ' | 'إ' | 'آ' | 'ٱ' => 'ا',
        'ى' | 'ئ' => 'ي',
        'ة' => 'ه',
        'ؤ' => 'و',
        '\u{0660}'..='\u{0669}' => char::from(b'0' + (c as u32 - 0x0660) as u8),
        '\u{06F0}'..='\u{06F9}' => char::from(b'0' + (c as u32 - 0x06F0) as u8),
        c => {
            for l in c.to_lowercase() {
                if !ignorable(l) {
                    out.push(l);
                }
            }
            return;
        }
    };
    out.push(m);
}

/// Text folded for matching: lower case, Arabic letter variants unified, marks dropped.
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if !ignorable(c) {
            fold_char(c, &mut out);
        }
    }
    out
}

/// [`fold`] plus, for every byte of the result, the byte range of `s` it comes from.
fn fold_map(s: &str) -> (String, Vec<Range<usize>>) {
    let mut out = String::with_capacity(s.len());
    let mut map = Vec::with_capacity(s.len());
    for (i, c) in s.char_indices() {
        if ignorable(c) {
            // Marks belong to the previous letter: extend its range.
            if let Some(last) = map.last_mut() {
                let r: &mut Range<usize> = last;
                if r.end == i {
                    let end = i + c.len_utf8();
                    let start = r.start;
                    for m in map.iter_mut().rev() {
                        if m.start != start {
                            break;
                        }
                        m.end = end;
                    }
                }
            }
            continue;
        }
        let a = out.len();
        fold_char(c, &mut out);
        for _ in a..out.len() {
            map.push(i..i + c.len_utf8());
        }
    }
    (out, map)
}

/// Byte ranges of `s` where any of the (folded) `words` occur, merged.
pub fn match_ranges(s: &str, words: &[String]) -> Vec<Range<usize>> {
    if s.is_empty() || words.is_empty() {
        return vec![];
    }
    let (f, map) = fold_map(s);
    let mut out: Vec<Range<usize>> = vec![];
    for w in words {
        if w.is_empty() {
            continue;
        }
        let mut from = 0;
        while let Some(p) = f[from..].find(w.as_str()) {
            let a = from + p;
            let b = a + w.len();
            if let (Some(ra), Some(rb)) = (map.get(a), map.get(b - 1)) {
                out.push(ra.start..rb.end);
            }
            from = b;
            if out.len() > 64 {
                break;
            }
        }
    }
    out.sort_by_key(|r| r.start);
    let mut merged: Vec<Range<usize>> = vec![];
    for r in out {
        match merged.last_mut() {
            Some(m) if r.start <= m.end => m.end = m.end.max(r.end),
            _ => merged.push(r),
        }
    }
    merged
}

/// Byte range of the first place in `text` where the query (its first word) matches.
pub fn first_match(text: &str, query: &str) -> Option<Range<usize>> {
    let words = query_words(query);
    let w = words.first()?;
    match_ranges(text, std::slice::from_ref(w)).into_iter().next()
}

/// Folded words of a query.
pub fn query_words(query: &str) -> Vec<String> {
    fold(query.trim()).split_whitespace().map(str::to_owned).collect()
}

// ------------------------------------------------------------------------------------------------
// Static index: tools, settings, texts inside tools (cached per language)
// ------------------------------------------------------------------------------------------------

struct Entry {
    kind: Kind,
    /// Translated title (shown).
    title: String,
    /// Folded English and translated titles.
    title_f: [String; 2],
    /// Folded haystack: every text of the entry, English and translated.
    hay: String,
    crumb: String,
    icon: &'static str,
    target: Target,
    bonus: i32,
}

fn hay<'a>(texts: impl IntoIterator<Item = &'a str>) -> String {
    let mut s = String::new();
    for t in texts {
        if t.is_empty() {
            continue;
        }
        s.push_str(&fold(t));
        s.push('\n');
        let x = tr(t);
        if x != t {
            s.push_str(&fold(&x));
            s.push('\n');
        }
    }
    s
}

/// Hub entry: `(group title, id, English title, icon)`.
pub type ToolEntry = (&'static str, &'static str, &'static str, &'static str);

fn build_static(tools: &[ToolEntry]) -> Vec<Entry> {
    let mut out = Vec::new();
    for &(group, id, title, icon) in tools {
        out.push(Entry {
            kind: Kind::Tool,
            title: tr(title),
            title_f: [fold(title), fold(&tr(title))],
            hay: hay([title, group, id]),
            crumb: tr(group),
            icon,
            target: Target::Tool(id),
            bonus: 10,
        });
    }
    let settings_t = tr("Settings");
    for p in settings::pages() {
        let page_t = tr(&p.title);
        out.push(Entry {
            kind: Kind::Setting,
            title: page_t.clone(),
            title_f: [fold(&p.title), fold(&page_t)],
            hay: hay([p.title.as_str(), "Settings"]),
            crumb: settings_t.clone(),
            icon: "gear",
            target: Target::Page(p.title.clone()),
            bonus: 5,
        });
        for item in &p.items {
            if item.label.is_empty() || (item.kind == ItemKind::Label && !item.header) {
                continue;
            }
            let mut texts: Vec<&str> = vec![item.label.as_str(), item.hint.as_str(), p.title.as_str()];
            texts.extend(item.choices.iter().map(String::as_str));
            let label_t = tr(&item.label);
            out.push(Entry {
                kind: Kind::Setting,
                title_f: [fold(&item.label), fold(&label_t)],
                title: label_t,
                hay: hay(texts),
                crumb: format!("{settings_t} › {page_t}"),
                icon: "sliders",
                target: if item.header { Target::Page(p.title.clone()) } else { Target::Setting { page: p.title.clone(), item: item_id(item) } },
                bonus: 0,
            });
        }
    }
    // Texts inside tool pages (file stem = tool id with '_' for '-').
    for &(stem, texts) in generated::TOOL_STRINGS {
        let Some(&(_, id, title, icon)) = tools.iter().find(|t| t.1.replace('-', "_") == stem) else { continue };
        let tool_t = tr(title);
        for &text in texts {
            if text == title {
                continue;
            }
            let t = tr(text);
            out.push(Entry {
                kind: Kind::Section,
                title_f: [fold(text), fold(&t)],
                title: t,
                hay: hay([text]),
                crumb: tool_t.clone(),
                icon,
                target: Target::Section { tool: id, text: text.to_owned() },
                bonus: -5,
            });
        }
    }
    out
}

thread_local! {
    /// (language, settings fingerprint, tool count) → index.
    static STATIC: RefCell<Option<((String, usize, usize), Rc<Vec<Entry>>)>> = const { RefCell::new(None) };
}

fn static_index(tools: &[ToolEntry]) -> Rc<Vec<Entry>> {
    let pages = settings::pages();
    let fp = pages.iter().map(|p| p.items.len() + 1).sum::<usize>();
    let key = (i18n::code().to_owned(), fp, tools.len());
    STATIC.with(|s| {
        if let Some((k, v)) = s.borrow().as_ref() {
            if *k == key {
                return v.clone();
            }
        }
        let v = Rc::new(build_static(tools));
        *s.borrow_mut() = Some((key, v.clone()));
        v
    })
}

// ------------------------------------------------------------------------------------------------
// The user's content (loaded off the UI thread)
// ------------------------------------------------------------------------------------------------

/// One note / task / snippet / clipboard text.
#[derive(Clone, Debug)]
pub struct UserItem {
    kind: Kind,
    title: String,
    /// The searchable body (note text, snippet expansion, …), may be empty.
    body: String,
    /// Folded `title + "\n" + body`.
    hay: String,
    /// Shown under the title when the match is not in it (else: `crumb`).
    crumb: String,
    target: Target,
    /// Newer / pinned first among equal scores.
    rank: i64,
}

/// Snapshot of the user's content.
#[derive(Clone, Default)]
pub struct UserIndex {
    items: Arc<Vec<UserItem>>,
}

fn user_item(kind: Kind, title: String, body: String, crumb: String, target: Target, rank: i64) -> UserItem {
    let hay = fold(&format!("{title}\n{body}"));
    UserItem { kind, title, body, hay, crumb, target, rank }
}

/// Read notes, tasks, snippets and clipboard texts (blocking: call on a background thread).
pub fn load_user() -> UserIndex {
    let mut items = Vec::new();
    let notes_t = tr("Notes");
    for n in kinora_notes::list() {
        let rank = n.modified + if n.pinned { 1 << 40 } else { 0 };
        items.push(user_item(Kind::Note, n.title.clone(), n.text.clone(), notes_t.clone(), Target::Note { path: n.path.clone() }, rank));
    }
    let tasks_path = kinora_shell_core::util::data_dir().join("tasks.json");
    if let Some(s) = kinora_shell_core::util::read_text(&tasks_path) {
        let (tasks_t, done_t) = (tr("Tasks"), tr("Done"));
        for t in kinora_notch::logic::tasks_from_json(&s) {
            let crumb = if t.done { format!("{tasks_t} · {done_t}") } else { tasks_t.clone() };
            let target = Target::Setting { page: "Notch".into(), item: "notch.tasks".into() };
            items.push(user_item(Kind::Task, t.text.clone(), String::new(), crumb, target, if t.done { 0 } else { 1 }));
        }
    }
    #[cfg(windows)]
    let snip_t = tr("Text expander");
    #[cfg(windows)]
    for s in kinora_snippets::store::list().iter() {
        let first = s.text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
        let crumb = format!("{snip_t} · {}", short(first, 60));
        items.push(user_item(Kind::Snippet, s.trigger.clone(), s.text.clone(), crumb, Target::Snippet(s.trigger.clone()), 0));
    }
    #[cfg(windows)]
    let clip_t = tr("Clipboard");
    #[cfg(windows)]
    for it in kinora_productivity::clipboard::items().iter().filter(|i| i.image.is_empty() && !i.text.trim().is_empty()).take(300) {
        let text = it.text.trim();
        let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
        let crumb = format!("{clip_t} · {}", kinora_productivity::clipboard::when(it.time));
        items.push(user_item(Kind::Clip, short(line, 90), text.to_owned(), crumb, Target::Clip, it.time + if it.pinned { 1 << 40 } else { 0 }));
    }
    UserIndex { items: Arc::new(items) }
}

fn short(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_owned()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

/// One line of `body` around its first match (for a hit whose title does not match).
fn excerpt(body: &str, words: &[String]) -> Option<(String, Vec<Range<usize>>)> {
    let r = match_ranges(body, words).into_iter().next()?;
    let mut a = body[..r.start].rfind('\n').map(|p| p + 1).unwrap_or(0);
    let e = body[r.end..].find('\n').map(|p| r.end + p).unwrap_or(body.len());
    // At most ~40 characters before the match.
    let before = body[a..r.start].chars().count();
    if before > 40 {
        a = body[..r.start].char_indices().rev().nth(39).map(|(i, _)| i).unwrap_or(a);
    }
    let mut end = e;
    if body[r.start..e].chars().count() > 90 {
        end = body[r.start..].char_indices().nth(90).map(|(i, _)| r.start + i).unwrap_or(e);
    }
    let prefix = if a > 0 && !body[..a].ends_with('\n') { "…" } else { "" };
    let line = format!("{prefix}{}{}", &body[a..end], if end < e { "…" } else { "" });
    let hl = match_ranges(&line, words);
    Some((line, hl))
}

// ------------------------------------------------------------------------------------------------
// Search
// ------------------------------------------------------------------------------------------------

/// Rank: a title starting with the query beats containing it, which beats having every word,
/// which beats a match only in hints / choices / page names. `None`: some word is missing.
fn score(q: &str, words: &[String], titles: &[&str], hay: &str) -> Option<i32> {
    if !words.iter().all(|w| hay.contains(w.as_str())) {
        return None;
    }
    Some(if titles.iter().any(|t| t.starts_with(q)) {
        100
    } else if titles.iter().any(|t| t.contains(q)) {
        70
    } else if words.iter().all(|w| titles.iter().any(|t| t.contains(w.as_str()))) {
        50
    } else {
        20
    })
}

/// Search everything. `tools`: the hub's entries; `user`: the last [`load_user`] snapshot.
/// Results come grouped by kind (display order), best first inside a group.
pub fn search(query: &str, tools: &[ToolEntry], user: &UserIndex) -> Vec<Hit> {
    let q = fold(query.trim());
    if q.is_empty() {
        return vec![];
    }
    let words = query_words(query);
    let mut out = Vec::new();
    for e in static_index(tools).iter() {
        let titles = [e.title_f[0].as_str(), e.title_f[1].as_str()];
        if let Some(s) = score(&q, &words, &titles, &e.hay) {
            out.push(Hit {
                kind: e.kind,
                title_hl: match_ranges(&e.title, &words),
                title: e.title.clone(),
                crumb_hl: vec![],
                crumb: e.crumb.clone(),
                icon: e.icon,
                target: e.target.clone(),
                score: s + e.bonus,
            });
        }
    }
    let mut user_hits: Vec<(Hit, i64)> = vec![];
    for u in user.items.iter() {
        let title_f = fold(&u.title);
        let Some(s) = score(&q, &words, &[title_f.as_str()], &u.hay) else { continue };
        let title_hl = match_ranges(&u.title, &words);
        let (crumb, crumb_hl) = if title_hl.is_empty() || s <= 20 {
            excerpt(&u.body, &words).unwrap_or((u.crumb.clone(), vec![]))
        } else {
            (u.crumb.clone(), vec![])
        };
        let icon = match u.kind {
            Kind::Note => "note",
            Kind::Task => "check",
            Kind::Snippet => "keyboard",
            _ => "copy",
        };
        user_hits.push((Hit { kind: u.kind, title: u.title.clone(), title_hl, crumb, crumb_hl, icon, target: u.target.clone(), score: s }, u.rank));
    }
    user_hits.sort_by(|a, b| b.0.score.cmp(&a.0.score).then(b.1.cmp(&a.1)));
    out.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase())));
    out.extend(user_hits.into_iter().map(|(h, _)| h));
    // The same text can be registered twice (a header and a page, one text in two places of a
    // tool): keep the first.
    let mut seen = std::collections::HashSet::new();
    out.retain(|h| seen.insert((h.kind, h.title.clone(), h.crumb.clone())));
    // Group by kind (stable: best first inside a group), each group capped.
    out.sort_by_key(|h| h.kind);
    let mut count = std::collections::HashMap::new();
    out.retain(|h| {
        let n = count.entry(h.kind).or_insert(0usize);
        *n += 1;
        *n <= h.kind.limit()
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_tools_and_needs_all_words() {
        let tools = [("Productivity", "clipboard", "Clipboard", "copy"), ("Productivity", "search", "Quick search", "search")];
        let none = UserIndex::default();
        let r = search("clip", &tools, &none);
        assert_eq!(r.first().map(|h| h.target.clone()), Some(Target::Tool("clipboard")));
        assert!(search("quick zzz", &tools, &none).iter().all(|h| h.target != Target::Tool("search")));
        assert!(search("  ", &tools, &none).is_empty());
    }

    #[test]
    fn folding_matches_arabic_variants_and_maps_back() {
        assert_eq!(fold("أَحْمَد"), "احمد");
        assert_eq!(fold("مدرسة"), "مدرسه");
        assert_eq!(fold("Kinora İ"), "kinora i");
        assert_eq!(fold("٢٠٢٦"), "2026");
        // The highlight covers the original letters, tashkeel included.
        let s = "قال أَحْمَدُ";
        let r = match_ranges(s, &query_words("احمد"));
        assert_eq!(r.len(), 1);
        assert_eq!(&s[r[0].clone()], "أَحْمَدُ");
        let r = match_ranges("Snap layouts and snap", &query_words("snap"));
        assert_eq!(r, vec![0..4, 17..21]);
        assert_eq!(first_match("one Two three", "two"), Some(4..7));
    }

    #[test]
    fn user_items_and_excerpts() {
        let mut idx = UserIndex::default();
        idx.items = Arc::new(vec![
            user_item(Kind::Note, "Shopping".into(), "milk\nbuy fresh bread today\neggs".into(), "Notes".into(), Target::Note { path: "a.md".into() }, 1),
            user_item(Kind::Task, "Call Sam".into(), String::new(), "Tasks".into(), Target::Clip, 1),
        ]);
        let r = search("bread", &[], &idx);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].kind, Kind::Note);
        assert_eq!(r[0].crumb, "buy fresh bread today");
        assert_eq!(&r[0].crumb[r[0].crumb_hl[0].clone()], "bread");
        let r = search("sam", &[], &idx);
        assert_eq!(r[0].kind, Kind::Task);
        assert_eq!(&r[0].title[r[0].title_hl[0].clone()], "Sam");
    }
}
