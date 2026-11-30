//! Checks of the browser extension in `browser-extension/` (no Node in this repo): the manifest
//! is valid JSON with exactly the expected permissions, its public key gives the fixed id the
//! host manifest allows, every file is embedded, both locales have the same messages, and the
//! audio-only URL rewrite cases hold for a Rust mirror of `lib/audio_url.js`.
#![cfg(windows)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};

fn ext_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("browser-extension")
}

fn read_json(rel: &str) -> Value {
    let text = std::fs::read_to_string(ext_dir().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"));
    serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap_or_else(|e| panic!("{rel} is not valid JSON: {e}"))
}

fn strings(v: &Value) -> BTreeSet<String> {
    v.as_array().expect("array").iter().map(|s| s.as_str().expect("string").to_owned()).collect()
}

#[test]
fn manifest_permissions() {
    let m = read_json("manifest.json");
    assert_eq!(m["manifest_version"], 3);
    assert_eq!(m["default_locale"], "en");
    // alarms + idle: the focus features count time once a minute and pause while the PC is locked
    // (no install warning).
    let want: BTreeSet<String> = ["contextMenus", "activeTab", "scripting", "nativeMessaging", "downloads", "storage", "alarms", "idle"].iter().map(|s| s.to_string()).collect();
    assert_eq!(strings(&m["permissions"]), want);
    assert!(m.get("host_permissions").is_none(), "no install-time host permissions (activeTab only)");
    // Asked in the browser only when a feature turned on in Kinora needs them.
    assert_eq!(strings(&m["optional_permissions"]), BTreeSet::from(["webRequest".to_string(), "tabs".to_string()]));
    let opt_hosts = strings(&m["optional_host_permissions"]);
    let want_hosts: BTreeSet<String> = ["youtube.com", "googlevideo.com", "instagram.com", "facebook.com", "tiktok.com", "x.com", "twitter.com", "reddit.com"].iter().map(|h| format!("*://*.{h}/*")).collect();
    assert_eq!(opt_hosts, want_hosts);
    for p in opt_hosts.iter().chain(want.iter()) {
        assert!(!p.contains("<all_urls>") && p != "*://*/*" && !p.starts_with("*://*/"), "no blanket host access: {p}");
    }
    // Every origin the extension's code asks for is in the manifest.
    let js = String::from_utf8_lossy(kinora_bridge::extension::FILES.iter().find(|(p, _)| *p == "lib/config.js").unwrap().1).into_owned();
    let mut rest = &js[..];
    while let Some(i) = rest.find("'*://") {
        let pat: String = rest[i + 1..].chars().take_while(|&c| c != '\'').collect();
        assert!(opt_hosts.contains(&pat), "{pat} is an optional host permission");
        rest = &rest[i + 1..];
    }
    assert!(m.get("content_security_policy").is_none(), "default CSP");
    assert!(m.get("externally_connectable").is_none(), "web pages cannot message the extension");
    assert!(m.get("content_scripts").is_none(), "content scripts only via activeTab / optional permissions");
    assert_eq!(m["background"]["type"], "module");
    let files: BTreeSet<&str> = kinora_bridge::extension::FILES.iter().map(|(p, _)| *p).collect();
    for f in [m["background"]["service_worker"].as_str().unwrap(), m["action"]["default_popup"].as_str().unwrap()] {
        assert!(files.contains(f), "{f} is embedded");
    }
    for (_, icon) in m["icons"].as_object().unwrap() {
        assert!(files.contains(icon.as_str().unwrap()));
    }
}

#[test]
fn key_gives_the_fixed_id() {
    let m = read_json("manifest.json");
    let der = kinora_bridge::b64::decode(m["key"].as_str().expect("key")).expect("base64 key");
    // A public key (SubjectPublicKeyInfo, rsaEncryption), never a private key.
    assert_eq!(der[0], 0x30);
    assert!(der.windows(11).any(|w| w == [0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01]), "rsaEncryption OID");
    assert!(der.len() < 600, "a 2048-bit public key, not a private key");
    let hash = Sha256::digest(&der);
    let id: String = hash[..16].iter().flat_map(|b| [b >> 4, b & 15]).map(|n| (b'a' + n) as char).collect();
    assert_eq!(id, kinora_bridge::EXTENSION_ID);
    assert_eq!(kinora_bridge::register::origin(), format!("chrome-extension://{id}/"));
    // no private key anywhere in the extension
    for (p, data) in kinora_bridge::extension::FILES {
        assert!(!String::from_utf8_lossy(data).contains("PRIVATE KEY"), "{p}");
    }
}

#[test]
fn every_file_is_embedded_and_identical() {
    let root = ext_dir();
    let mut on_disk = BTreeSet::new();
    fn walk(dir: &Path, root: &Path, out: &mut BTreeSet<String>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            let rel = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            if rel == "tests" || rel.starts_with("tests/") {
                continue; // developer self-test, not shipped
            }
            if p.is_dir() {
                walk(&p, root, out);
            } else {
                out.insert(rel);
            }
        }
    }
    walk(&root, &root, &mut on_disk);
    let embedded: BTreeSet<String> = kinora_bridge::extension::FILES.iter().map(|(p, _)| p.to_string()).collect();
    assert_eq!(on_disk, embedded, "browser-extension/ and extension::FILES must list the same files");
    for (p, data) in kinora_bridge::extension::FILES {
        assert_eq!(std::fs::read(root.join(p)).unwrap(), *data, "{p}");
    }
    // write_to produces a loadable copy
    let tmp = std::env::temp_dir().join(format!("kinora-ext-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    kinora_bridge::extension::write_to(&tmp).unwrap();
    assert!(tmp.join("_locales").join("ar").join("messages.json").is_file());
    let _ = std::fs::remove_dir_all(&tmp);
}

fn message_keys(rel: &str) -> BTreeSet<String> {
    let v = read_json(rel);
    let o = v.as_object().expect("object");
    for (k, m) in o {
        assert!(k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'), "{rel}: bad key {k}");
        assert!(m["message"].as_str().is_some_and(|s| !s.trim().is_empty()), "{rel}: {k} has no message");
    }
    o.keys().cloned().collect()
}

#[test]
fn locales_match_and_cover_the_code() {
    let en = message_keys("_locales/en/messages.json");
    let ar = message_keys("_locales/ar/messages.json");
    assert_eq!(en, ar, "Arabic and English have the same messages");
    let mut used = BTreeSet::new();
    for (p, data) in kinora_bridge::extension::FILES {
        if !(p.ends_with(".js") || p.ends_with(".html") || p.ends_with(".json")) {
            continue;
        }
        let s = String::from_utf8_lossy(data);
        for (pat, end) in [("t('", '\''), ("data-i18n=\"", '"'), ("__MSG_", '_')] {
            let mut rest = &s[..];
            while let Some(i) = rest.find(pat) {
                let before = rest[..i].chars().last();
                rest = &rest[i + pat.len()..];
                if pat == "t('" && before.is_some_and(|c| c.is_alphanumeric() || c == '.' || c == '_') {
                    continue;
                }
                let key: String = rest.chars().take_while(|&c| c != end).collect();
                if !key.is_empty() && !key.ends_with('_') {
                    used.insert(key);
                }
            }
        }
    }
    let missing: Vec<_> = used.iter().filter(|k| !en.contains(*k)).collect();
    assert!(missing.is_empty(), "messages used but not defined: {missing:?}");
    for a in ["summarize", "translate", "explain"] {
        assert!(en.contains(&format!("aiTitle_{a}")));
    }
}

// ---- Rust mirror of browser-extension/lib/audio_url.js ----------------------------------------

const STRIP: [&str; 5] = ["range", "rn", "rbuf", "ump", "srfvp"];

fn decode_part(s: &str) -> String {
    let b = s.replace('+', " ").into_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
            match hex {
                Some(v) => {
                    out.push(v);
                    i += 3;
                    continue;
                }
                None => return s.to_owned(), // decodeURIComponent throws: keep the raw text
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_owned())
}

fn audio_only_url(raw: &str) -> Option<String> {
    if raw.len() > 16384 {
        return None;
    }
    let (scheme, rest) = raw.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let host_end = rest.find(['/', '?', '#'])?;
    let (host, after) = rest.split_at(host_end);
    if host.is_empty() || !after.starts_with('/') {
        return None;
    }
    let q = after.find(['?', '#'])?;
    if after.as_bytes()[q] != b'?' {
        return None;
    }
    let (path, query) = (&after[..q], &after[q + 1..]);
    if query.contains('#') {
        return None;
    }
    let h = host.to_ascii_lowercase();
    let bare = match h.rsplit_once(':') {
        Some((b, port)) if !port.is_empty() && port.bytes().all(|c| c.is_ascii_digit()) => b,
        _ => &h,
    };
    if h.contains('@') || !(bare == "googlevideo.com" || bare.ends_with(".googlevideo.com")) || path != "/videoplayback" {
        return None;
    }
    let mut mime = String::new();
    let mut kept = Vec::new();
    for p in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = p.split_once('=').unwrap_or((p, ""));
        let key = decode_part(k);
        if key == "mime" {
            mime = decode_part(v).to_lowercase();
        }
        if STRIP.contains(&key.as_str()) {
            continue;
        }
        kept.push(p);
    }
    mime.starts_with("audio/").then(|| format!("{}://{}{}?{}", scheme.to_ascii_lowercase(), host, path, kept.join("&")))
}

#[test]
fn audio_only_url_cases() {
    let cases = read_json("tests/audio_url_cases.json");
    let cases = cases.as_array().expect("cases");
    assert!(cases.len() >= 8);
    for c in cases {
        let got = audio_only_url(c["in"].as_str().unwrap());
        assert_eq!(got.as_deref(), c["out"].as_str(), "{}", c["name"]);
    }
    // the JS keeps the same list of stripped parameters
    let js = String::from_utf8_lossy(kinora_bridge::extension::FILES.iter().find(|(p, _)| *p == "lib/audio_url.js").unwrap().1).into_owned();
    assert!(js.contains("['range', 'rn', 'rbuf', 'ump', 'srfvp']"));
}
