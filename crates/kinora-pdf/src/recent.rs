//! Recently opened documents (`data_dir()\pdf\recent.json`) with the last page and zoom, so a
//! document reopens where the user left it.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const MAX: usize = 40;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Recent {
    pub path: String,
    pub name: String,
    #[serde(default)]
    pub pages: u32,
    /// 0-based page shown last.
    #[serde(default)]
    pub page: u32,
    /// Fraction of the way down that page.
    #[serde(default)]
    pub offset: f32,
    #[serde(default)]
    pub zoom: f32,
    #[serde(default)]
    pub opened: f64,
}

fn file() -> PathBuf {
    crate::store::base_dir().join("recent.json")
}

pub fn list() -> Vec<Recent> {
    load_from(&file())
}

fn load_from(p: &Path) -> Vec<Recent> {
    kinora_shell_core::util::read_text(p).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save_to(p: &Path, v: &[Recent]) {
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(j) = serde_json::to_string_pretty(v) {
        let _ = kinora_shell_core::util::write_atomic(p, j.as_bytes());
    }
}

fn same(a: &str, b: &str) -> bool {
    a.replace('/', "\\").eq_ignore_ascii_case(&b.replace('/', "\\"))
}

/// Remember a document (moves it to the top).
pub fn touch(r: Recent) {
    let p = file();
    let mut v = load_from(&p);
    upsert(&mut v, r);
    save_to(&p, &v);
}

fn upsert(v: &mut Vec<Recent>, mut r: Recent) {
    if let Some(i) = v.iter().position(|x| same(&x.path, &r.path)) {
        let old = v.remove(i);
        if r.pages == 0 {
            r.pages = old.pages;
        }
    }
    r.opened = crate::store::now();
    v.insert(0, r);
    v.truncate(MAX);
}

/// Last position of a document, if known.
pub fn get(path: &str) -> Option<Recent> {
    list().into_iter().find(|x| same(&x.path, path))
}

pub fn remove(path: &str) {
    let p = file();
    let mut v = load_from(&p);
    v.retain(|x| !same(&x.path, path));
    save_to(&p, &v);
}

pub fn clear() {
    save_to(&file(), &[]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upsert_moves_to_top_and_caps() {
        let mut v = vec![];
        for i in 0..(MAX + 5) {
            upsert(&mut v, Recent { path: format!("C:\\d\\{i}.pdf"), name: format!("{i}"), pages: 3, page: 0, offset: 0.0, zoom: 1.0, opened: 0.0 });
        }
        assert_eq!(v.len(), MAX);
        upsert(&mut v, Recent { path: "c:/d/10.PDF".into(), name: "10".into(), pages: 0, page: 2, offset: 0.0, zoom: 1.0, opened: 0.0 });
        assert_eq!(v.len(), MAX);
        assert_eq!(v[0].page, 2);
        assert_eq!(v[0].pages, 3);
        let p = std::env::temp_dir().join(format!("kinora-pdf-recent-{}.json", std::process::id()));
        save_to(&p, &v);
        let back = load_from(&p);
        assert_eq!(back.iter().map(|r| (&r.path, r.page)).collect::<Vec<_>>(), v.iter().map(|r| (&r.path, r.page)).collect::<Vec<_>>());
        let _ = std::fs::remove_file(&p);
    }
}
