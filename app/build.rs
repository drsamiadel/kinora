fn main() {
    println!("cargo:rerun-if-changed=../assets/icon.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../assets/icon.ico");
        res.set("ProductName", "Kinora");
        res.set("FileDescription", "Kinora");
        if let Err(e) = res.compile() {
            println!("cargo:warning=icon not embedded: {e}");
        }
    }
    tool_strings::generate();
}

/// The hub's deep search indexes the texts shown **inside** each tool page (section titles,
/// buttons, rows…). They are taken from the tool sources at build time: every string literal of
/// `src/tools/<tool>.rs` (and the recorder window for "Record screen") that is a translated UI
/// string (a key of `lang/ar.*.txt`), so log / error-context strings stay out. Written to
/// `$OUT_DIR/tool_strings.rs` as `TOOL_STRINGS: &[(file stem, &[texts])]`.
mod tool_strings {
    use std::collections::{BTreeSet, HashSet};
    use std::fs;
    use std::path::Path;

    /// Extra sources: (path relative to the crate, tool id).
    const EXTRA: &[(&str, &str)] = &[("src/launcher.rs", "record")];

    fn lang_keys(dir: &Path) -> HashSet<String> {
        let mut keys = HashSet::new();
        let Ok(rd) = fs::read_dir(dir) else { return keys };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !(name.starts_with("ar.") && name.ends_with(".txt")) {
                continue;
            }
            println!("cargo:rerun-if-changed={}", e.path().display());
            let Ok(text) = fs::read_to_string(e.path()) else { continue };
            for line in text.trim_start_matches('\u{feff}').lines() {
                let line = line.trim_end_matches('\r');
                if line.trim_start().starts_with('#') {
                    continue;
                }
                if let Some((k, _)) = line.split_once(" = ") {
                    keys.insert(k.replace("\\n", "\n"));
                }
            }
        }
        keys
    }

    /// String literals of a Rust source (comments, raw strings and char literals skipped).
    fn literals(src: &str) -> Vec<String> {
        let b: Vec<char> = src.chars().collect();
        let mut out = Vec::new();
        let mut i = 0;
        while i < b.len() {
            let c = b[i];
            if c == '/' && b.get(i + 1) == Some(&'/') {
                while i < b.len() && b[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            if c == '/' && b.get(i + 1) == Some(&'*') {
                i += 2;
                while i + 1 < b.len() && !(b[i] == '*' && b[i + 1] == '/') {
                    i += 1;
                }
                i += 2;
                continue;
            }
            if c == 'r' && (b.get(i + 1) == Some(&'"') || b.get(i + 1) == Some(&'#')) && (i == 0 || !(b[i - 1].is_alphanumeric() || b[i - 1] == '_')) {
                // raw string r"…" / r#"…"#
                let mut j = i + 1;
                let mut hashes = 0;
                while b.get(j) == Some(&'#') {
                    hashes += 1;
                    j += 1;
                }
                if b.get(j) == Some(&'"') {
                    j += 1;
                    'raw: while j < b.len() {
                        if b[j] == '"' && (0..hashes).all(|h| b.get(j + 1 + h) == Some(&'#')) {
                            j += 1 + hashes;
                            break 'raw;
                        }
                        j += 1;
                    }
                    i = j;
                    continue;
                }
            }
            if c == '\'' {
                // char literal ('x', '\n', '\'', '\u{..}') or a lifetime
                if b.get(i + 1) == Some(&'\\') {
                    // skip the escaped character, then up to the closing quote
                    let mut j = i + 3;
                    while j < b.len() && b[j] != '\'' {
                        j += 1;
                    }
                    i = j + 1;
                    continue;
                }
                if b.get(i + 2) == Some(&'\'') {
                    i += 3;
                    continue;
                }
                i += 1;
                continue;
            }
            if c == '"' {
                let mut s = String::new();
                let mut j = i + 1;
                while j < b.len() && b[j] != '"' {
                    if b[j] == '\\' {
                        match b.get(j + 1) {
                            Some('n') => s.push('\n'),
                            Some('t') => s.push('\t'),
                            Some('"') => s.push('"'),
                            Some('\'') => s.push('\''),
                            Some('\\') => s.push('\\'),
                            Some('u') => {
                                // \u{XXXX}
                                let mut k = j + 3;
                                let mut hex = String::new();
                                while k < b.len() && b[k] != '}' {
                                    hex.push(b[k]);
                                    k += 1;
                                }
                                if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                                    s.push(ch);
                                }
                                j = k + 1;
                                continue;
                            }
                            Some('\n') | Some('\r') => {
                                // line continuation: skip the newline and leading spaces
                                j += 2;
                                while j < b.len() && b[j].is_whitespace() {
                                    j += 1;
                                }
                                continue;
                            }
                            Some(o) => s.push(*o),
                            None => {}
                        }
                        j += 2;
                        continue;
                    }
                    s.push(b[j]);
                    j += 1;
                }
                out.push(s);
                i = j + 1;
                continue;
            }
            i += 1;
        }
        out
    }

    fn keep(s: &str) -> bool {
        let n = s.chars().count();
        (3..=140).contains(&n) && !s.contains('%') && !s.contains('\n') && s.chars().any(|c| c.is_alphabetic())
    }

    fn esc(s: &str) -> String {
        s.chars().flat_map(|c| c.escape_default()).collect()
    }

    pub fn generate() {
        let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into());
        let root = Path::new(&manifest);
        let keys = lang_keys(&root.join("../lang"));
        let tools = root.join("src/tools");
        println!("cargo:rerun-if-changed={}", tools.display());
        let mut files: Vec<(String, std::path::PathBuf)> = Vec::new();
        if let Ok(rd) = fs::read_dir(&tools) {
            for e in rd.flatten() {
                let p = e.path();
                let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                if p.extension().is_some_and(|x| x == "rs") && stem != "mod" {
                    files.push((stem, p));
                }
            }
        }
        for (rel, id) in EXTRA {
            let p = root.join(rel);
            println!("cargo:rerun-if-changed={}", p.display());
            files.push(((*id).to_owned(), p));
        }
        files.sort();
        let mut code = String::from("/// Generated by build.rs: translated texts of each tool page, by tool file stem.\npub static TOOL_STRINGS: &[(&str, &[&str])] = &[\n");
        for (stem, p) in files {
            let Ok(src) = fs::read_to_string(&p) else { continue };
            let set: BTreeSet<String> = literals(&src).into_iter().filter(|s| keep(s) && keys.contains(s)).collect();
            if set.is_empty() {
                continue;
            }
            code.push_str(&format!("    (\"{}\", &[", esc(&stem)));
            for s in set {
                code.push_str(&format!("\"{}\", ", esc(&s)));
            }
            code.push_str("]),\n");
        }
        code.push_str("];\n");
        let out = Path::new(&std::env::var("OUT_DIR").unwrap()).join("tool_strings.rs");
        if fs::read_to_string(&out).ok().as_deref() != Some(code.as_str()) {
            let _ = fs::write(out, code);
        }
    }
}
